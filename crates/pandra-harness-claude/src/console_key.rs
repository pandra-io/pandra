//! Claude Code's Console key: the API key a sign-in with an Anthropic Console account keeps as
//! `primaryApiKey` in Claude Code's global configuration file on Linux, and when Claude Code in
//! the user's own shell would use it, as Claude Code 2.1.336 decides.
//!
//! Each file is read with a typed parse that keeps only what decides, so no JSON tree is built:
//! every other value is skipped with [`IgnoredAny`], and a name or a value is looked at as the
//! `&str` the parser gives and dropped.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_harness::{
    HostFile, StoredFile, StoredKey, StoredKeyInput, StoredKeyLookup, UnusableKey, UnusableKeyFix,
};
use pandra_package::Escaped;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::adapter::{HOST_SETTINGS, host_settings_file};
use crate::credential::{
    API_KEY_VAR, BASE_URL_VAR, CLIENT_CERT_VAR, CREDENTIAL_METHODS, CREDENTIAL_REMOVALS,
};
use crate::env::{host_config_dir, reads_true};
use crate::guest_login::CREDENTIALS_JSON;

/// The ID of the global configuration file in Claude Code's configuration directory.
const CONFIG: &str = "config";
/// The ID of the global configuration file beside it, in the home directory by default.
const GLOBAL: &str = "global";
/// The ID of `.credentials.json`.
const CREDENTIALS: &str = "credentials";

/// The most bytes of a global configuration file Pandra reads: Claude Code keeps each project's
/// history there, which reaches megabytes.
pub(crate) const MAX_GLOBAL_CONFIG_BYTES: u64 = 16 * 1024 * 1024;
/// The most bytes of `.credentials.json` Pandra reads, as for a token read on the VM path.
const MAX_CREDENTIALS_BYTES: u64 = 64 * 1024;

/// The global configuration file in the configuration directory, which Claude Code reads first.
const CONFIG_JSON: &str = ".config.json";
/// The global configuration file beside it.
const CLAUDE_JSON: &str = ".claude.json";
/// The global configuration file beside it while a custom OAuth URL is set.
const CUSTOM_OAUTH_JSON: &str = ".claude-custom-oauth.json";
/// The variable that moves Claude Code's sign-in, and its global configuration file, elsewhere.
const CUSTOM_OAUTH_URL: &str = "CLAUDE_CODE_CUSTOM_OAUTH_URL";

/// The global configuration file's key that holds the Console key.
const PRIMARY_API_KEY: &str = "primaryApiKey";
/// The scope of a claude.ai login that Claude Code uses before the Console key.
const INFERENCE_SCOPE: &str = "user:inference";

/// The files that decide the Console key on Linux: the settings file, the two global
/// configuration files, and `.credentials.json`; none on macOS, where the keychain holds the key,
/// and none when `run_env` holds a login Claude Code takes first.
pub(crate) fn stored_key_files(env: &EnvVars, run_env: &EnvVars, home: &Path) -> Vec<HostFile> {
    if cfg!(target_os = "macos") || shell_competes(run_env) {
        return Vec::new();
    }
    let config_dir = host_config_dir(env).map(PathBuf::from);
    let claude_dir = config_dir.clone().unwrap_or_else(|| home.join(".claude"));
    let global_dir = config_dir.unwrap_or_else(|| home.to_path_buf());
    let global_name = if env.get(CUSTOM_OAUTH_URL).is_some_and(|url| !url.is_empty()) {
        CUSTOM_OAUTH_JSON
    } else {
        CLAUDE_JSON
    };
    vec![
        host_settings_file(env, home),
        HostFile {
            id: CONFIG,
            path: claude_dir.join(CONFIG_JSON),
            max_bytes: MAX_GLOBAL_CONFIG_BYTES,
        },
        HostFile {
            id: GLOBAL,
            path: global_dir.join(global_name),
            max_bytes: MAX_GLOBAL_CONFIG_BYTES,
        },
        HostFile {
            id: CREDENTIALS,
            path: claude_dir.join(CREDENTIALS_JSON),
            max_bytes: MAX_CREDENTIALS_BYTES,
        },
    ]
}

