//! Pi's login in a guest: an Anthropic subscription or a provider's API key of the host's
//! `auth.json`, which the guest's own `auth.json` holds only as a placeholder. The token is what
//! Pi itself prints on the host, which renews a subscription under Pi's own lock.

use std::fmt;
use std::path::Path;

use pandra_fs::EnvVars;
use pandra_harness::{
    CredentialBinding, GuestHomeFile, GuestLogin, GuestLoginInput, GuestLoginUnsupported, HostFile,
    HostToken, HostTokenError, TokenSource,
};
use pandra_protocol::{CredentialMethod, LocalEndpoint, LoginMethod};
use serde::Deserializer as _;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::adapter::{
    AUTH_JSON, HOST_AUTH, HOST_MODELS, MODELS_JSON, host_agent_dir, host_settings, without_bom,
};
use crate::rules::{ANTHROPIC, CREDENTIAL_METHODS, SUBSCRIPTION_TOKEN};

/// The most bytes of the host's `auth.json` a guest login reads.
const MAX_AUTH_BYTES: u64 = 64 * 1024;

/// The most bytes of the host's `models.json` a guest login reads.
const MAX_MODELS_BYTES: u64 = 1024 * 1024;

/// The permission bits of the guest's `auth.json`, as Pi writes its own.
const AUTH_MODE: u32 = 0o600;

/// The guest's `auth.json` for the Anthropic subscription: a far expiry, so Pi does not renew it
/// at once, and a refresh field bound to nothing, which only reaches the endpoint the run's proxy
/// answers.
const SUBSCRIPTION_AUTH: &str = r#"{"anthropic":{"type":"oauth","access":"@placeholder@","refresh":"pandra-placeholder","expires":@expires_at_ms@}}"#;

/// Where Pi asks for a new Anthropic subscription token (its `TOKEN_URL`): the origin and the
/// path.
const TOKEN_ORIGIN: &str = "https://platform.claude.com";
const TOKEN_PATH: &str = "/v1/oauth/token";

/// The answer to the guest's token request: the same placeholder and a far expiry.
const TOKEN_ANSWER: &str = r#"{"token_type":"Bearer","access_token":"@placeholder@","refresh_token":"pandra-placeholder","expires_in":@expires_in@}"#;

/// The arguments of Pi's command that prints the Anthropic subscription's current token, renewed
/// first when it expires within 30 minutes.
const BEARER_TOKEN_ARGS: [&str; 6] = [
    "auth",
    "print-bearer-token",
    "--provider",
    ANTHROPIC,
    "--min-expiry",
    "30m",
];

/// The host's `auth.json` and `models.json`, read whole for a guest login.
pub(crate) fn guest_login_files(env: &EnvVars, home: &Path) -> Vec<HostFile> {
    let dir = host_agent_dir(env, home);
    vec![
        HostFile {
            id: HOST_AUTH,
            path: dir.join(AUTH_JSON),
            max_bytes: MAX_AUTH_BYTES,
        },
        HostFile {
            id: HOST_MODELS,
            path: dir.join(MODELS_JSON),
            max_bytes: MAX_MODELS_BYTES,
        },
    ]
}

/// Finds the last value of one key of a JSON object, as `JSON.parse` keeps it, and decodes no
/// value: the others are skipped and this one is kept as its text.
struct LastValue<'k>(&'k str);

impl<'de> Visitor<'de> for LastValue<'_> {
    type Value = Option<&'de RawValue>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut last = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == self.0 {
                last = Some(map.next_value::<&RawValue>()?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(last)
    }
}

/// The text of the last value of `key` in `json`, when `json` is a JSON object that has it; an
/// earlier value of the key, whatever it holds, is passed over, as in Pi.
fn last_value<'a>(json: &'a str, key: &str) -> Option<&'a RawValue> {
    let mut reader = serde_json::Deserializer::from_str(json);
    let last = (&mut reader).deserialize_map(LastValue(key)).ok()?;
    reader.end().ok()?;
    last
}

/// The type of `provider`'s entry of the host's `auth.json`, which Pi parses after removing a
/// byte order mark; `None` when the file is not JSON, has no such entry, or that entry is not an
/// object with a text `type`. Nothing else of the file is decoded, so no key or token is held.
fn entry_kind(auth: &[u8], provider: &str) -> Option<String> {
    let text = String::from_utf8_lossy(without_bom(auth));
    let entry = last_value(&text, provider)?;
    serde_json::from_str(last_value(entry.get(), "type")?.get()).ok()
}

/// `text` without `//` line comments and the commas before a closing `}` or `]`, outside
/// strings, as Pi 1.5.2's `stripJsonComments` reads `models.json`. Linear in `text`: a quote
/// that opens no string is remembered, so later quotes in its reach are not scanned again.
fn strip_json_comments(text: &str) -> String {
    let comments = drop_outside_strings(text, |rest| {
        if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else {
            0
        }
    });
    drop_outside_strings(&comments, |rest| {
        let after = rest
            .strip_prefix(',')
            .map(|after| after.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}'));
        usize::from(after.is_some_and(|after| after.starts_with(['}', ']'])))
    })
}

/// `text` with the bytes `drop` counts at each place outside a string removed; a string is a
/// quote, then characters and backslash escapes up to the next quote, all on one line where an
/// escape is.
fn drop_outside_strings(text: &str, drop: impl Fn(&str) -> usize) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut at = 0;
    // Quotes before this place open no string: the scan from an earlier quote failed after them.
    let mut no_string_before = 0;
    while let Some(c) = text[at..].chars().next() {
        if c == '"' && at >= no_string_before {
            match string_end(text, at) {
                Ok(end) => {
                    kept.push_str(&text[at..end]);
                    at = end;
                    continue;
                }
                Err(failed) => no_string_before = failed,
            }
        }
        let dropped = drop(&text[at..]);
        if dropped > 0 {
            at += dropped;
        } else {
            kept.push(c);
            at += c.len_utf8();
        }
    }
    kept
}

