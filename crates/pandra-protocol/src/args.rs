//! Harness arguments a user adds after `--` or in a target's `args`, checked against the flags
//! the adapter passes itself so that none is repeated or contradicted.

use std::ffi::OsString;

/// An argument the adapter passes to the harness, in each of its spellings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnedArg {
    /// The long form with its dashes, such as `--print`; for a harness that reads a short form
    /// as one whole token, such as Pi's `-ns`, that token with its one dash.
    pub long: &'static str,
    /// The letter of the short form, such as `p` for `-p`.
    pub short: Option<char>,
    /// The value it takes.
    pub value: ArgValue,
}

impl OwnedArg {
    /// A flag with only a long form.
    #[must_use]
    pub const fn long(long: &'static str, value: ArgValue) -> Self {
        Self {
            long,
            short: None,
            value,
        }
    }

    /// A flag with a long form and the short form `-letter`.
    #[must_use]
    pub const fn short(long: &'static str, letter: char, value: ArgValue) -> Self {
        Self {
            long,
            short: Some(letter),
            value,
        }
    }
}

/// The value an owned flag takes, which tells how many of the tokens after the flag are its.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgValue {
    /// None, as `--verbose`.
    Nothing,
    /// One, the next token whatever it is, as `--model x`.
    One,
    /// One if the next token does not start with `-`, as Claude Code's `--resume [value]`.
    Optional,
    /// Every next token up to one that starts with `-`, as Claude Code's `--mcp-config <configs...>`.
    Many,
}

/// The owned flags that `args` spell, as the user wrote them and without their values: `--model`
/// for `--model x` and `--model=x`, `-p` for the letter of `--print` inside `-pv`; in the order
/// they appear and once each. Only tokens that start with `-` are checked: a value or a prompt
/// is not told apart from a flag, because the arity of a flag the adapter does not know is
/// unknown. A lone `-` and the token `--` are not flags.
pub fn overlaps(args: &[OsString], owned: &[OwnedArg]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for arg in args {
        // Claude Code decodes arguments lossily, so a token that is not UTF-8 is checked the same way.
        for hit in token_overlaps(&arg.to_string_lossy(), owned) {
            if !found.contains(&hit) {
                found.push(hit);
            }
        }
    }
    found
}

/// `args` without the owned flags that [`overlaps`] finds and the values the harness would read
/// for them: the next tokens as [`ArgValue`] says, the rest of a token after `=` or after a short
/// form's letter (`-mx`), and, for [`ArgValue::Many`], also the next tokens after such an inline
/// value. The letters of a short cluster that are not owned stay (`-v` of `-pv`), and every other
/// token stays as given; a cluster that loses a letter is written again from its text decoded
/// lossily, as the harness reads it.
pub fn without_owned(args: &[OsString], owned: &[OwnedArg]) -> Vec<OsString> {
    let mut kept = Vec::with_capacity(args.len());
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let Some(found) = token_without_owned(&arg.to_string_lossy(), owned) else {
            kept.push(arg.clone());
            continue;
        };
        kept.extend(found.rest.map(OsString::from));
        let flag_like = |next: &&OsString| next.to_string_lossy().starts_with('-');
        match found.takes {
            ArgValue::Nothing => {}
            ArgValue::One => {
                args.next();
            }
            ArgValue::Optional => {
                args.next_if(|next| !flag_like(next));
            }
            ArgValue::Many => while args.next_if(|next| !flag_like(next)).is_some() {},
        }
    }
    kept
}

/// What is left of a token that spells an owned flag, and what it takes of the tokens after it.
struct Stripped {
    /// The short cluster's letters that are not owned, as a token; `None` when nothing is left.
    rest: Option<String>,
    /// The value the flag reads from the tokens after it.
    takes: ArgValue,
}

/// The token without the owned flags it spells, or `None` when it spells none; spellings are
/// told apart in the order [`token_overlaps`] tells them.
fn token_without_owned(token: &str, owned: &[OwnedArg]) -> Option<Stripped> {
    // A value given inline still lets a variadic flag read the tokens after it.
    let after_inline = |value: ArgValue| match value {
        ArgValue::Many => ArgValue::Many,
        _ => ArgValue::Nothing,
    };
    if let Some(flag) = owned.iter().find(|flag| flag.long == token) {
        return Some(Stripped {
            rest: None,
            takes: flag.value,
        });
    }
    if let Some(cluster) = token
        .strip_prefix('-')
        .filter(|rest| !rest.starts_with('-'))
    {
        let mut letters = String::new();
        let mut takes = None;
        for (at, letter) in cluster.char_indices() {
            let Some(flag) = owned.iter().find(|flag| flag.short == Some(letter)) else {
                letters.push(letter);
                continue;
            };
            if flag.value == ArgValue::Nothing {
                takes = Some(ArgValue::Nothing);
                continue;
            }
            // The rest of the token is the letter's value, as in `-mx`.
            let inline = at + letter.len_utf8() < cluster.len();
            takes = Some(if inline {
                after_inline(flag.value)
            } else {
                flag.value
            });
            break;
        }
        return takes.map(|takes| Stripped {
            rest: (!letters.is_empty()).then(|| format!("-{letters}")),
            takes,
        });
    }
    let (name, _) = token.split_once('=')?;
    owned
        .iter()
        .find(|flag| flag.long == name && name.starts_with("--"))
        .map(|flag| Stripped {
            rest: None,
            takes: after_inline(flag.value),
        })
}

