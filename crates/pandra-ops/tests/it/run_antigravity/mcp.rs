//! A server counts as connected once `agy` writes its folder: each launch first moves the folder
//! an earlier launch left aside, then waits for the folders of the declared servers.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_protocol::{ErrorCode, IssueCode, Outcome};
use pandra_test_support::{Scenario, Step};

use super::{ANSWER, fixture, prompted, request, resume, when_ready};

/// The wait of a row whose server may never connect.
const SHORT: Duration = Duration::from_millis(300);

/// Two remote servers, `a` with the `required` line `a_required` and `b`, for the project's
/// `pandra.toml`.
fn servers(a_required: &str) -> String {
    format!(
        "\n[mcp-servers.a]\nurl = \"https://a.example/mcp\"\nrequired = {a_required}\n\n[mcp-servers.b]\nurl = \"https://b.example/mcp\"\n"
    )
}

/// The step that writes the folder of `server` as `agy` does for a server with a tool.
fn listed(server: &str) -> Step {
    Step::WriteFile {
        path: format!("${{arg:--gemini_dir}}/antigravity-cli/mcp/{server}/tool.json"),
        contents: "{}".to_owned(),
    }
}

/// The session's home, from the `--gemini_dir` the fake was started with.
fn home(f: &crate::common::runs::RunFixture) -> PathBuf {
    let start = f.conversations().pop().expect("a conversation");
    let dir = (start.argv.iter())
        .find_map(|arg| arg.strip_prefix("--gemini_dir="))
        .expect("the --gemini_dir argument");
    Path::new(dir).parent().expect("the home").to_owned()
}

/// What each folder of the home's `pandra-stale` holds, by the name of each entry, sorted.
fn stale(home: &Path) -> Vec<Vec<String>> {
    let mut folders: Vec<Vec<String>> = fs::read_dir(home.join("pandra-stale"))
        .expect("read pandra-stale")
        .map(|entry| {
            let entry = entry.expect("an entry");
            let name = entry.file_name().into_string().expect("a UTF-8 name");
            assert!(
                name.strip_prefix("mcp-").is_some_and(
                    |hex| hex.len() == 16 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                ),
                "{name}"
            );
            let mut held: Vec<String> = fs::read_dir(entry.path())
                .expect("read the folder")
                .map(|held| {
                    held.expect("an entry")
                        .file_name()
                        .into_string()
                        .expect("UTF-8")
                })
                .collect();
            held.sort();
            held
        })
        .collect();
    folders.sort();
    folders
}

#[tokio::test]
async fn a_required_server_whose_folder_does_not_appear_fails_before_the_prompt() {
    let scenario = when_ready(Scenario::agy_answer(ANSWER), [listed("b")]);
    let f = fixture(&scenario, SHORT).await;
    f.define(&servers("true"));

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1, "the run failed");
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::McpServerFailed, "{error:?}");
    assert!(
        error.message.starts_with("required MCP server \"a\" of "),
        "{}",
        error.message
    );
    assert!(f.warnings().is_empty(), "b connected: {:?}", f.warnings());
    let [start] = f.conversations().try_into().expect("one conversation");
    assert!(!prompted(&start), "no prompt was handed over");
}

#[tokio::test]
async fn an_optional_server_whose_folder_does_not_appear_warns() {
    let scenario = when_ready(Scenario::agy_answer(ANSWER), [listed("b")]);
    let f = fixture(&scenario, SHORT).await;
    f.define(&servers("false"));

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let warnings: Vec<String> = f
        .warnings()
        .into_iter()
        .map(|issue| issue.message)
        .collect();
    let [warning] = warnings.try_into().expect("one warning");
    assert!(
        warning.starts_with("MCP server \"a\" of ")
            && warning.contains("(Antigravity CLI reported: its tools were not listed)"),
        "{warning}"
    );
}

