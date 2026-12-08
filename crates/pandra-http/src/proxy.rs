//! Proxies from the environment snapshot, in libcurl's order, so Pandra's requests and the host
//! `git` it runs pick the same proxy.

use std::fmt;

use pandra_fs::EnvVars;

use crate::HttpError;

use hyper_util::client::proxy::matcher::Intercept;

/// The proxy schemes reqwest can use.
const SCHEMES: [&str; 4] = ["http", "https", "socks5", "socks5h"];

/// Hosts Pandra's own requests never send through a proxy, whatever `no_proxy` says, as Go's
/// proxy selection does for Docker and oras-go: a proxy cannot reach the user's own loopback, and
/// plain HTTP to a local registry would carry its credentials to the proxy in clear. The secret
/// proxy forwards the harness's requests as the harness's own `no_proxy` alone decides.
const LOOPBACK: &str = "localhost,127.0.0.0/8,::1";

/// A proxy URL with the name of the variable it came from.
type Named = (&'static str, String);

/// Builds the reqwest proxy of one kind.
type MakeProxy = fn(&str) -> reqwest::Result<reqwest::Proxy>;

/// The proxies the snapshot names, each with the variable it came from.
///
/// `Debug` shows only the variable names, because a proxy URL can carry a password.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Proxies {
    https: Option<Named>,
    http: Option<Named>,
    all: Option<Named>,
    no_proxy: Option<String>,
}

impl Proxies {
    /// Reads `https_proxy`, `http_proxy`, `all_proxy`, and `no_proxy`, each also in upper case.
    ///
    /// The lower case name wins when both are set; an empty value counts as unset; `HTTP_PROXY`
    /// is ignored when `REQUEST_METHOD` is set, since a CGI program gets request headers as
    /// `HTTP_*` variables; a value without `://` is read as `http://` and the value.
    ///
    /// # Errors
    ///
    /// [`HttpError::Proxy`] naming the variable whose value is not an `http`, `https`, `socks5`,
    /// or `socks5h` URL that reqwest accepts.
    pub fn from_env(env: &EnvVars) -> Result<Self, HttpError> {
        let cgi = pick(env, "REQUEST_METHOD", None).is_some();
        Ok(Self {
            https: proxy(env, "https_proxy", Some("HTTPS_PROXY"))?,
            http: proxy(env, "http_proxy", (!cgi).then_some("HTTP_PROXY"))?,
            all: proxy(env, "all_proxy", Some("ALL_PROXY"))?,
            no_proxy: pick(env, "no_proxy", Some("NO_PROXY"))
                .map(|(_, value)| value.to_string_lossy().into_owned()),
        })
    }

    /// The proxies as reqwest takes them, each with the `no_proxy` list.
    ///
    /// # Errors
    ///
    /// [`HttpError::Proxy`] when reqwest refuses a URL, which [`Proxies::from_env`] already checked.
    pub fn to_reqwest(&self) -> Result<Vec<reqwest::Proxy>, HttpError> {
        self.reqwest_proxies(self.no_proxy.as_deref())
    }

    /// [`Proxies::to_reqwest`] for Pandra's own requests, which never go through a proxy to a
    /// loopback host.
    pub(crate) fn to_reqwest_for_pandra(&self) -> Result<Vec<reqwest::Proxy>, HttpError> {
        let list = match &self.no_proxy {
            Some(list) => format!("{list},{LOOPBACK}"),
            None => LOOPBACK.to_owned(),
        };
        self.reqwest_proxies(Some(&list))
    }

    fn reqwest_proxies(&self, no_proxy: Option<&str>) -> Result<Vec<reqwest::Proxy>, HttpError> {
        let no_proxy = || no_proxy.and_then(reqwest::NoProxy::from_string);
        let mut proxies = Vec::new();
        let makers: [(&Option<Named>, MakeProxy); 3] = [
            (&self.https, |url| reqwest::Proxy::https(url)),
            (&self.http, |url| reqwest::Proxy::http(url)),
            (&self.all, |url| reqwest::Proxy::all(url)),
        ];
        for (proxy, make) in makers {
            if let Some((variable, url)) = proxy {
                let proxy = make(url).map_err(|_| proxy_error(variable))?;
                proxies.push(proxy.no_proxy(no_proxy()));
            }
        }
        Ok(proxies)
    }

