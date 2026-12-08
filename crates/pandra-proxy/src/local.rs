//! Token endpoints the proxy answers itself: a guest's request for a new token gets the same
//! placeholder back and never reaches the provider.

use http_body_util::{BodyExt as _, Full};
use hyper::body::Bytes;
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue};
use hyper::{Method, Response};

use crate::Origin;
use crate::server::BoxBody;

/// The answers of a plan's local endpoints, each body filled once; a run has one or two.
#[derive(Debug, Default)]
pub(crate) struct LocalAnswers(Vec<(Origin, &'static str, Bytes)>);

impl LocalAnswers {
    /// Keeps `body` as the answer to `path` on `origin`, in place of an earlier one.
    pub(crate) fn insert(&mut self, origin: Origin, path: &'static str, body: Vec<u8>) {
        self.0
            .retain(|(answered, at, _)| !(*answered == origin && *at == path));
        self.0.push((origin, path, Bytes::from(body)));
    }

    /// Whether there is no endpoint.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The origins of the endpoints.
    pub(crate) fn origins(&self) -> impl Iterator<Item = &Origin> {
        self.0.iter().map(|(origin, _, _)| origin)
    }

    /// The answer to a request with `method` for `path` on `origin`, when it is a `POST` to an
    /// endpoint; `path` has no query.
    pub(crate) fn answer(
        &self,
        origin: &Origin,
        method: &Method,
        path: &str,
    ) -> Option<Response<BoxBody>> {
        if method != Method::POST {
            return None;
        }
        let (_, _, body) = self
            .0
            .iter()
            .find(|(answered, at, _)| answered == origin && *at == path)?;
        let mut response = Response::new(
            Full::new(body.clone())
                .map_err(|never| match never {})
                .boxed(),
        );
        let headers = response.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        Some(response)
    }
}
