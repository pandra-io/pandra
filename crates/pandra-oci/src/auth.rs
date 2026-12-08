//! Answering a registry's authentication challenges: Basic credentials, or a token from the realm
//! a `Bearer` challenge names, cached per scope for the session.

use std::collections::HashMap;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use pandra_http::{HeaderSecret, HttpError, Method, Redirects, Request, Response};
use serde::Deserialize;
use url::Url;

use crate::client::{MAX_ERROR_BODY, OciClient, Registry, Session};
use crate::host::is_loopback_host;
use crate::{Credential, CredentialKind, CredentialSource, OciClientError, Scheme};

/// The largest answer from a token realm.
pub(crate) const MAX_TOKEN_BYTES: u64 = 64 * 1024;

/// An authentication challenge Pandra answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Challenge {
    Basic,
    Bearer {
        realm: String,
        service: Option<String>,
        scope: Option<String>,
    },
}

/// The repository access a token is asked for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Scope {
    pub(crate) repository: String,
    pub(crate) actions: Actions,
}

/// The actions of a [`Scope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Actions {
    Pull,
    PullPush,
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let actions = match self.actions {
            Actions::Pull => "pull",
            Actions::PullPush => "pull,push",
        };
        write!(f, "repository:{}:{actions}", self.repository)
    }
}

/// The login a session uses, resolved on the first challenge.
#[derive(Debug)]
pub(crate) enum Login {
    Unresolved,
    Anonymous,
    Found(Credential),
}

/// What a registry's requests carry; one per session.
#[derive(Debug)]
pub(crate) struct AuthState {
    pub(crate) login: Login,
    /// `Bearer <token>` per scope; `None` is the unscoped `/v2/` check.
    tokens: HashMap<Option<Scope>, HeaderSecret>,
    /// `Basic <base64>`, once a Basic challenge was answered.
    basic: Option<HeaderSecret>,
}

impl AuthState {
    pub(crate) fn new(login: Login) -> AuthState {
        AuthState {
            login,
            tokens: HashMap::new(),
            basic: None,
        }
    }

    /// What a request for `scope` carries: the token for it, else the Basic value.
    pub(crate) fn authorization(&self, scope: Option<&Scope>) -> Option<&HeaderSecret> {
        self.tokens.get(&scope.cloned()).or(self.basic.as_ref())
    }

    /// Where the session's login came from, for an error.
    pub(crate) fn source(&self) -> CredentialSource {
        match &self.login {
            Login::Found(credential) => credential.source.clone(),
            Login::Unresolved | Login::Anonymous => CredentialSource::Anonymous,
        }
    }
}

/// One request to a registry, before credentials are added.
pub(crate) struct RequestParts<'a> {
    pub(crate) method: Method,
    pub(crate) url: Url,
    pub(crate) headers: &'a [(&'a str, &'a str)],
    pub(crate) body: Option<&'a [u8]>,
    pub(crate) max_body: u64,
    pub(crate) redirects: Redirects,
}

impl RequestParts<'_> {
    /// A `GET` of `url` without headers or a body, which reads an error's body and follows no
    /// redirect.
    pub(crate) fn get(url: Url) -> Self {
        Self {
            method: Method::Get,
            url,
            headers: &[],
            body: None,
            max_body: MAX_ERROR_BODY,
            redirects: Redirects::None,
        }
    }
}

impl fmt::Debug for RequestParts<'_> {
    // The body may be a secret, as `Request`'s is.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestParts")
            .field("method", &self.method)
            .field("url", &self.url.as_str())
            .field("redirects", &self.redirects)
            .field("body_len", &self.body.map(<[u8]>::len))
            .finish_non_exhaustive()
    }
}

/// The first usable challenge among the `WWW-Authenticate` headers: `Bearer` with a realm before
/// `Basic`; other schemes, such as a proxy's `Negotiate`, are skipped.
pub(crate) fn parse_challenge(headers: &[(String, String)]) -> Option<Challenge> {
    let mut basic = false;
    for (_, value) in headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("www-authenticate"))
    {
        let value = value.trim_start();
        let end = value.find([' ', ',']).unwrap_or(value.len());
        let (scheme, rest) = value.split_at(end);
        if scheme.eq_ignore_ascii_case("basic") {
            basic = true;
        } else if scheme.eq_ignore_ascii_case("bearer") {
            let params = parse_params(rest);
            let get = |key: &str| {
                params
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(key))
                    .map(|(_, value)| value.clone())
            };
            if let Some(realm) = get("realm") {
                return Some(Challenge::Bearer {
                    realm,
                    service: get("service"),
                    scope: get("scope"),
                });
            }
        }
    }
    basic.then_some(Challenge::Basic)
}