/// The Console key, decided in Claude Code's order: nothing when a login Claude Code takes first
/// is there, then the global file's key, then the reasons the key cannot reach the run.
pub(crate) fn stored_key(input: &StoredKeyInput<'_>) -> StoredKeyLookup {
    let settings = match input.files.get(HOST_SETTINGS) {
        Some(StoredFile::Contents(bytes)) => parse(bytes, SettingsFile),
        _ => SettingsFacts::default(),
    };
    let subscription = matches!(
        input.files.get(CREDENTIALS),
        Some(StoredFile::Contents(bytes)) if parse(bytes, CredentialsFile)
    );
    if shell_competes(input.env)
        || settings.env.competing
        || settings.api_key_helper
        || subscription
    {
        return StoredKeyLookup::None;
    }
    let Some((id, global)) = global_file(input.files) else {
        return StoredKeyLookup::None;
    };
    let key = match global {
        StoredFile::PastBound => return past_bound(input, id),
        StoredFile::Contents(bytes) => match parse(bytes, GlobalFile) {
            Some(key) => key,
            None => return StoredKeyLookup::None,
        },
    };
    for id in [HOST_SETTINGS, CREDENTIALS] {
        if matches!(input.files.get(id), Some(StoredFile::PastBound)) {
            return past_bound(input, id);
        }
    }
    let set_here = |name: &str| input.env.get(name).is_some_and(|value| !value.is_empty());
    if settings.env.client_cert || set_here(CLIENT_CERT_VAR) {
        // A target's key goes only to the target's base URL, so it must carry the user's.
        let base_url = settings.env.base_url || set_here(BASE_URL_VAR);
        return unusable(
            format_args!(
                "{CLIENT_CERT_VAR} is set, and Pandra's proxy cannot present a client certificate"
            ),
            UnusableKeyFix {
                base_url: base_url.then_some(BASE_URL_VAR),
                proxy_off: true,
            },
        );
    }
    if settings.env.base_url {
        return unusable(
            format_args!(
                "{} sets {BASE_URL_VAR}, where Pandra's proxy does not send the key",
                shown_path(input, HOST_SETTINGS)
            ),
            UnusableKeyFix {
                base_url: Some(BASE_URL_VAR),
                proxy_off: false,
            },
        );
    }
    let method = CREDENTIAL_METHODS
        .iter()
        .find(|method| method.variable == API_KEY_VAR)
        .expect("Claude Code has an API key method");
    StoredKeyLookup::Key(StoredKey { method, value: key })
}

/// The global configuration file Claude Code reads, by its ID: `.config.json` when it has
/// contents, a file too long to read included, else the file beside it.
fn global_file<'a>(
    files: &'a BTreeMap<&'static str, StoredFile>,
) -> Option<(&'static str, &'a StoredFile)> {
    match files.get(CONFIG) {
        Some(file @ StoredFile::PastBound) => Some((CONFIG, file)),
        Some(file @ StoredFile::Contents(bytes)) if !bytes.is_empty() => Some((CONFIG, file)),
        _ => files.get(GLOBAL).map(|file| (GLOBAL, file)),
    }
}

/// Whether the run's environment holds a login Claude Code takes before the Console key.
fn shell_competes(env: &EnvVars) -> bool {
    CREDENTIAL_REMOVALS.iter().any(|name| {
        env.get(name)
            .is_some_and(|value| EnvName::of(name).competes(&value.to_string_lossy()))
    })
}

/// The decision for the file `id`, which is longer than Pandra reads.
fn past_bound(input: &StoredKeyInput<'_>, id: &str) -> StoredKeyLookup {
    let bound = input
        .paths
        .iter()
        .find(|file| file.id == id)
        .map_or(0, |file| file.max_bytes);
    unusable(
        format_args!(
            "{} is longer than the {} Pandra reads",
            shown_path(input, id),
            shown_size(bound)
        ),
        UnusableKeyFix::default(),
    )
}

fn unusable(reason: fmt::Arguments<'_>, fix: UnusableKeyFix) -> StoredKeyLookup {
    StoredKeyLookup::Unusable(UnusableKey {
        message: format!("the Claude Code Console key is not used: {reason}"),
        fix,
    })
}

/// The path of the file `id`, escaped.
fn shown_path(input: &StoredKeyInput<'_>, id: &str) -> String {
    input.paths.iter().find(|file| file.id == id).map_or_else(
        || id.to_owned(),
        |file| Escaped(file.path.display()).to_string(),
    )
}

/// A bound in bytes as a person reads it, in MiB or KiB.
fn shown_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else if bytes >= KIB && bytes.is_multiple_of(KIB) {
        format!("{} KiB", bytes / KIB)
    } else {
        format!("{bytes} bytes")
    }
}

/// What a variable of the shell or of the settings' `env` means for the Console key.
#[derive(Clone, Copy)]
enum EnvName {
    /// A key or token: it competes when it is not empty.
    Credential,
    /// A provider switch: it competes when Claude Code reads it as true.
    Switch,
    /// The client certificate.
    ClientCert,
    /// The API's base URL.
    BaseUrl,
    /// Nothing that decides.
    Other,
}

