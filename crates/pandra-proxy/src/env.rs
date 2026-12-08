//! The variables the harness gets so that its requests go through the proxy and trust its CA.

use std::collections::BTreeSet;
use std::net::IpAddr;

use pandra_fs::EnvVars;

use crate::bundle::CA_VARIABLES;

/// A variable's value for the launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyValue {
    /// The text itself.
    Text(String),
    /// The path of the certificate bundle in the run's private directory.
    BundlePath,
}

/// A variable the harness gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyVar {
    /// The variable's name.
    pub name: &'static str,
    /// Its value.
    pub value: ProxyValue,
}

/// A file the launch writes into the run's private directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyFile {
    /// The file's name in the directory.
    pub path: &'static str,
    /// Its contents.
    pub contents: Vec<u8>,
    /// Its permission bits.
    pub mode: u32,
}

/// The proxy, `NO_PROXY`, and certificate variables of the harness.
///
/// The four proxy variables point at the proxy, so plain HTTP requests reach it too; each of
/// `NO_PROXY` and `no_proxy` the run's environment sets is rewritten without the substitution
/// hosts; `NODE_USE_ENV_PROXY=1` makes Node's `fetch` honor the proxy; every certificate variable
/// names the bundle.
pub(crate) fn launch_vars(
    proxy_url: &str,
    run_env: &EnvVars,
    hosts: &BTreeSet<String>,
) -> Vec<ProxyVar> {
    let text = |name, value: &str| ProxyVar {
        name,
        value: ProxyValue::Text(value.to_owned()),
    };
    let mut vars: Vec<ProxyVar> = ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"]
        .into_iter()
        .map(|name| text(name, proxy_url))
        .collect();
    for name in ["NO_PROXY", "no_proxy"] {
        if let Some(value) = run_env.get_str(name) {
            vars.push(text(name, &no_proxy_without(value, hosts)));
        }
    }
    vars.push(text("NODE_USE_ENV_PROXY", "1"));
    vars.extend(CA_VARIABLES.into_iter().map(|name| ProxyVar {
        name,
        value: ProxyValue::BundlePath,
    }));
    vars
}

/// `value` without the entries that would let a request to a substitution host bypass the proxy.
///
/// Entries are split on commas and ASCII whitespace, as Claude Code reads them; an entry goes when
/// it is `*`, names a substitution host or one of its parent domains (a leading `.` or `*.`
/// ignored), because curl, hyper-util, and Node read a plain entry as the domain and its
/// subdomains, or is an IP address or CIDR range that contains a substitution host that is an IP
/// address, as Node and hyper-util match such entries (a cloud environment's
/// `127.0.0.0/8` would otherwise send a loopback server's requests around the proxy). Kept
/// entries keep their spelling.
fn no_proxy_without(value: &str, hosts: &BTreeSet<String>) -> String {
    value
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|entry| !entry.is_empty())
        .filter(|entry| !covers_any(entry, hosts))
        .collect::<Vec<_>>()
        .join(",")
}

fn covers_any(entry: &str, hosts: &BTreeSet<String>) -> bool {
    if entry == "*" {
        return true;
    }
    let domain = entry
        .strip_prefix("*.")
        .or_else(|| entry.strip_prefix('.'))
        .unwrap_or(entry)
        .to_ascii_lowercase();
    hosts.iter().any(|host| {
        *host == domain
            || host
                .strip_suffix(domain.as_str())
                .is_some_and(|rest| rest.ends_with('.'))
            || ip_of(host).is_some_and(|ip| range_contains(entry, ip))
    })
}

/// The address a host names, when it is an IP literal (an IPv6 one with or without brackets).
fn ip_of(host: &str) -> Option<IpAddr> {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()
}

