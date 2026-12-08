//! The source of the current time.

use std::fmt;
use std::time::SystemTime;

/// The current time, supplied by the frontend so that no library crate reads the system clock.
pub trait Clock: Send + Sync + fmt::Debug {
    /// The current time.
    fn now(&self) -> SystemTime;
}
