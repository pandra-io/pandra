//! Registry hosts: what `pandra auth` accepts, the keys credentials are filed under, and the
//! address and scheme requests go to.

use std::net::Ipv4Addr;

use pandra_package::RECOGNIZED_GIT_HOSTS;
use pandra_protocol::{OciReference, normalized_registry};

use crate::HostError;

/// Docker Hub's identity host.
const DOCKER_HUB: &str = "docker.io";

/// A registry host and port, normalized as references write it: the host in lowercase, and Docker
/// Hub as `docker.io`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RegistryHost(String);

/// How a registry is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// HTTPS, for every registry but a loopback one.
    Https,
    /// Plain HTTP, for a loopback registry.
    Http,
}

impl RegistryHost {
    /// Reads a host typed for `pandra auth`: `host[:port]`, or `oci://host[:port]`, which also
    /// accepts a recognized Git host.
    ///
    /// # Errors
    ///
    /// [`HostError::NotAHost`] for another scheme, a path, user information, whitespace, empty
    /// input, or a host or port references refuse; [`HostError::GitHost`] for a recognized Git
    /// host without `oci://`.
    pub fn parse(input: &str) -> Result<RegistryHost, HostError> {
        let not_a_host = || HostError::NotAHost {
            input: input.to_owned(),
        };
        let (explicit, rest) = match input.strip_prefix("oci://") {
            Some(rest) => (true, rest),
            None => (false, input),
        };
        if rest.is_empty()
            || rest.contains("://")
            || rest.contains(['/', '@'])
            || rest.chars().any(char::is_whitespace)
        {
            return Err(not_a_host());
        }
        let host = RegistryHost(normalized_registry(rest).map_err(|_| not_a_host())?);
        if !explicit && RECOGNIZED_GIT_HOSTS.contains(&host.host_part()) {
            return Err(HostError::GitHost { host: host.0 });
        }
        Ok(host)
    }

    /// The registry of `reference`, which references normalize already.
    pub fn of(reference: &OciReference) -> RegistryHost {
        RegistryHost(reference.registry.clone())
    }

    /// The normalized `host[:port]`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is Docker Hub.
    pub fn is_docker_hub(&self) -> bool {
        self.0 == DOCKER_HUB
    }

    /// The key Docker's configuration files this registry's credentials under:
    /// `https://index.docker.io/v1/` for Docker Hub, else `host[:port]`.
    pub fn docker_key(&self) -> String {
        if self.is_docker_hub() {
            "https://index.docker.io/v1/".to_owned()
        } else {
            self.0.clone()
        }
    }

    /// The base URL of the registry's API: Docker Hub's is `https://registry-1.docker.io`.
    pub fn api_base(&self, scheme: Scheme) -> String {
        if self.is_docker_hub() {
            return "https://registry-1.docker.io".to_owned();
        }
        let scheme = match scheme {
            Scheme::Https => "https",
            Scheme::Http => "http",
        };
        format!("{scheme}://{}", self.0)
    }

    /// Whether the host is `localhost`, an address in `127.0.0.0/8`, or `[::1]`.
    pub fn is_loopback(&self) -> bool {
        is_loopback_host(self.host_part())
    }

    /// The host without its port.
    fn host_part(&self) -> &str {
        let end = if self.0.starts_with('[') {
            self.0.find(']').map_or(self.0.len(), |end| end + 1)
        } else {
            self.0.find(':').unwrap_or(self.0.len())
        };
        &self.0[..end]
    }
}

/// Whether `host`, without a port, is `localhost`, an address in `127.0.0.0/8`, or `[::1]`.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host == "[::1]"
        || host
            .parse::<Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_follow_c12_9() {
        let rows: [(&str, Result<&str, &str>); 10] = [
            ("oci://codeberg.org", Ok("codeberg.org")),
            ("localhost:5000", Ok("localhost:5000")),
            ("[::1]:5000", Ok("[::1]:5000")),
            ("ghcr.io:443", Ok("ghcr.io:443")),
            ("github.com", Err("git")),
            ("https://ghcr.io", Err("not")),
            ("ghcr.io/acme", Err("not")),
            ("user@ghcr.io", Err("not")),
            ("oci://", Err("not")),
            ("", Err("not")),
        ];
        for (input, expected) in rows {
            let actual = match RegistryHost::parse(input) {
                Ok(host) => Ok(host.0),
                Err(HostError::GitHost { .. }) => Err("git"),
                Err(HostError::NotAHost { .. }) => Err("not"),
            };
            assert_eq!(actual, expected.map(str::to_owned), "{input:?}");
        }
        let hub = RegistryHost::parse("docker.io").expect("Docker Hub");
        assert!(hub.is_docker_hub());
        assert_eq!(hub.docker_key(), "https://index.docker.io/v1/");
        assert_eq!(hub.api_base(Scheme::Https), "https://registry-1.docker.io");
        let local = RegistryHost::parse("localhost:5000").expect("a local registry");
        assert_eq!(local.docker_key(), "localhost:5000");
        assert_eq!(local.api_base(Scheme::Http), "http://localhost:5000");
        for loopback in ["127.0.0.1", "127.1.2.3:5000", "localhost", "[::1]:5000"] {
            let host = RegistryHost::parse(loopback).expect(loopback);
            assert!(host.is_loopback(), "{loopback}");
        }
        for remote in ["ghcr.io", "128.0.0.1", "localhost.example"] {
            let host = RegistryHost::parse(remote).expect(remote);
            assert!(!host.is_loopback(), "{remote}");
        }
    }
}