/// `key=value` pairs separated by commas, a value quoted (with `\"` and `\\`) or a token.
fn parse_params(input: &str) -> Vec<(String, String)> {
    let mut params = Vec::new();
    let mut chars = input.chars().peekable();
    loop {
        while chars.next_if(|c| *c == ',' || c.is_whitespace()).is_some() {}
        let key: String =
            std::iter::from_fn(|| chars.next_if(|c| *c != '=' && *c != ',')).collect();
        if key.is_empty() && chars.peek().is_none() {
            return params;
        }
        if chars.next_if_eq(&'=').is_none() {
            continue;
        }
        let mut value = String::new();
        if chars.next_if_eq(&'"').is_some() {
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => value.extend(chars.next()),
                    other => value.push(other),
                }
            }
        } else {
            value.extend(std::iter::from_fn(|| {
                chars.next_if(|c| *c != ',' && !c.is_whitespace())
            }));
        }
        params.push((key.trim().to_owned(), value));
    }
}

/// The realm as a URL: HTTPS, or HTTP when both the registry and the realm are loopback.
pub(crate) fn realm_url(realm: &str, registry: &Registry) -> Result<Url, OciClientError> {
    let insecure = || OciClientError::RealmInsecure {
        realm: realm.to_owned(),
    };
    let url = Url::parse(realm).map_err(|_| insecure())?;
    let loopback = url.host_str().is_some_and(is_loopback_host);
    match url.scheme() {
        "https" => Ok(url),
        "http" if registry.scheme() == Scheme::Http && loopback => Ok(url),
        _ => Err(insecure()),
    }
}

/// Sends `request` with what the session knows, answering a 401's challenge from the registry's
/// own origin once.
pub(crate) async fn send_authorized(
    client: &OciClient<'_>,
    session: &mut Session,
    scope: Option<Scope>,
    request: RequestParts<'_>,
) -> Result<Response, OciClientError> {
    let base = Url::parse(&session.registry.api_base()).expect("an API base is a URL");
    if request.url.origin() != base.origin() {
        return send(client, &request, None).await;
    }
    let sent_token = session.auth.tokens.contains_key(&scope);
    let response = send(client, &request, session.auth.authorization(scope.as_ref())).await?;
    if response.status != 401 {
        return Ok(response);
    }
    let final_origin = Url::parse(&response.final_url).ok().map(|url| url.origin());
    if final_origin.as_ref() != Some(&base.origin()) {
        let origin = final_origin.map_or_default(|origin| origin.ascii_serialization());
        return Err(OciClientError::Rejected {
            status: 401,
            message: format!("{origin} refused the redirected request"),
        });
    }
    if sent_token {
        // Expired or revoked on the registry's side: answer the challenge once more.
        session.auth.tokens.remove(&scope);
    }
    let Some(challenge) = parse_challenge(&response.headers) else {
        return Err(OciClientError::Unauthorized {
            credential_source: session.auth.source(),
        });
    };
    if matches!(session.auth.login, Login::Unresolved) {
        session.auth.login = match client.chain.resolve(session.registry.host()).await? {
            Some(credential) => Login::Found(credential),
            None => Login::Anonymous,
        };
    }
    let credential_source = session.auth.source();
    let authorization = match challenge {
        Challenge::Basic => {
            // An identity token is for the token realm only, never a Basic password, as in
            // Docker's client.
            let Login::Found(credential) = &session.auth.login else {
                return Err(OciClientError::Unauthorized { credential_source });
            };
            if credential.kind == CredentialKind::IdentityToken {
                return Err(OciClientError::Unauthorized { credential_source });
            }
            &*session.auth.basic.insert(basic(credential))
        }
        Challenge::Bearer {
            realm,
            service,
            scope: challenged,
        } => {
            let realm = realm_url(&realm, &session.registry)?;
            let mut scopes: Vec<String> = Vec::new();
            if let Some(scope) = &scope {
                scopes.push(scope.to_string());
                if let Some(challenged) = challenged.filter(|text| {
                    scope_repository(text).is_some_and(|other| other != scope.repository)
                }) {
                    scopes.push(challenged);
                }
            }
            let token = fetch_token(
                client,
                &session.auth.login,
                realm,
                service.as_deref(),
                &scopes,
                &credential_source,
            )
            .await?;
            session.auth.tokens.entry(scope.clone()).or_insert(token)
        }
    };
    let response = send(client, &request, Some(authorization)).await?;
    match response.status {
        401 => Err(OciClientError::Unauthorized { credential_source }),
        403 => Err(OciClientError::Denied { credential_source }),
        _ => Ok(response),
    }
}