/// A home with no `mcp` folder launches; a folder an earlier launch left is moved aside and does
/// not count; and each launch moves what it finds beside what earlier launches moved.
#[tokio::test]
async fn each_launch_sets_the_folders_of_the_last_aside() {
    let f = fixture(
        &when_ready(Scenario::agy_answer(ANSWER), [listed("a")]),
        SHORT,
    )
    .await;
    f.define("\n[mcp-servers.a]\nurl = \"https://a.example/mcp\"\nrequired = true\n");
    let created = f.run(request()).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let home = home(&f);
    assert!(!home.join("pandra-stale").exists(), "nothing was moved");

    // The fake writes only a folder of a server the run did not declare.
    f.play(&when_ready(Scenario::agy_resumed(ANSWER), [listed("x")]));
    let left = resume(&f, &created).await;
    assert_eq!(left.exit_code(), 1, "the left folder did not count");
    assert_eq!(f.last_error().code, ErrorCode::McpServerFailed);
    assert_eq!(stale(&home), [["a"]]);
    let mcp = home.join(".gemini/antigravity-cli/mcp");
    assert!(!mcp.join("a").exists(), "a's folder was moved");

    f.play(&when_ready(Scenario::agy_resumed(ANSWER), [listed("a")]));
    let again = resume(&f, &created).await;
    assert_eq!(again.result.outcome, Outcome::Completed, "{:?}", f.errors());
    assert_eq!(stale(&home), [["a"], ["x"]]);
}

/// The folder appears after a first look found none, so only a look that comes again finds it.
#[tokio::test]
async fn a_folder_that_appears_later_is_found() {
    let scenario = when_ready(
        Scenario::agy_answer(ANSWER),
        [Step::Pause { millis: 200 }, listed("b")],
    );
    let f = fixture(&scenario, Duration::from_secs(10)).await;
    f.define("\n[mcp-servers.b]\nurl = \"https://b.example/mcp\"\n");

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert!(f.warnings().is_empty(), "{:?}", f.warnings());
}

#[tokio::test]
async fn an_empty_folder_of_a_server_with_no_tools_counts_as_connected() {
    let scenario = when_ready(
        Scenario::agy_answer(ANSWER),
        [Step::CreateDir(
            "${arg:--gemini_dir}/antigravity-cli/mcp/b".to_owned(),
        )],
    );
    let f = fixture(&scenario, SHORT).await;
    f.define("\n[mcp-servers.b]\nurl = \"https://b.example/mcp\"\nrequired = true\n");

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
}

/// With the secret proxy off, a secret header would sit in `session/new`'s request, which `agy`
/// keeps with its conversation, so the run is refused before `agy` starts and the secret reaches
/// nothing Pandra writes.
#[tokio::test]
async fn a_secret_header_with_the_proxy_off_is_refused() {
    let f = crate::common::runs::RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .config_file("")
        .vars(&[("SEARCH_TOKEN", "hdr-7f3a9c")])
        .build()
        .await;
    f.define(
        "\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\nheaders.Authorization = \"Bearer {token}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\n",
    );
    let id = f.identity();
    f.configure(&format!(
        "[harnesses.antigravity]\nsecret-proxy = false\n\n[agents.\"{id}\".mcp]\nsearch = \"search-work\"\n\n[secrets.s]\nenv = \"SEARCH_TOKEN\"\n\n[mcp.search-work]\ninputs.token = {{ secret = \"s\" }}\n\n[allowed-servers.\"{id}\".search]\ninputs = {{ token = {{ secret = \"s\" }} }}\nurl = \"https://search.example.com/mcp\"\n"
    ));

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    let issues: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(
        (error.code, issues),
        (
            ErrorCode::PreflightFailed,
            vec![IssueCode::McpValueUndeliverable]
        ),
        "{error:?}"
    );
    assert!(f.conversations().is_empty(), "agy never started");
    // A refused run writes nothing, so the secret is nowhere in the data directory either.
    assert!(!f.data_dir().exists(), "the run wrote its data directory");
}