/// The owned flags one token spells: a single-dash token that is an owned flag's whole token, or
/// otherwise one flag per letter of a short cluster.
fn token_overlaps(token: &str, owned: &[OwnedArg]) -> Vec<String> {
    if let Some(flag) = owned.iter().find(|flag| flag.long == token) {
        return vec![flag.long.to_owned()];
    }
    if let Some(cluster) = token
        .strip_prefix('-')
        .filter(|rest| !rest.starts_with('-'))
    {
        // A short cluster such as `-pv` is one flag per letter.
        return owned
            .iter()
            .filter_map(|flag| flag.short)
            .filter(|letter| cluster.contains(*letter))
            .map(|letter| format!("-{letter}"))
            .collect();
    }
    if token.starts_with("--") && token.len() > 2 {
        let name = token.split_once('=').map_or(token, |(name, _)| name);
        return owned
            .iter()
            .filter(|flag| flag.long == name)
            .map(|flag| flag.long.to_owned())
            .collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flags in each spelling the checker tells apart: long only, and long with a letter.
    const OWNED: &[OwnedArg] = &[
        OwnedArg {
            long: "--mcp-config",
            short: None,
            value: ArgValue::Many,
        },
        OwnedArg {
            long: "--cd",
            short: Some('C'),
            value: ArgValue::One,
        },
        OwnedArg {
            long: "--model",
            short: None,
            value: ArgValue::One,
        },
        OwnedArg {
            long: "--settings",
            short: None,
            value: ArgValue::One,
        },
        OwnedArg {
            long: "--print",
            short: Some('p'),
            value: ArgValue::Nothing,
        },
        OwnedArg {
            long: "--resume",
            short: Some('r'),
            value: ArgValue::Optional,
        },
    ];

    fn check(args: &[&str]) -> Vec<String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        overlaps(&args, OWNED)
    }

    /// Pi's spellings: two-letter short forms that Pi reads as whole tokens, beside one-letter
    /// ones.
    const PI_OWNED: &[OwnedArg] = &[
        OwnedArg {
            long: "--no-skills",
            short: None,
            value: ArgValue::Nothing,
        },
        OwnedArg {
            long: "-ns",
            short: None,
            value: ArgValue::Nothing,
        },
        OwnedArg {
            long: "-na",
            short: None,
            value: ArgValue::Nothing,
        },
        OwnedArg {
            long: "--approve",
            short: Some('a'),
            value: ArgValue::Nothing,
        },
        OwnedArg {
            long: "--continue",
            short: Some('c'),
            value: ArgValue::Nothing,
        },
    ];

    #[test]
    fn whole_token_short_forms_are_found_before_letters() {
        let cases: &[(&str, &[&str])] = &[
            ("-ns", &["-ns"]),
            ("-na", &["-na"]),
            ("-a", &["-a"]),
            ("-c", &["-c"]),
            ("-nt", &[]),
            ("-xt", &[]),
            ("-nbt", &[]),
        ];
        for (token, expected) in cases {
            assert_eq!(
                overlaps(&[OsString::from(token)], PI_OWNED),
                *expected,
                "token {token}"
            );
        }
    }

    #[test]
    fn spellings_of_owned_flags_are_found_and_other_tokens_pass() {
        let cases: &[(&[&str], &[&str])] = &[
            (&["--add-dir", "/x"], &[]),
            (&["--model", "x"], &["--model"]),
            (&["--settings={}"], &["--settings"]),
            (&["-pv"], &["-p"]),
            (&["-r", "abc"], &["-r"]),
            (&["prompt text"], &[]),
            (&["-", "--"], &[]),
            (&["--model", "--model=x", "-p"], &["--model", "-p"]),
        ];
        for (args, expected) in cases {
            assert_eq!(check(args), *expected, "args {args:?}");
        }
        let not_utf8 = std::os::unix::ffi::OsStringExt::from_vec(b"--model=\xff".to_vec());
        assert_eq!(overlaps(&[not_utf8], OWNED), ["--model"]);
    }

    /// Each owned flag goes with the value the harness would read for it, and every other token
    /// stays: a variadic flag's values up to the next flag, an optional value only when it does
    /// not look like a flag, and the unowned letters of a short cluster.
    #[test]
    fn owned_flags_go_with_their_values_and_the_rest_stays() {
        let cases: &[(&[&str], &[&str])] = &[
            (&["--model", "x", "--add-dir", "/a"], &["--add-dir", "/a"]),
            (&["--model", "-x", "--add-dir"], &["--add-dir"]),
            (
                &["--add-dir", "/a", "--model=x", "p"],
                &["--add-dir", "/a", "p"],
            ),
            (&["-pv", "p"], &["-v", "p"]),
            (&["-p", "p"], &["p"]),
            (&["-r", "abc", "-v"], &["-v"]),
            (&["-r", "-v"], &["-v"]),
            (
                &["--mcp-config", "a", "b", "--add-dir", "/a"],
                &["--add-dir", "/a"],
            ),
            (&["--mcp-config=a", "b", "-v", "c"], &["-v", "c"]),
            (&["-vC/x", "p"], &["-v", "p"]),
            (&["-vC", "/x", "p"], &["-v", "p"]),
            (&["--settings"], &[]),
            (
                &["prompt text", "-", "--", "--add-dir=/a"],
                &["prompt text", "-", "--", "--add-dir=/a"],
            ),
        ];
        for (args, expected) in cases {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let expected: Vec<OsString> = expected.iter().map(OsString::from).collect();
            assert_eq!(without_owned(&args, OWNED), expected, "args {args:?}");
        }
        assert_eq!(
            without_owned(&["-ns".into(), "-nt".into()], PI_OWNED),
            [OsString::from("-nt")]
        );
    }
}