/// The repository a challenge's `repository:<name>:<actions>` scope names.
fn scope_repository(scope: &str) -> Option<&str> {
    scope
        .strip_prefix("repository:")
        .and_then(|rest| rest.rsplit_once(':'))
        .map(|(name, _)| name)
}

/// `Basic <base64 of username:secret>`.
fn basic(credential: &Credential) -> HeaderSecret {
    let pair = format!("{}:{}", credential.username, credential.secret.expose());
    HeaderSecret::new(format!("Basic {}", STANDARD.encode(pair)))
}

/// A token realm's answer; other fields, such as `expires_in`, are ignored.
#[derive(Deserialize)]
struct TokenAnswer {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
}

/// Asks the realm for a token for `scopes`: a `GET` with Basic credentials or none, or a
/// refresh-token `POST` for an identity token.
async fn fetch_token(
    client: &OciClient<'_>,
    login: &Login,
    mut realm: Url,
    service: Option<&str>,
    scopes: &[String],
    credential_source: &CredentialSource,
) -> Result<HeaderSecret, OciClientError> {
    let identity = match login {
        Login::Found(credential) if credential.kind == CredentialKind::IdentityToken => {
            Some(credential)
        }
        _ => None,
    };
    let form;
    let content_type = [("Content-Type", "application/x-www-form-urlencoded")];
    let request = if let Some(credential) = identity {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        serializer
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", credential.secret.expose());
        if let Some(service) = service {
            serializer.append_pair("service", service);
        }
        if !scopes.is_empty() {
            serializer.append_pair("scope", &scopes.join(" "));
        }
        serializer.append_pair("client_id", "pandra");
        form = serializer.finish();
        RequestParts {
            method: Method::Post,
            headers: &content_type,
            body: Some(form.as_bytes()),
            max_body: MAX_TOKEN_BYTES,
            ..RequestParts::get(realm)
        }
    } else {
        {
            let mut query = realm.query_pairs_mut();
            if let Some(service) = service {
                query.append_pair("service", service);
            }
            for scope in scopes {
                query.append_pair("scope", scope);
            }
        }
        if realm.query() == Some("") {
            realm.set_query(None);
        }
        RequestParts {
            max_body: MAX_TOKEN_BYTES,
            ..RequestParts::get(realm)
        }
    };
    let basic_header = match login {
        Login::Found(credential) if identity.is_none() => Some(basic(credential)),
        _ => None,
    };
    // A realm's answer over the bound is the token's own error, apart from the manifest's or
    // blob's bound of the request the token is for.
    let response = send(client, &request, basic_header.as_ref())
        .await
        .map_err(too_large("token", MAX_TOKEN_BYTES))?;
    token_from(&response, credential_source)
}

/// Maps the HTTP client's body bound to [`OciClientError::TooLarge`] for `what`, bounded by `max`.
pub(crate) fn too_large(
    what: &'static str,
    max: u64,
) -> impl FnOnce(OciClientError) -> OciClientError {
    move |error| match error {
        OciClientError::Http(HttpError::TooLarge { .. }) => OciClientError::TooLarge {
            what,
            size: max + 1,
            max,
        },
        other => other,
    }
}

/// The token in a realm's answer.
fn token_from(
    response: &Response,
    credential_source: &CredentialSource,
) -> Result<HeaderSecret, OciClientError> {
    let credential_source = credential_source.clone();
    match response.status {
        200 => {
            let answer: TokenAnswer = serde_json::from_slice(&response.body).map_err(|_| {
                OciClientError::Unauthorized {
                    credential_source: credential_source.clone(),
                }
            })?;
            let token = [answer.token, answer.access_token]
                .into_iter()
                .flatten()
                .find(|token| !token.is_empty())
                .ok_or(OciClientError::Unauthorized { credential_source })?;
            Ok(HeaderSecret::new(format!("Bearer {token}")))
        }
        401 => Err(OciClientError::Unauthorized { credential_source }),
        403 => Err(OciClientError::Denied { credential_source }),
        status @ (429 | 500..=599) => Err(OciClientError::Unreachable {
            reason: format!("the token service answered {status}"),
        }),
        status => Err(OciClientError::Rejected {
            status,
            message: lossy_prefix(&response.body),
        }),
    }
}

