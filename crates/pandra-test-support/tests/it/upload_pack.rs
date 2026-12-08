//! The test servers speak smart HTTP over TLS well enough for the real `git` command.

use std::path::Path;
use std::process::Output;

use pandra_test_support::{GitFixture, TempDir, TlsServer, UploadPack, git_command};

/// Runs `git` with only the variables a fetch from the test server needs.
fn git(home: &Path, ca_file: &Path, args: &[&str]) -> Output {
    git_command()
        .args(args)
        .env("HOME", home)
        .env("GIT_SSL_CAINFO", ca_file)
        .output()
        .expect("run git")
}

fn ok(output: Output) -> String {
    assert!(
        output.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

#[test]
fn git_reads_a_fixture_through_the_test_server() {
    let root = TempDir::new();
    let fixture = GitFixture::init(&root.path().join("acme/agents"));
    fixture.write("skills/x/SKILL.md", b"---\nname: x\n---\n");
    let commit = fixture.commit_all("first");
    fixture.git(&["tag", "-a", "v1", "-m", "v1"]);
    let server = TlsServer::start(UploadPack::new(root.path()).smart_http());
    let url = server.url("/acme/agents");
    let home = TempDir::new();

    let refs = ok(git(home.path(), &server.ca_file(), &["ls-remote", &url]));
    assert!(
        refs.lines()
            .any(|line| line == format!("{commit}\trefs/heads/main")),
        "main is listed with the fixture's commit: {refs}"
    );

    let bare = home.path().join("bare.git");
    let bare = bare.to_str().expect("UTF-8 path");
    ok(git(
        home.path(),
        &server.ca_file(),
        &["init", "--bare", "--quiet", bare],
    ));
    ok(git(
        home.path(),
        &server.ca_file(),
        &[
            "--git-dir",
            bare,
            "fetch",
            "--quiet",
            "--depth=1",
            &url,
            &commit,
        ],
    ));
    ok(git(
        home.path(),
        &server.ca_file(),
        &[
            "--git-dir",
            bare,
            "cat-file",
            "-e",
            &format!("{commit}^{{commit}}"),
        ],
    ));

    let requests: Vec<(String, String)> = server
        .requests()
        .into_iter()
        .map(|request| {
            let path = request
                .path
                .split('?')
                .next()
                .unwrap_or_default()
                .to_owned();
            (request.method, path)
        })
        .collect();
    assert!(
        requests.contains(&("GET".to_owned(), "/acme/agents/info/refs".to_owned())),
        "{requests:?}"
    );
    assert!(
        requests.contains(&("POST".to_owned(), "/acme/agents/git-upload-pack".to_owned())),
        "{requests:?}"
    );
}