impl EnvName {
    fn of(name: &str) -> Self {
        if name == CLIENT_CERT_VAR {
            Self::ClientCert
        } else if name == BASE_URL_VAR {
            Self::BaseUrl
        } else if !CREDENTIAL_REMOVALS.contains(&name) || name.starts_with("CLAUDE_CODE_SKIP_") {
            // A provider's skip switch only changes that provider's own login.
            Self::Other
        } else if name.starts_with("CLAUDE_CODE_USE_") {
            Self::Switch
        } else {
            Self::Credential
        }
    }

    /// Whether `value` in this variable logs Claude Code in before the Console key.
    fn competes(self, value: &str) -> bool {
        match self {
            Self::Credential => !value.is_empty(),
            Self::Switch => reads_true(value),
            Self::ClientCert | Self::BaseUrl | Self::Other => false,
        }
    }
}

/// What the settings file decides.
#[derive(Default)]
struct SettingsFacts {
    api_key_helper: bool,
    env: EnvFacts,
}

/// What the settings' `env` decides.
#[derive(Default)]
struct EnvFacts {
    competing: bool,
    client_cert: bool,
    base_url: bool,
}

/// Reads `bytes` as JSON of `shape`, giving the shape's default for a file that is not JSON, as
/// Claude Code reads nothing from a file it cannot parse.
fn parse<S: Shape>(bytes: &[u8], shape: S) -> S::Out {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    Lenient(shape)
        .deserialize(&mut deserializer)
        .and_then(|out| deserializer.end().map(|()| out))
        .unwrap_or_default()
}

/// A JSON value of a shape the parse reads; a value of another shape gives `Out`'s default.
trait Shape: Sized {
    type Out: Default;

    fn map<'de, A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Out, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Self::Out::default())
    }

    fn seq<'de, A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Out, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Self::Out::default())
    }

    fn str(self, _value: &str) -> Self::Out {
        Self::Out::default()
    }
}

/// Reads a value as its [`Shape`] when it has that shape, and skips it otherwise.
struct Lenient<S>(S);

impl<'de, S: Shape> DeserializeSeed<'de> for Lenient<S> {
    type Value = S::Out;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<S::Out, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de, S: Shape> Visitor<'de> for Lenient<S> {
    type Value = S::Out;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<S::Out, A::Error> {
        self.0.map(map)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<S::Out, A::Error> {
        self.0.seq(seq)
    }

    fn visit_str<E>(self, value: &str) -> Result<S::Out, E> {
        Ok(self.0.str(value))
    }

    fn visit_bool<E>(self, _value: bool) -> Result<S::Out, E> {
        Ok(S::Out::default())
    }

    fn visit_i64<E>(self, _value: i64) -> Result<S::Out, E> {
        Ok(S::Out::default())
    }

    fn visit_u64<E>(self, _value: u64) -> Result<S::Out, E> {
        Ok(S::Out::default())
    }

    fn visit_f64<E>(self, _value: f64) -> Result<S::Out, E> {
        Ok(S::Out::default())
    }

    fn visit_unit<E>(self) -> Result<S::Out, E> {
        Ok(S::Out::default())
    }
}

/// A map key, looked at as the `&str` the parser gives and turned into `T`.
struct Key<F>(F);

impl<'de, T, F: FnOnce(&str) -> T> DeserializeSeed<'de> for Key<F> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl<T, F: FnOnce(&str) -> T> Visitor<'_> for Key<F> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a key")
    }

    fn visit_str<E>(self, value: &str) -> Result<T, E> {
        Ok((self.0)(value))
    }
}

/// A string tested by its function; a value of another type is `false`.
#[derive(Clone, Copy)]
struct StrIs(fn(&str) -> bool);

impl Shape for StrIs {
    type Out = bool;

    fn str(self, value: &str) -> bool {
        (self.0)(value)
    }
}

fn not_empty(value: &str) -> bool {
    !value.is_empty()
}

/// The settings file: whether it holds an `apiKeyHelper`, and what its `env` decides.
struct SettingsFile;

impl Shape for SettingsFile {
    type Out = SettingsFacts;