/// Whether `entry`, an address or an `address/prefix` range, contains `ip`.
fn range_contains(entry: &str, ip: IpAddr) -> bool {
    let (address, prefix) = match entry.split_once('/') {
        Some((address, prefix)) => (address, prefix.parse::<u32>().ok()),
        None => (entry, None),
    };
    let Some(network) = ip_of(address) else {
        return false;
    };
    let (network, ip, bits) = match (network, ip) {
        (IpAddr::V4(network), IpAddr::V4(ip)) => {
            (u128::from(network.to_bits()), u128::from(ip.to_bits()), 32)
        }
        (IpAddr::V6(network), IpAddr::V6(ip)) => (network.to_bits(), ip.to_bits(), 128),
        _ => return false,
    };
    let prefix = match prefix {
        Some(prefix) if prefix <= bits => prefix,
        Some(_) => return false,
        None => bits,
    };
    // The host bits below the prefix are ignored on both sides.
    let ignored = bits - prefix;
    ignored >= 128 || (network >> ignored) == (ip >> ignored)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn no_proxy_rewrite_rows() {
        let hosts = BTreeSet::from(["mcp.slack.com".to_owned(), "10.1.2.3".to_owned()]);
        for (value, expect) in [
            ("localhost,127.0.0.1", "localhost,127.0.0.1"),
            // A plain entry covers mcp.slack.com, as curl and Node read it.
            ("slack.com", ""),
            (
                "slack.com,.slack.com,*.slack.com,notslack.com",
                "notslack.com",
            ),
            // A range or an address that contains an IP host goes; a port is kept.
            ("10.0.0.0/8,10.1.2.3,mcp.slack.com:443", "mcp.slack.com:443"),
            // A cloud environment's loopback ranges, against 10.1.2.3: only containing ranges go.
            (
                "127.0.0.0/8,0.0.0.0/0,10.1.2.0/24,10.1.3.0/24,::/0,10.1.2.3/40",
                "127.0.0.0/8,10.1.3.0/24,::/0,10.1.2.3/40",
            ),
            ("*", ""),
            (" a.example , MCP.SLACK.COM ,, ", "a.example"),
            ("", ""),
            // Space-separated, as Claude Code accepts it.
            ("localhost mcp.slack.com", "localhost"),
        ] {
            assert_eq!(no_proxy_without(value, &hosts), expect, "{value}");
        }
    }

    #[test]
    fn no_proxy_rewrite_covers_loopback_hosts() {
        let hosts = BTreeSet::from(["127.0.0.1".to_owned(), "[::1]".to_owned()]);
        assert_eq!(
            no_proxy_without(
                "localhost,127.0.0.1,::1,127.0.0.0/8,0.0.0.0/8,::,169.254.0.0/16,::/0",
                &hosts
            ),
            "localhost,0.0.0.0/8,::,169.254.0.0/16",
            "the environment of this cloud, against 127.0.0.1 and ::1"
        );
    }

    #[test]
    fn launch_vars_follow_c9_16() {
        let run_env = EnvVars::from_vars(
            [
                ("NO_PROXY", "localhost,mcp.slack.com"),
                ("HTTPS_PROXY", "http://corp:3128"),
                ("HTTP_PROXY", "http://corp:3128"),
            ]
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        );
        let hosts = BTreeSet::from(["mcp.slack.com".to_owned()]);
        let url = "http://pandra:t@127.0.0.1:1";
        let text = |name, value: &str| ProxyVar {
            name,
            value: ProxyValue::Text(value.to_owned()),
        };
        let bundle = |name| ProxyVar {
            name,
            value: ProxyValue::BundlePath,
        };
        let expected = vec![
            text("HTTPS_PROXY", url),
            text("HTTP_PROXY", url),
            text("https_proxy", url),
            text("http_proxy", url),
            text("NO_PROXY", "localhost"),
            text("NODE_USE_ENV_PROXY", "1"),
            bundle("SSL_CERT_FILE"),
            bundle("REQUESTS_CA_BUNDLE"),
            bundle("CURL_CA_BUNDLE"),
            bundle("NODE_EXTRA_CA_CERTS"),
            bundle("CODEX_CA_CERTIFICATE"),
            bundle("GIT_SSL_CAINFO"),
            bundle("CARGO_HTTP_CAINFO"),
            bundle("PIP_CERT"),
            bundle("BUNDLE_SSL_CA_CERT"),
            bundle("npm_config_cafile"),
        ];
        assert_eq!(launch_vars(url, &run_env, &hosts), expected);
    }
}
