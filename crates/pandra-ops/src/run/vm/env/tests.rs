use std::path::Path;

use pandra_fs::EnvVars;
use pandra_protocol::InteractionMode;

use super::guest_base;

/// The variables the guest user gets in every row: `PATH` is each row's own.
const USER: [(&str, &str); 4] = [
    ("HOME", "/home/agent"),
    ("USER", "agent"),
    ("LOGNAME", "agent"),
    ("SHELL", "/bin/bash"),
];

const DEFAULT_PATH: &str = "/h/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn vars(pairs: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        pairs
            .iter()
            .map(|(name, value)| ((*name).into(), (*value).into())),
    )
}

/// `extra` on top of the guest user's variables.
fn expected(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = USER
        .iter()
        .chain(extra)
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    all.sort();
    all
}

/// A row: its name, the image's variables, the host's, the interaction, and the variables wanted
/// besides the guest user's.
type Row<'a> = (
    &'a str,
    &'a [(&'a str, &'a str)],
    &'a [(&'a str, &'a str)],
    InteractionMode,
    &'a [(&'a str, &'a str)],
);

#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per rule")]
fn guest_base_rows() {
    let headless = InteractionMode::Headless;
    let tui = InteractionMode::Tui;
    let rows: [Row<'_>; 10] = [
        (
            "image_variables",
            &[("IMAGE_MARK", "1"), ("", "nameless"), ("PANDRA_GUEST", "0")],
            &[],
            headless,
            &[
                ("IMAGE_MARK", "1"),
                ("PANDRA_GUEST", "0"),
                ("PATH", DEFAULT_PATH),
            ],
        ),
        (
            "home_user_shell",
            &[
                ("HOME", "/root"),
                ("USER", "root"),
                ("LOGNAME", "root"),
                ("SHELL", "/bin/sh"),
            ],
            &[("HOME", "/Users/me"), ("USER", "me"), ("SHELL", "/bin/zsh")],
            headless,
            &[("PATH", DEFAULT_PATH)],
        ),
        (
            "path",
            &[("PATH", "/usr/bin:/bin")],
            &[("PATH", "/opt/homebrew/bin:/usr/bin")],
            headless,
            &[("PATH", "/h/bin:/usr/bin:/bin")],
        ),
        (
            "path_default",
            &[("PATH", "")],
            &[],
            headless,
            &[("PATH", DEFAULT_PATH)],
        ),
        (
            "term_one_shot",
            &[],
            &[("TERM", "xterm-256color")],
            headless,
            &[("PATH", DEFAULT_PATH)],
        ),
        (
            "term_tui",
            &[("TERM", "vt100")],
            &[("TERM", "xterm-256color")],
            tui,
            &[("PATH", DEFAULT_PATH), ("TERM", "xterm-256color")],
        ),
        (
            "term_unset_on_the_host",
            &[("TERM", "vt100")],
            &[],
            tui,
            &[("PATH", DEFAULT_PATH), ("TERM", "vt100")],
        ),
        (
            "locale",
            &[("LANG", "de_DE.UTF-8")],
            &[
                ("LANG", "en_US.UTF-8"),
                ("LC_ALL", "C"),
                ("LC_CTYPE", "ja_JP.UTF-8"),
                ("LC_MESSAGES", "POSIX"),
                ("LC_TIME", "C.UTF-8"),
                ("LC_NUMERIC", "c.utf8"),
                ("LCX", "C"),
            ],
            headless,
            &[
                ("LANG", "C.UTF-8"),
                ("LC_ALL", "C"),
                ("LC_CTYPE", "C.UTF-8"),
                ("LC_MESSAGES", "POSIX"),
                ("LC_NUMERIC", "C.UTF-8"),
                ("LC_TIME", "C.UTF-8"),
                ("PATH", DEFAULT_PATH),
            ],
        ),
        (
            "empty_locale",
            &[],
            &[("LC_ALL", ""), ("LANG", "C")],
            headless,
            &[("LANG", "C"), ("PATH", DEFAULT_PATH)],
        ),
        (
            "nothing_else",
            &[],
            &[
                ("AWS_SECRET_ACCESS_KEY", "canary"),
                ("SSH_AUTH_SOCK", "/tmp/agent.sock"),
                ("PANDRA_CONFIG_FILE", "/Users/me/pandra.toml"),
                ("PANDRA_HOST_HOME", "/Users/me"),
                ("TMPDIR", "/var/folders/x"),
                ("LANGUAGE", "en"),
                ("COLORTERM", "truecolor"),
            ],
            tui,
            &[("PATH", DEFAULT_PATH)],
        ),
    ];
    for (name, image, host, interaction, extra) in rows {
        let image: Vec<(String, String)> = image
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();

        let env = guest_base(&image, &vars(host), Path::new("/h/bin"), interaction);

        let got: Vec<(String, String)> = env
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(got, expected(extra), "{name}");
    }
}

/// A row of `the_last_env_flag_of_a_name_decides`: its name, the flags, the host's variables, and
/// what is passed.
type FlagRow = (
    &'static str,
    &'static [&'static str],
    &'static [(&'static str, &'static str)],
    &'static [(&'static str, &'static str)],
);

/// The last flag of a name decides its value, a bare name taking the host's or, when the host
/// does not set it, passing nothing, also over an earlier value; each name is passed once, in the
/// order of its last flag.
#[test]
fn the_last_env_flag_of_a_name_decides() {
    let flag = |text: &str| {
        let (name, value) = match text.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (text, None),
        };
        crate::run::EnvFlag {
            name: name.parse().expect("a name"),
            value,
        }
    };
    let rows: [FlagRow; 4] = [
        ("a bare name unset on the host", &["T=first", "T"], &[], &[]),
        (
            "a bare name set on the host",
            &["T=first", "T"],
            &[("T", "host")],
            &[("T", "host")],
        ),
        (
            "a value after a bare name",
            &["T", "T=last"],
            &[("T", "host")],
            &[("T", "last")],
        ),
        (
            "each name once, in the order of its last flag",
            &["A=1", "B=2", "A=3"],
            &[],
            &[("B", "2"), ("A", "3")],
        ),
    ];
    for (row, flags, host, passed) in rows {
        let flags: Vec<crate::run::EnvFlag> = flags.iter().map(|text| flag(text)).collect();

        let got = super::flag_env(
            &flags,
            &vars(host),
            None,
            &mut crate::problems::Problems::default(),
        );

        let got: Vec<(&str, &str)> = got
            .0
            .iter()
            .map(|(name, value)| (name.as_str(), value.to_str().expect("UTF-8")))
            .collect();
        assert_eq!(got, passed, "{row}");
    }
}

/// A flag replaces a configured variable for the whole run, except one the host's side of the
/// network still reads, such as a proxy.
#[test]
fn a_flag_leaves_the_hosts_network_variables_configured() {
    let passed = super::FlagEnv(
        ["TOKEN", "HTTPS_PROXY", "NO_PROXY", "MODE"]
            .map(|name| (name.to_owned(), "x".into()))
            .to_vec(),
    );

    assert_eq!(passed.replaced(), ["TOKEN", "MODE"]);
}
