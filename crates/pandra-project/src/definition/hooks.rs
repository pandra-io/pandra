//! The `[[hooks]]` entries: an event of the run and the file of the project's `hooks/` that the
//! harness runs on it.

use pandra_package::{HookEvent, MAX_TIMEOUT_SECONDS, Matcher, PackagePath};

use super::HookEntry;
use super::parse::{Field, Walker, find};

/// The keys of a `[[hooks]]` entry.
const HOOK_KEYS: [&str; 4] = ["event", "matcher", "command", "timeout"];

/// Validates `[[hooks]]`, an array of tables or an inline array of inline tables, and returns
/// the valid entries in the file's order.
pub(super) fn hooks(walker: &mut Walker<'_>, field: &Field<'_>) -> Vec<HookEntry> {
    let mut found = Vec::new();
    for at in walker.tables(field) {
        let fields = walker.fields(&at.path, at.table, &HOOK_KEYS);
        let before = walker.problem_count();
        // The field `key`, or `None` with the key reported missing.
        let required = |walker: &mut Walker<'_>, key: &str| {
            let field = find(&fields, key);
            if field.is_none() {
                walker.missing(at.offset, &format!("{}.{key}", at.path));
            }
            field
        };
        let event = required(walker, "event").and_then(|field| {
            walker.checked(field, |text| {
                text.parse::<HookEvent>().map_err(|error| error.to_string())
            })
        });
        let matcher = find(&fields, "matcher").and_then(|field| {
            if event.is_some_and(|event| !event.takes_matcher()) {
                walker.invalid_key(
                    field,
                    "is not taken by this event: only SessionStart, PreToolUse, and PostToolUse take a matcher",
                );
            }
            walker.checked(field, |text| {
                Matcher::parse(text).map_err(|error| error.to_string())
            })
        });
        let command =
            required(walker, "command").and_then(|field| walker.checked(field, hook_command));
        let timeout = find(&fields, "timeout").and_then(|field| {
            let seconds = walker.integer(field)?;
            let seconds = u32::try_from(seconds)
                .ok()
                .filter(|seconds| (1..=MAX_TIMEOUT_SECONDS).contains(seconds));
            if seconds.is_none() {
                walker.invalid_value(
                    field,
                    format!("must be a whole number of seconds from 1 to {MAX_TIMEOUT_SECONDS}"),
                );
            }
            seconds
        });
        if let (Some(event), Some(command)) = (event, command)
            && walker.problem_count() == before
        {
            found.push(HookEntry {
                event,
                matcher: matcher.flatten(),
                command,
                timeout,
                location: walker.locate(at.offset),
            });
        }
    }
    found
}

/// Accepts a path relative to the project that starts with `hooks/` and names a file below it,
/// without `.` or `..` segments.
fn hook_command(text: &str) -> Result<String, String> {
    // A package path has no empty, `.`, or `..` segment, so `hooks/` alone is refused too.
    if text.starts_with("hooks/") && PackagePath::try_new(text).is_ok() {
        Ok(text.to_owned())
    } else {
        Err(
            "must be a path relative to the project that starts with `hooks/` and names a file below it, without `.` or `..` segments"
                .to_owned(),
        )
    }
}