/// At most [`MAX_ERROR_BODY`] bytes of `body` as text.
pub(crate) fn lossy_prefix(body: &[u8]) -> String {
    let max = usize::try_from(MAX_ERROR_BODY).unwrap_or(usize::MAX);
    String::from_utf8_lossy(&body[..body.len().min(max)]).into_owned()
}

/// Sends one request through the HTTP client.
async fn send(
    client: &OciClient<'_>,
    request: &RequestParts<'_>,
    authorization: Option<&HeaderSecret>,
) -> Result<Response, OciClientError> {
    let http = Request {
        url: request.url.as_str(),
        headers: request.headers,
        max_body: request.max_body,
        method: request.method,
        authorization,
        body: request.body,
        redirects: request.redirects,
    };
    client
        .http
        .send(&http, client.cancel)
        .await
        .map_err(http_error)
}

/// The registry client's error for the HTTP client's.
pub(crate) fn http_error(error: HttpError) -> OciClientError {
    match error {
        HttpError::Offline { .. } => OciClientError::Offline,
        HttpError::Cancelled => OciClientError::Cancelled,
        other => OciClientError::Http(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RegistryHost;

    fn owned(headers: &[(&str, &str)]) -> Vec<(String, String)> {
        headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn bearer(realm: &str, service: Option<&str>, scope: Option<&str>) -> Challenge {
        Challenge::Bearer {
            realm: realm.to_owned(),
            service: service.map(str::to_owned),
            scope: scope.map(str::to_owned),
        }
    }

    /// A case's name, its headers, and the challenge expected.
    type Row = (
        &'static str,
        Vec<(&'static str, &'static str)>,
        Option<Challenge>,
    );

    #[test]
    fn challenges_parse_the_grammar() {
        let rows: [Row; 8] = [
            (
                "GHCR's challenge",
                vec![(
                    "WWW-Authenticate",
                    r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:acme/x:pull""#,
                )],
                Some(bearer(
                    "https://ghcr.io/token",
                    Some("ghcr.io"),
                    Some("repository:acme/x:pull"),
                )),
            ),
            (
                "Basic, lower-case header name",
                vec![("www-authenticate", "Basic realm=\"Registry\"")],
                Some(Challenge::Basic),
            ),
            (
                "Bearer preferred over Basic",
                vec![
                    ("WWW-Authenticate", "Basic realm=\"R\""),
                    ("WWW-Authenticate", "Bearer realm=\"https://r/t\""),
                ],
                Some(bearer("https://r/t", None, None)),
            ),
            (
                "an escaped quote and a token value",
                vec![(
                    "WWW-Authenticate",
                    r#"Bearer realm="https://r/t\"q",service=s"#,
                )],
                Some(bearer("https://r/t\"q", Some("s"), None)),
            ),
            (
                "a comma inside quotes",
                vec![(
                    "WWW-Authenticate",
                    r#"bearer scope="repository:a:pull,push", realm="https://r/t""#,
                )],
                Some(bearer("https://r/t", None, Some("repository:a:pull,push"))),
            ),
            (
                "a proxy's scheme",
                vec![("WWW-Authenticate", "Negotiate")],
                None,
            ),
            (
                "no realm",
                vec![("WWW-Authenticate", "Bearer service=\"x\"")],
                None,
            ),
            ("no header", vec![], None),
        ];
        for (name, headers, expected) in rows {
            assert_eq!(parse_challenge(&owned(&headers)), expected, "{name}");
        }
    }

    #[test]
    fn realms_follow_c12_5() {
        let remote = Registry::new(RegistryHost::parse("ghcr.io").expect("a host"));
        let local = Registry::new(RegistryHost::parse("127.0.0.1:5000").expect("a host"));
        let rows: [(&str, &Registry, &str, bool); 6] = [
            ("https", &remote, "https://ghcr.io/token", true),
            (
                "http to a remote registry",
                &remote,
                "http://ghcr.io/token",
                false,
            ),
            (
                "http on loopback",
                &local,
                "http://127.0.0.1:5000/token",
                true,
            ),
            ("http localhost", &local, "http://localhost:9/token", true),
            (
                "http elsewhere from loopback",
                &local,
                "http://auth.example/token",
                false,
            ),
            ("not a URL", &remote, "not a url", false),
        ];
        for (name, registry, realm, accepted) in rows {
            let result = realm_url(realm, registry);
            assert_eq!(result.is_ok(), accepted, "{name}: {result:?}");
            if let Err(error) = result {
                assert!(
                    matches!(&error, OciClientError::RealmInsecure { realm: r } if r == realm),
                    "{name}: {error:?}"
                );
            }
        }
    }
}
