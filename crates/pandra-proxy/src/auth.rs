//! The run's proxy token: the password of the proxy URL, checked on every request.

use base64::Engine as _;
use pandra_fs::{random_bytes, to_hex};
use subtle::ConstantTimeEq as _;

use crate::ProxyError;

/// The token of one run, as the URL carries it and as `Proxy-Authorization` must present it.
pub(crate) struct ProxyToken {
    hex: String,
    /// The base64 of `pandra:<hex>`, which follows `Basic `.
    expected: Vec<u8>,
}

impl std::fmt::Debug for ProxyToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProxyToken([redacted])")
    }
}

/// The scheme of the expected credentials, compared without case.
const BASIC: &[u8] = b"Basic ";

impl ProxyToken {
    /// 32 random bytes as 64 hex digits.
    pub(crate) fn generate() -> Result<ProxyToken, ProxyError> {
        let hex = to_hex(&random_bytes::<32>().map_err(ProxyError::Random)?);
        let expected = base64::engine::general_purpose::STANDARD
            .encode(format!("pandra:{hex}"))
            .into_bytes();
        Ok(ProxyToken { hex, expected })
    }

    /// The proxy URL a client derives Basic credentials from.
    pub(crate) fn url(&self, port: u16) -> String {
        format!("http://pandra:{}@127.0.0.1:{port}", self.hex)
    }

    /// Whether some `Proxy-Authorization` value presents the token.
    pub(crate) fn authorizes(&self, headers: &hyper::HeaderMap) -> bool {
        headers
            .get_all(hyper::header::PROXY_AUTHORIZATION)
            .iter()
            .any(|value| {
                let value = value.as_bytes().trim_ascii();
                value.len() > BASIC.len()
                    && value[..BASIC.len()].eq_ignore_ascii_case(BASIC)
                    && bool::from(value[BASIC.len()..].ct_eq(&self.expected))
            })
    }
}