    fn map<'de, A: MapAccess<'de>>(self, mut map: A) -> Result<SettingsFacts, A::Error> {
        #[derive(Clone, Copy)]
        enum Field {
            Helper,
            Env,
            Other,
        }
        let mut facts = SettingsFacts::default();
        while let Some(field) = map.next_key_seed(Key(|key: &str| match key {
            "apiKeyHelper" => Field::Helper,
            "env" => Field::Env,
            _ => Field::Other,
        }))? {
            match field {
                Field::Helper => {
                    facts.api_key_helper = map.next_value_seed(Lenient(StrIs(not_empty)))?;
                }
                Field::Env => facts.env = map.next_value_seed(Lenient(EnvMap))?,
                Field::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(facts)
    }
}

/// The settings' `env`: its string variables that decide, by what they mean.
struct EnvMap;

impl Shape for EnvMap {
    type Out = EnvFacts;

    fn map<'de, A: MapAccess<'de>>(self, mut map: A) -> Result<EnvFacts, A::Error> {
        let mut facts = EnvFacts::default();
        while let Some(name) = map.next_key_seed(Key(EnvName::of))? {
            let set = match name {
                EnvName::Credential => map.next_value_seed(Lenient(StrIs(not_empty)))?,
                EnvName::Switch => map.next_value_seed(Lenient(StrIs(reads_true)))?,
                EnvName::ClientCert => {
                    facts.client_cert |= map.next_value_seed(Lenient(StrIs(not_empty)))?;
                    false
                }
                EnvName::BaseUrl => {
                    facts.base_url |= map.next_value_seed(Lenient(StrIs(not_empty)))?;
                    false
                }
                EnvName::Other => {
                    map.next_value::<IgnoredAny>()?;
                    false
                }
            };
            facts.competing |= set;
        }
        Ok(facts)
    }
}

/// `.credentials.json`: whether it holds a claude.ai login with the inference scope.
struct CredentialsFile;

impl Shape for CredentialsFile {
    type Out = bool;

    fn map<'de, A: MapAccess<'de>>(self, map: A) -> Result<bool, A::Error> {
        one_field(map, "claudeAiOauth", OauthEntry)
    }
}

/// The claude.ai login's entry: whether its `scopes` hold the inference scope.
#[derive(Clone, Copy)]
struct OauthEntry;

impl Shape for OauthEntry {
    type Out = bool;

    fn map<'de, A: MapAccess<'de>>(self, map: A) -> Result<bool, A::Error> {
        one_field(map, "scopes", Scopes)
    }
}

/// A login's scopes: whether one of them is the inference scope.
#[derive(Clone, Copy)]
struct Scopes;

impl Shape for Scopes {
    type Out = bool;

    fn seq<'de, A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
        let mut found = false;
        while let Some(is) =
            seq.next_element_seed(Lenient(StrIs(|scope| scope == INFERENCE_SCOPE)))?
        {
            found |= is;
        }
        Ok(found)
    }
}

/// A global configuration file: its top-level `primaryApiKey`, when it is a string that is not
/// empty.
struct GlobalFile;

impl Shape for GlobalFile {
    type Out = Option<String>;

    fn map<'de, A: MapAccess<'de>>(self, map: A) -> Result<Option<String>, A::Error> {
        one_field(map, PRIMARY_API_KEY, KeyText)
    }
}

/// The Console key's text.
#[derive(Clone, Copy)]
struct KeyText;

impl Shape for KeyText {
    type Out = Option<String>;

    fn str(self, value: &str) -> Option<String> {
        (!value.is_empty()).then(|| value.to_owned())
    }
}

/// The file of a session's home where Claude Code keeps a Console key signed in with `/login`
/// inside a TUI run on Linux: the home's `.claude.json`; none on macOS, where the keychain holds
/// the key.
pub(crate) fn session_login_file(home: &Path) -> Option<HostFile> {
    (!cfg!(target_os = "macos")).then(|| HostFile {
        id: GLOBAL,
        path: home.join(CLAUDE_JSON),
        max_bytes: MAX_GLOBAL_CONFIG_BYTES,
    })
}

/// Whether `session`, a session's `.claude.json`, holds a Console key while the global file
/// Claude Code reads among `user` holds none; `false` when that file is past its bound.
pub(crate) fn session_only_login(
    session: &[u8],
    user: &BTreeMap<&'static str, StoredFile>,
) -> bool {
    let user_holds = match global_file(user) {
        None => false,
        Some((_, StoredFile::PastBound)) => return false,
        Some((_, StoredFile::Contents(bytes))) => holds_key(bytes),
    };
    !user_holds && holds_key(session)
}

/// Whether a global configuration file's `primaryApiKey` is a string that is not empty, decided
/// without keeping it.
fn holds_key(bytes: &[u8]) -> bool {
    #[derive(Clone, Copy)]
    struct HoldsKey;
    impl Shape for HoldsKey {
        type Out = bool;
        fn map<'de, A: MapAccess<'de>>(self, map: A) -> Result<bool, A::Error> {
            one_field(map, PRIMARY_API_KEY, StrIs(not_empty))
        }
    }
    parse(bytes, HoldsKey)
}

/// The value of the field `name` of `map` read as `shape`, the last one when the map repeats it,
/// as JavaScript's `JSON.parse` keeps the last; every other field is skipped.
fn one_field<'de, A: MapAccess<'de>, S: Shape + Copy>(
    mut map: A,
    name: &str,
    shape: S,
) -> Result<S::Out, A::Error> {
    let mut out = S::Out::default();
    while let Some(wanted) = map.next_key_seed(Key(|key: &str| key == name))? {
        if wanted {
            out = map.next_value_seed(Lenient(shape))?;
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(out)
}