    /// The upstream proxy for an HTTPS request to `authority` (`host:port`, an IPv6 address in
    /// brackets), or `None` to connect directly.
    ///
    /// The selection is hyper-util's matcher, the one reqwest uses for its own client, so a
    /// tunnel and a request reqwest sends apply `NO_PROXY` alike, and `https_proxy` falls back to
    /// `all_proxy`.
    pub fn upstream_for(&self, authority: &str) -> Option<Intercept> {
        fn url(proxy: Option<&Named>) -> &str {
            proxy.map_or("", |(_, url)| url.as_str())
        }
        let matcher = hyper_util::client::proxy::matcher::Matcher::builder()
            .https(url(self.https.as_ref()))
            .all(url(self.all.as_ref()))
            .no(self.no_proxy.as_deref().unwrap_or(""))
            .build();
        let uri = format!("https://{authority}/").parse::<http::Uri>().ok()?;
        matcher.intercept(&uri)
    }
}

impl fmt::Debug for Proxies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = |proxy: &Option<Named>| proxy.as_ref().map(|(name, _)| *name);
        f.debug_struct("Proxies")
            .field("https", &name(&self.https))
            .field("http", &name(&self.http))
            .field("all", &name(&self.all))
            .field("no_proxy", &self.no_proxy.is_some())
            .finish()
    }
}

/// The proxy URL one pair of variables names, checked.
fn proxy(
    env: &EnvVars,
    lower: &'static str,
    upper: Option<&'static str>,
) -> Result<Option<Named>, HttpError> {
    let Some((variable, value)) = pick(env, lower, upper) else {
        return Ok(None);
    };
    let value = value.to_str().ok_or_else(|| proxy_error(variable))?;
    let url = if value.contains("://") {
        value.to_owned()
    } else {
        format!("http://{value}")
    };
    let scheme = url.split_once("://").map_or("", |(scheme, _)| scheme);
    if !SCHEMES
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
    {
        return Err(proxy_error(variable));
    }
    reqwest::Proxy::all(url.as_str()).map_err(|_| proxy_error(variable))?;
    Ok(Some((variable, url)))
}

/// The first non-empty one of `lower` and `upper`, with its name.
fn pick<'a>(
    env: &'a EnvVars,
    lower: &'static str,
    upper: Option<&'static str>,
) -> Option<(&'static str, &'a std::ffi::OsStr)> {
    [Some(lower), upper].into_iter().flatten().find_map(|name| {
        env.get(name)
            .filter(|value| !value.is_empty())
            .map(|value| (name, value))
    })
}

fn proxy_error(variable: &str) -> HttpError {
    HttpError::Proxy {
        variable: variable.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> EnvVars {
        EnvVars::from_vars(
            vars.iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        )
    }

    #[test]
    fn proxies_follow_c7_3() {
        let read = |vars: &[(&str, &str)]| Proxies::from_env(&env(vars)).expect("valid proxies");
        let https = |vars| read(vars).https.map(|(_, url)| url);
        let http = |vars| read(vars).http.map(|(_, url)| url);
        assert_eq!(
            https(&[("https_proxy", "http://a"), ("HTTPS_PROXY", "http://b")]),
            Some("http://a".to_owned()),
            "lower case wins"
        );
        assert_eq!(
            https(&[("https_proxy", ""), ("HTTPS_PROXY", "http://b")]),
            Some("http://b".to_owned()),
            "an empty value counts as unset"
        );
        assert_eq!(
            http(&[("HTTP_PROXY", "http://p"), ("REQUEST_METHOD", "GET")]),
            None,
            "HTTP_PROXY under CGI"
        );
        assert_eq!(
            http(&[("http_proxy", "http://p"), ("REQUEST_METHOD", "GET")]),
            Some("http://p".to_owned()),
            "http_proxy under CGI"
        );
        assert_eq!(
            http(&[("HTTP_PROXY", "proxy:3128")]),
            Some("http://proxy:3128".to_owned()),
            "no scheme"
        );
        assert_eq!(
            read(&[("ALL_PROXY", "socks5h://p:1080")]).all,
            Some(("ALL_PROXY", "socks5h://p:1080".to_owned()))
        );
        match Proxies::from_env(&env(&[("HTTPS_PROXY", "ftp://p")])) {
            Err(HttpError::Proxy { variable }) => assert_eq!(variable, "HTTPS_PROXY"),
            other => panic!("an ftp proxy: {other:?}"),
        }
        let debug = format!("{:?}", read(&[("HTTPS_PROXY", "http://user:secret@p:1")]));
        assert!(!debug.contains("secret"), "{debug}");
    }
}