/// The end of the string whose quote is at `start`, or `Err` with the place where the scan
/// failed: the end of `text`, or an escape of a line end, which no JavaScript `.` matches.
fn string_end(text: &str, start: usize) -> Result<usize, usize> {
    let mut chars = text[start + 1..].char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Ok(start + 1 + i + 1),
            '\\' => match chars.next() {
                Some((j, '\n' | '\r' | '\u{2028}' | '\u{2029}')) => return Err(start + 1 + j),
                Some(_) => {}
                None => return Err(text.len()),
            },
            _ => {}
        }
    }
    Err(text.len())
}

/// Whether the host's `models.json` configures `provider`, read as Pi 1.5.2 reads it: without a
/// byte order mark, `//` comments, and trailing commas. A file Pi cannot parse configures
/// nothing, since Pi then reads no providers and uses the stored login.
fn configures(models: &[u8], provider: &str) -> bool {
    let text = String::from_utf8_lossy(without_bom(models));
    let cleaned = strip_json_comments(&text);
    last_value(&cleaned, "providers")
        .is_some_and(|providers| last_value(providers.get(), provider).is_some())
}

/// The run's provider's login of the host's `auth.json` as a guest uses it: the provider is the
/// run's, else the host settings' `defaultProvider`, else `anthropic`.
pub(crate) fn guest_login(
    input: &GuestLoginInput<'_>,
) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
    let default = host_settings(input.host_files).and_then(|settings| {
        settings
            .get("defaultProvider")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let provider = input.provider.or(default.as_deref()).unwrap_or(ANTHROPIC);
    if input
        .host_files
        .get(HOST_MODELS)
        .is_some_and(|models| configures(models, provider))
    {
        return Err(GuestLoginUnsupported {
            reason: "this computer's models.json configures the provider",
        });
    }
    let kind = input
        .host_files
        .get(HOST_AUTH)
        .and_then(|auth| entry_kind(auth, provider));
    let Some(kind) = kind else {
        return Ok(None);
    };
    match kind.as_str() {
        "oauth" if provider == ANTHROPIC => Ok(Some(subscription())),
        "oauth" => Err(GuestLoginUnsupported {
            reason: "only Pi's Anthropic subscription can be used",
        }),
        "api_key" => method(provider, LoginMethod::ApiKey)
            .map(|method| Some(api_key(provider, method)))
            .ok_or(GuestLoginUnsupported {
                reason: "Pandra does not know where this provider's key goes",
            }),
        _ => Ok(None),
    }
}

/// The method of `CREDENTIAL_METHODS` that logs in to `provider` with `login`.
fn method(provider: &str, login: LoginMethod) -> Option<&'static CredentialMethod> {
    CREDENTIAL_METHODS
        .iter()
        .find(|method| method.provider == provider && method.method == login)
}

/// The Anthropic subscription: a guest `auth.json` whose refresh reaches only the token endpoint
/// the run's proxy answers, and the token Pi prints after renewing it on the host.
fn subscription() -> GuestLogin {
    let method = method(ANTHROPIC, LoginMethod::Subscription)
        .expect("Pi has Anthropic's subscription method");
    GuestLogin {
        bindings: vec![CredentialBinding::from(method)],
        variables: Vec::new(),
        prefix: SUBSCRIPTION_TOKEN.1,
        home_files: vec![GuestHomeFile {
            path: AUTH_JSON.to_owned(),
            mode: AUTH_MODE,
            template: SUBSCRIPTION_AUTH.to_owned(),
        }],
        local_endpoints: vec![LocalEndpoint {
            origin_url: TOKEN_ORIGIN.to_owned(),
            path: TOKEN_PATH,
            body_template: TOKEN_ANSWER,
        }],
        token: TokenSource::Command {
            args: BEARER_TOKEN_ARGS.map(str::to_owned).to_vec(),
        },
        parse,
    }
}

/// A provider's API key: a guest `auth.json` with the placeholder as the key, and the key Pi
/// prints, which resolves a `!command` or `$VAR` key as Pi does.
fn api_key(provider: &str, method: &CredentialMethod) -> GuestLogin {
    let auth = json!({ provider: { "type": "api_key", "key": "@placeholder@" } });
    GuestLogin {
        bindings: vec![CredentialBinding::from(method)],
        variables: Vec::new(),
        prefix: "",
        home_files: vec![GuestHomeFile {
            path: AUTH_JSON.to_owned(),
            mode: AUTH_MODE,
            template: auth.to_string(),
        }],
        local_endpoints: Vec::new(),
        token: TokenSource::Command {
            args: ["auth", "print-api-key", "--provider", provider]
                .map(str::to_owned)
                .to_vec(),
        },
        parse,
    }
}

/// The one line Pi printed, without its trailing blanks.
fn parse(bytes: &[u8]) -> Result<HostToken, HostTokenError> {
    let text = std::str::from_utf8(bytes).map_err(|_| HostTokenError {
        reason: "Pi printed text that is not UTF-8",
    })?;
    let token = text.trim_end();
    if token.is_empty() {
        return Err(HostTokenError {
            reason: "Pi printed no token",
        });
    }
    if token.contains(['\n', '\r']) {
        return Err(HostTokenError {
            reason: "Pi printed more than one line",
        });
    }
    Ok(HostToken::new(token.to_owned(), None))
}
