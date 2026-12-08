//! The one holder of a resolved secret value.

use std::fmt;

use zeroize::Zeroize;

/// A secret value: UTF-8, wiped from memory on drop.
///
/// It has no `Clone`, `Display`, or `Serialize`, so it cannot be copied or formatted by accident;
/// its `Debug` prints `[redacted]`. Callers check the bytes before building one.
pub struct SecretValue(String);

impl SecretValue {
    /// Wraps a value read from a source.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// The value, for the one place that uses it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The one explicit copy, for binding one value to several places.
    #[must_use]
    pub fn duplicate(&self) -> SecretValue {
        Self(self.0.clone())
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl Drop for SecretValue {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts() {
        let v = SecretValue::new("s3cret".into());
        assert_eq!(format!("{v:?}"), "[redacted]");
        assert_eq!(v.expose(), "s3cret");
    }
}
