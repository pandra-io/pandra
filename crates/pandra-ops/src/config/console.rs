//! `[console]`: the settings of the console, read for it when it opens.

use pandra_config::ConfigRead;

use super::load::load;
use crate::Context;

/// Whether the console reads the mouse: `false` only when the file reads and sets
/// `console.mouse = false`. Without a file, with `--no-config`, and for a file that cannot be
/// read, whose problems the panels show, the console reads the mouse.
pub fn console_mouse(cx: &Context) -> bool {
    match load(cx) {
        Ok(ConfigRead::Read(config)) => config.console.mouse.is_none_or(|mouse| mouse.value),
        _ => true,
    }
}
