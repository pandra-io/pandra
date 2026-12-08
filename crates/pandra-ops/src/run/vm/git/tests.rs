use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use pandra_proxy::{Binding, Origin, ProxyPlan};
use pandra_secrets::SecretValue;
use pandra_test_support::TempDir;

use super::*;

/// A token over `hosts` whose placeholder a plan drew.
fn token(name: &str, hosts: &[&str]) -> GuestToken {
    let mut plan = ProxyPlan::new();
    let placeholder = plan
        .add(Binding {
            origin: Origin::from_url(&format!("https://{}", hosts[0])).expect("an origin"),
            header: "authorization".to_owned(),
            form: pandra_protocol::HeaderForm::Authorization,
            value: SecretValue::new("tok".to_owned()),
        })
        .expect("a binding");
    GuestToken {
        name: name.to_owned(),
        hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
        env: None,
        placeholder,
    }
}

fn identity(name: Option<&str>, email: Option<&str>) -> GitIdentity {
    GitIdentity {
        name: name.map(str::to_owned),
        email: email.map(str::to_owned),
    }
}

#[test]
fn the_file_holds_the_identity_and_each_hosts_helper() {
    let github = token("github", &["github.com", "api.github.com"]);
    let p = github.placeholder.as_str().to_owned();

    let file = guest_gitconfig(
        &identity(Some("A \"B\" C\\"), Some("a@example.test")),
        &[github],
        &[],
    );

    assert_eq!(
        (file.path.as_path(), file.mode),
        (std::path::Path::new("/etc/gitconfig"), 0o644)
    );
    assert_eq!(
        file.contents.replace(&p, "PH"),
        r#"[user]
	name = "A \"B\" C\\"
	email = "a@example.test"
[credential "https://github.com"]
	helper = "!f() { test \"$1\" = get && printf 'username=x-access-token\\npassword=%s\\n' 'PH'; }; f"
[url "https://github.com/"]
	insteadOf = "git@github.com:"
	insteadOf = "ssh://git@github.com/"
[credential "https://api.github.com"]
	helper = "!f() { test \"$1\" = get && printf 'username=x-access-token\\npassword=%s\\n' 'PH'; }; f"
[url "https://api.github.com/"]
	insteadOf = "git@api.github.com:"
	insteadOf = "ssh://git@api.github.com/"
"#
    );
}

#[test]
fn what_is_written_without_tokens() {
    for (row, identity, expected) in [
        ("nothing", identity(None, None), ""),
        (
            "an identity alone",
            identity(Some("Ann"), None),
            "[user]\n\tname = \"Ann\"\n",
        ),
        (
            "a name with a line end",
            identity(Some("Ann\n[core]"), Some("a@example.test")),
            "[user]\n\temail = \"a@example.test\"\n",
        ),
    ] {
        assert_eq!(
            guest_gitconfig(&identity, &[], &[]).contents,
            expected,
            "{row}"
        );
    }
}

/// The shared directories Git checks the owner of are safe directories, after the identity,
/// since the guest sees the root of a share as root's.
#[test]
fn the_shared_repositories_are_safe_directories() {
    let file = guest_gitconfig(
        &identity(Some("Ann"), None),
        &[],
        &[Path::new("/w/app"), Path::new("/w/main/.git")],
    );

    assert_eq!(
        file.contents,
        "[user]\n\tname = \"Ann\"\n[safe]\n\tdirectory = \"/w/app\"\n\tdirectory = \"/w/main/.git\"\n"
    );
}

/// `git` reads each safe directory as the path it is, whatever characters the path holds.
#[test]
fn git_reads_each_safe_directory_whole() {
    let paths = [
        "/w/a \"b\" \\c",
        "/w/line\nfeed",
        "/w/carriage\rreturn",
        "/w/tab\there",
    ];
    let dir = TempDir::new();
    let config = dir.path().join("gitconfig");
    let repositories: Vec<&Path> = paths.iter().map(Path::new).collect();
    std::fs::write(
        &config,
        guest_gitconfig(&identity(None, None), &[], &repositories).contents,
    )
    .expect("write the file");

    let out = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("config")
        .arg("--file")
        .arg(&config)
        .args(["-z", "--get-all", "safe.directory"])
        .output()
        .expect("git runs");

    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let read: Vec<&str> = std::str::from_utf8(&out.stdout)
        .expect("UTF-8")
        .split_terminator('\0')
        .collect();
    assert_eq!(read, paths);
}

/// Tokens in name order, whatever order they come in.
#[test]
fn tokens_are_in_name_order() {
    let file = guest_gitconfig(
        &identity(None, None),
        &[token("zeta", &["z.test"]), token("alpha", &["a.test"])],
        &[],
    );

    let sections: Vec<&str> = file
        .contents
        .lines()
        .filter(|line| line.starts_with("[credential"))
        .collect();
    assert_eq!(
        sections,
        [
            "[credential \"https://a.test\"]",
            "[credential \"https://z.test\"]"
        ]
    );
}

/// `git` reads the file as written: the helper gives the placeholder for its host, and an SSH
/// URL of the host becomes HTTPS.
#[test]
fn git_reads_the_helper_and_the_rewrite() {
    let github = token("github", &["github.com"]);
    let p = github.placeholder.as_str().to_owned();
    let dir = TempDir::new();
    let config = dir.path().join("gitconfig");
    std::fs::write(
        &config,
        guest_gitconfig(&identity(None, None), &[github], &[]).contents,
    )
    .expect("write the file");
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(dir.path())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        command
    };

    let mut fill = git(&["credential", "fill"]).spawn().expect("git runs");
    fill.stdin
        .take()
        .expect("its input")
        .write_all(b"protocol=https\nhost=github.com\n\n")
        .expect("written");
    let filled = fill.wait_with_output().expect("git ends");
    let url = git(&["ls-remote", "--get-url", "git@github.com:o/r.git"])
        .output()
        .expect("git runs");

    assert_eq!(
        String::from_utf8_lossy(&filled.stdout),
        format!("protocol=https\nhost=github.com\nusername=x-access-token\npassword={p}\n")
    );
    assert_eq!(
        String::from_utf8_lossy(&url.stdout),
        "https://github.com/o/r.git\n"
    );
}
