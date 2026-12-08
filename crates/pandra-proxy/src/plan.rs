//! Origins, bindings, placeholders, and the plan of what the proxy substitutes.

use std::collections::BTreeSet;
use std::fmt;
use std::net::IpAddr;

use hyper::header::{AUTHORIZATION, HeaderName, HeaderValue};
use pandra_fs::{random_bytes, to_hex};
use pandra_protocol::{HeaderForm, LocalEndpoint, fill_template};
use pandra_secrets::SecretValue;

use crate::ProxyError;
use crate::local::LocalAnswers;

/// The text before a placeholder's random part, after any shape prefix.
pub(crate) const PLACEHOLDER_PREFIX: &str = "pandra-ph-";

/// The length of a placeholder's random part, 32 hexadecimal digits, which ends it.
pub(crate) const PLACEHOLDER_KEY_LEN: usize = 32;

/// An origin's scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scheme {
    /// `http`.
    Http,
    /// `https`.
    Https,
}

impl Scheme {
    fn as_str(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Scheme::Http => 80,
            Scheme::Https => 443,
        }
    }
}

/// A scheme, host, and port: where a request goes.
///
/// Any `http` or `https` origin, loopback or not: the rule that plain `http` carries a secret only
/// to a loopback host is [`ProxyPlan::add`]'s, because the proxy also forwards ordinary plain
/// requests to other hosts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Origin {
    scheme: Scheme,
    /// Lower case; an IPv6 address without brackets.
    host: String,
    port: u16,
}

impl Origin {
    /// The origin of an absolute `http` or `https` URL; its path, query, and fragment are ignored.
    ///
    /// # Errors
    ///
    /// [`ProxyError::InvalidOrigin`] for a URL that is not absolute, has another scheme, carries
    /// user information, or has no host.
    pub fn from_url(url: &str) -> Result<Origin, ProxyError> {
        let invalid = |reason| ProxyError::InvalidOrigin {
            url: url.to_owned(),
            reason,
        };
        let parsed = reqwest::Url::parse(url).map_err(|_| invalid("not an absolute URL"))?;
        let scheme = match parsed.scheme() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            _ => return Err(invalid("only http and https URLs are supported")),
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(invalid("user information is not allowed"));
        }
        let host = parsed.host_str().unwrap_or_default();
        let port = parsed
            .port_or_known_default()
            .unwrap_or_else(|| scheme.default_port());
        Origin::new(scheme, host, port).map_err(|_| invalid("the URL has no host"))
    }

    /// The origin of a scheme, a host (an IPv6 address with or without brackets), and a port.
    ///
    /// # Errors
    ///
    /// [`ProxyError::InvalidOrigin`] when the host is empty.
    pub fn new(scheme: Scheme, host: &str, port: u16) -> Result<Origin, ProxyError> {
        let host = unbracket(host);
        if host.is_empty() {
            return Err(ProxyError::InvalidOrigin {
                url: format!("{}://:{port}", scheme.as_str()),
                reason: "the URL has no host",
            });
        }
        Ok(Origin {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
        })
    }

    /// The scheme.
    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The host, lower case, an IPv6 address without brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port, the scheme's default when the URL named none.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether the host is `localhost`, an address in 127.0.0.0/8, or `::1`.
    pub fn is_loopback(&self) -> bool {
        self.host == "localhost"
            || self
                .host
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    }

    /// `host:port`, an IPv6 address in brackets.
    pub fn authority(&self) -> String {
        format!("{}:{}", self.bracketed_host(), self.port)
    }

    fn bracketed_host(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme.as_str(), self.bracketed_host())?;
        if self.port != self.scheme.default_port() {
            write!(f, ":{}", self.port)?;
        }
        Ok(())
    }
}

/// `host` without the brackets around an IPv6 address.
pub(crate) fn unbracket(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host)
}

/// A secret value bound to one header on one origin.
#[derive(Debug)]
pub struct Binding {
    /// Where the value may go.
    pub origin: Origin,
    /// The header that carries it.
    pub header: String,
    /// How the header carries it.
    pub form: HeaderForm,
    /// The value.
    pub value: SecretValue,
}

/// The text a harness sends in place of a value: `pandra-ph-` and 32 hex digits, random per
/// binding.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Placeholder(pub(crate) String);

impl Placeholder {
    /// The placeholder's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The random part, which tells this placeholder apart whatever shape prefix it has.
    pub(crate) fn key(&self) -> &str {
        &self.0[self.0.len() - PLACEHOLDER_KEY_LEN..]
    }

    /// The shape prefix before `pandra-ph-`, empty for none.
    pub(crate) fn shape(&self) -> &str {
        &self.0[..self.0.len() - PLACEHOLDER_KEY_LEN - PLACEHOLDER_PREFIX.len()]
    }
}

impl fmt::Display for Placeholder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Refuses a plain `http` origin whose host is not loopback: a secret travels over plain HTTP
/// only to a server on this machine.
fn check_origin(origin: &Origin) -> Result<(), ProxyError> {
    if origin.scheme() == Scheme::Http && !origin.is_loopback() {
        return Err(ProxyError::InvalidOrigin {
            url: origin.to_string(),
            reason: "plain http is allowed only for loopback hosts",
        });
    }
    Ok(())
}

