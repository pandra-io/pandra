//! Whether network access is allowed.

/// Whether an operation may use the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkMode {
    /// The network may be used.
    #[default]
    Online,
    /// Only local data may be used.
    Offline,
}
