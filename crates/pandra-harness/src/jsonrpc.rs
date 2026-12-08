//! What the codecs of harnesses that speak JSON-RPC share: the request IDs they send and the
//! error code of a method they do not serve.

use std::collections::BTreeMap;

/// The JSON-RPC error code for a method the receiver does not offer.
pub const METHOD_NOT_FOUND: i64 = -32601;

/// Outbound JSON-RPC requests waiting for a response, numbered from `1`.
#[derive(Debug)]
pub struct PendingRequests<T> {
    next_id: u64,
    waiting: BTreeMap<u64, T>,
}

impl<T> Default for PendingRequests<T> {
    /// An empty table whose first allocated request ID is `1`.
    fn default() -> Self {
        Self {
            next_id: 1,
            waiting: BTreeMap::new(),
        }
    }
}

impl<T> PendingRequests<T> {
    /// Allocates the next request ID and records `value` as waiting for its response.
    pub fn allocate(&mut self, value: T) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.waiting.insert(id, value);
        id
    }

    /// Removes and returns the value waiting for `id`, if any.
    pub fn take(&mut self, id: u64) -> Option<T> {
        self.waiting.remove(&id)
    }
}