/// Whether a header can carry `value` in `form`. A `Basic` credential is base64, which always
/// fits, so the `Authorization` form is checked as `Bearer` is.
pub(crate) fn value_fits(form: HeaderForm, value: &SecretValue) -> bool {
    match form {
        HeaderForm::Whole => HeaderValue::from_str(value.expose()).is_ok(),
        HeaderForm::Bearer | HeaderForm::Authorization => {
            HeaderValue::from_str(&format!("Bearer {}", value.expose())).is_ok()
        }
    }
}

/// A binding with its placeholder.
pub(crate) struct PlannedBinding {
    pub(crate) binding: Binding,
    /// The binding's header, parsed when it was added.
    pub(crate) name: HeaderName,
    pub(crate) placeholder: Placeholder,
}

/// What the proxy substitutes, and where, and the token endpoints it answers itself.
#[derive(Default)]
pub struct ProxyPlan {
    pub(crate) bindings: Vec<PlannedBinding>,
    pub(crate) endpoints: LocalAnswers,
}

impl fmt::Debug for ProxyPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(
                self.bindings
                    .iter()
                    .map(|planned| (&planned.binding.origin, &planned.binding.header)),
            )
            .finish()
    }
}

impl ProxyPlan {
    /// A plan with no binding.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a binding and returns the placeholder the harness sends in its place.
    ///
    /// # Errors
    ///
    /// [`ProxyError::InvalidOrigin`] for a plain `http` origin whose host is not loopback,
    /// [`ProxyError::HeaderName`] for a name that is not an HTTP token, or another header than
    /// `authorization` with [`HeaderForm::Authorization`],
    /// [`ProxyError::HeaderValue`] for a value a header cannot carry in its form, and
    /// [`ProxyError::Random`] when no placeholder can be drawn.
    pub fn add(&mut self, binding: Binding) -> Result<Placeholder, ProxyError> {
        self.add_prefixed(binding, "")
    }

    /// As [`add`](Self::add), with a placeholder that starts with `prefix`, the shape of the
    /// credential it stands for, for a harness that checks that shape.
    ///
    /// # Errors
    ///
    /// As [`add`](Self::add). `prefix` is an adapter's constant of visible ASCII.
    pub fn add_prefixed(
        &mut self,
        binding: Binding,
        prefix: &'static str,
    ) -> Result<Placeholder, ProxyError> {
        debug_assert!(
            prefix.bytes().all(|b| b.is_ascii_graphic()),
            "a placeholder prefix is visible ASCII"
        );
        check_origin(&binding.origin)?;
        let name = HeaderName::from_bytes(binding.header.as_bytes())
            .ok()
            .filter(|name| binding.form != HeaderForm::Authorization || *name == AUTHORIZATION)
            .ok_or_else(|| ProxyError::HeaderName {
                header: binding.header.clone(),
            })?;
        if !value_fits(binding.form, &binding.value) {
            return Err(ProxyError::HeaderValue {
                origin: binding.origin,
                header: name.as_str().to_owned(),
            });
        }
        let random = random_bytes::<16>().map_err(ProxyError::Random)?;
        let placeholder = Placeholder(format!("{prefix}{PLACEHOLDER_PREFIX}{}", to_hex(&random)));
        self.bindings.push(PlannedBinding {
            binding,
            name,
            placeholder: placeholder.clone(),
        });
        Ok(placeholder)
    }

    /// Binds `placeholder`, which this plan drew, at `origin` too, with its first binding's
    /// header, form, and value, for a credential that one placeholder carries to several hosts.
    ///
    /// # Errors
    ///
    /// [`ProxyError::UnknownPlaceholder`] for a placeholder this plan did not draw, and
    /// [`ProxyError::InvalidOrigin`] for a plain `http` origin whose host is not loopback.
    pub fn add_origin(
        &mut self,
        placeholder: &Placeholder,
        origin: Origin,
    ) -> Result<(), ProxyError> {
        let first = self
            .bindings
            .iter()
            .find(|planned| planned.placeholder == *placeholder)
            .ok_or(ProxyError::UnknownPlaceholder)?;
        check_origin(&origin)?;
        let planned = PlannedBinding {
            binding: Binding {
                origin,
                header: first.binding.header.clone(),
                form: first.binding.form,
                value: first.binding.value.duplicate(),
            },
            name: first.name.clone(),
            placeholder: placeholder.clone(),
        };
        self.bindings.push(planned);
        Ok(())
    }

    /// Answers a `POST` to `endpoint` with its template filled with `placeholder`, never
    /// forwarding it; a second endpoint with the same origin and path replaces the first.
    ///
    /// # Errors
    ///
    /// [`ProxyError::InvalidOrigin`] for an origin that does not parse or is not `https`.
    pub fn answer_locally(
        &mut self,
        endpoint: LocalEndpoint,
        placeholder: &Placeholder,
    ) -> Result<(), ProxyError> {
        let origin = Origin::from_url(&endpoint.origin_url)?;
        if origin.scheme() != Scheme::Https {
            return Err(ProxyError::InvalidOrigin {
                url: endpoint.origin_url,
                reason: "a local endpoint must be https",
            });
        }
        let body = fill_template(endpoint.body_template, placeholder.as_str());
        self.endpoints
            .insert(origin, endpoint.path, body.into_bytes());
        Ok(())
    }

    /// Whether the plan has no binding and no endpoint, so a run needs no proxy.
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty() && self.endpoints.is_empty()
    }

    /// The distinct hosts the plan substitutes on or answers on.
    pub fn hosts(&self) -> BTreeSet<String> {
        self.bindings
            .iter()
            .map(|planned| &planned.binding.origin)
            .chain(self.endpoints.origins())
            .map(|origin| origin.host().to_owned())
            .collect()
    }
}
