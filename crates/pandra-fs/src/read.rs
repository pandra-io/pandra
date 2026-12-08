//! A read of a file or a stream bounded by a cap.

use std::io::{self, Read};

/// The bytes of `reader`, or `None` when it holds more than `max` bytes.
///
/// It reads at most `max + 1` bytes and returns `None` when it read that many, so a source larger
/// than the cap, or one that grew after its size was read, is refused without reading it past
/// that byte.
///
/// # Errors
///
/// The error of reading `reader`.
pub fn read_capped(reader: impl Read, max: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    reader.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |len| len > max) {
        return Ok(None);
    }
    Ok(Some(bytes))
}
