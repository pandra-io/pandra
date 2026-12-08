//! The network of a VM run as people read it: the dry run's `Network` section, and the
//! destinations a run refused, listed at its end.

use std::fmt::Write as _;
use std::path::Path;

use pandra_package::{ShellCommand, ShownCommand, Untrusted};
use pandra_protocol::{NetworkDestination, NetworkSection, RefusedDestination};

use crate::render::table;

/// The `Network` section: the preset, each destination with what put it there (a configured one
/// with its key, file, and line), and each published port as `127.0.0.1:HOST -> GUEST`.
pub(crate) fn render_network(section: &NetworkSection) -> String {
    let mut text = format!("\nNetwork     {}\n", section.preset);
    let rows: Vec<[String; 2]> = section
        .destinations
        .iter()
        .map(|destination| {
            [
                Untrusted(&destination.destination).to_string(),
                source_text(destination),
            ]
        })
        .chain(section.publish.iter().map(|spec| {
            [
                format!("127.0.0.1:{} -> {}", spec.host_port(), spec.guest_port()),
                "published".to_owned(),
            ]
        }))
        .collect();
    for line in table(&rows).lines() {
        let _ = writeln!(text, "  {}", line.trim_end());
    }
    text
}

/// What put `destination` in the rules; a configured one names its key, file, and line.
fn source_text(destination: &NetworkDestination) -> String {
    let Some(origin) = &destination.origin else {
        return Untrusted(&destination.source).to_string();
    };
    let file = origin
        .file
        .as_deref()
        .and_then(|file| Path::new(file).file_name())
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    format!(
        "{} ({}:{})",
        ShellCommand(origin.key.as_deref().unwrap_or_default()),
        Untrusted(&file),
        origin.line.unwrap_or_default()
    )
}

/// Whether the session of a run's refusals is still there to allow them for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefusedSession {
    Kept,
    Removed,
}

/// The list a VM run ends with: each refused destination, in the order refused, with the command
/// that allows it for the session, then how many more refusals of other destinations there were;
/// empty when nothing was refused. A removed session's list names `--allow-host` instead.
pub(crate) fn render_refused(
    refused: &[RefusedDestination],
    refused_beyond_limit: u64,
    session: RefusedSession,
) -> String {
    if refused.is_empty() && refused_beyond_limit == 0 {
        return String::new();
    }
    let noun = if refused.len() == 1 {
        "destination"
    } else {
        "destinations"
    };
    let mut text = format!("refused {} {noun}:\n", refused.len());
    for destination in refused {
        let host = Untrusted(&destination.host);
        match destination.port {
            Some(port) => {
                let _ = writeln!(text, "  {host}:{port}");
            }
            None => {
                let _ = writeln!(text, "  {host}");
            }
        }
        match (&destination.allow_command, session) {
            (_, RefusedSession::Removed) => {}
            // The command as printed is already quoted for a shell, and never cut.
            (Some(command), RefusedSession::Kept) => {
                let _ = writeln!(
                    text,
                    "    To allow it for this session:\n      {}",
                    ShownCommand(command)
                );
            }
            (None, RefusedSession::Kept) => {
                text.push_str("    Allowing it would not help; its warning says why\n");
            }
        }
    }
    if refused_beyond_limit > 0 {
        let _ = writeln!(
            text,
            "and {refused_beyond_limit} more refused connections to other destinations"
        );
    }
    if session == RefusedSession::Removed {
        text.push_str(
            "The session was removed; a new run allows a destination with --allow-host\n",
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use pandra_protocol::RefusedDestination;

    use super::{RefusedSession, render_refused};

    fn refused(host: &str, port: Option<u16>, command: Option<&str>) -> RefusedDestination {
        RefusedDestination {
            host: host.to_owned(),
            port,
            allow_command: command.map(str::to_owned),
        }
    }

    #[test]
    fn the_refused_list() {
        let one = [refused(
            "example.com",
            None,
            Some("pandra policy allow host s1 example.com"),
        )];
        let two = [
            refused(
                "example.com",
                Some(443),
                Some("pandra policy allow host s1 example.com"),
            ),
            refused("10.0.0.7", Some(5432), None),
        ];
        let long = format!(
            "pandra --config-file '/home/o'\\''brien/c.toml' policy allow host s1 {}.test",
            "a".repeat(250)
        );
        let quoted = [refused("x.test", None, Some(&long))];
        let quoted_text = format!(
            "refused 1 destination:\n  x.test\n    To allow it for this session:\n      {long}\n"
        );
        let removed_text = "refused 1 destination:\n  example.com\nThe session was removed; a new run allows a destination with --allow-host\n";
        assert_eq!(
            render_refused(&quoted, 0, RefusedSession::Kept),
            quoted_text,
            "a long command with a quote"
        );
        assert_eq!(
            render_refused(&one, 0, RefusedSession::Removed),
            removed_text,
            "a removed session"
        );
        let rows: [(&str, &[RefusedDestination], u64, &str); 4] = [
            ("none", &[], 0, ""),
            (
                "one",
                &one,
                0,
                "refused 1 destination:\n  example.com\n    To allow it for this session:\n      pandra policy allow host s1 example.com\n",
            ),
            (
                "two, one without a command",
                &two,
                0,
                "refused 2 destinations:\n  example.com:443\n    To allow it for this session:\n      pandra policy allow host s1 example.com\n  10.0.0.7:5432\n    Allowing it would not help; its warning says why\n",
            ),
            (
                "more past the record",
                &one,
                7,
                "refused 1 destination:\n  example.com\n    To allow it for this session:\n      pandra policy allow host s1 example.com\nand 7 more refused connections to other destinations\n",
            ),
        ];
        for (name, list, beyond, text) in rows {
            assert_eq!(
                render_refused(list, beyond, RefusedSession::Kept),
                text,
                "{name}"
            );
        }
    }
}
