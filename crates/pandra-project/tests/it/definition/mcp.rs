//! The `[mcp-servers.<name>]` tables: each form read, or refused with the problem located.

use std::collections::BTreeMap;

use pandra_mcp::{NativeForm, NativeInput, NativeServer, PackageKind};
use pandra_package::bundle::Runtime;
use pandra_project::{Definition, Location};
use pandra_protocol::{IssueCode, ReservedEnv};

use super::{at, problems};

#[test]
fn mcp_server_rows() {
    let digest = "a".repeat(64);
    let oci = Definition::parse(
        &format!("name = \"a\"\n[mcp-servers.notes]\npackage = \"oci\"\nname = \"ghcr.io/acme/notes\"\nversion = \"sha256:{digest}\"\nrequired = true\n"),
        &ReservedEnv::pandra(),
    )
    .expect("an image by digest");
    assert_eq!(
        oci.mcp_servers()[0].server,
        NativeServer {
            name: "notes".parse().expect("a server name"),
            required: true,
            form: NativeForm::Package {
                kind: PackageKind::Oci,
                name: "ghcr.io/acme/notes".to_owned(),
                version: format!("sha256:{digest}"),
                args: Vec::new(),
                env: Vec::new(),
                inputs: BTreeMap::new(),
            },
        }
    );
    let rows: [(&str, &str, IssueCode, Location, &str); 7] = [
        (
            "a version range",
            "[mcp-servers.github]\nregistry = \"io.github.github/github-mcp-server\"\nversion = \"^1\"",
            IssueCode::ValueInvalid,
            at(4, 11),
            "an exact version",
        ),
        (
            "a command",
            "[mcp-servers.x]\ncommand = \"/bin/x\"",
            IssueCode::KeyUnknown,
            at(3, 1),
            "command is allowed only in the user's configuration",
        ),
        (
            "two forms",
            "[mcp-servers.x]\npackage = \"npm\"\nname = \"a\"\nversion = \"1.0.0\"\nurl = \"https://x\"",
            IssueCode::ValueInvalid,
            at(2, 1),
            "exactly one of registry, package, url, or runtime",
        ),
        (
            "a server name",
            "[mcp-servers.Bad]\nurl = \"https://x\"",
            IssueCode::ValueInvalid,
            at(2, 14),
            "",
        ),
        (
            "an input name",
            "[mcp-servers.x]\nurl = \"https://x/{Token}\"\n[mcp-servers.x.inputs.Token]\n",
            IssueCode::ValueInvalid,
            at(4, 23),
            "[a-z][a-z0-9_]*",
        ),
        (
            "a registry input declared",
            "[mcp-servers.x]\nregistry = \"a/b\"\n[mcp-servers.x.inputs.X]\nsecret = true",
            IssueCode::KeyUnknown,
            at(5, 1),
            "new inputs cannot be added to a registry server",
        ),
        (
            "a package version that is not exact",
            "[mcp-servers.x]\npackage = \"npm\"\nname = \"a\"\nversion = \"latest\"",
            IssueCode::ValueInvalid,
            at(5, 11),
            "exact",
        ),
    ];
    for (label, table, code, location, text) in rows {
        let found = problems(&format!("name = \"a\"\n{table}\n"));
        let [problem] = found.as_slice() else {
            panic!("{label}: one problem: {found:?}");
        };
        assert_eq!(problem.kind.code(), code, "{label}: {problem}");
        assert_eq!(problem.location, location, "{label}: {problem}");
        assert!(problem.to_string().contains(text), "{label}: {problem}");
    }
}

/// The bundled server of the MCP specification's example.
const BUNDLED_EXAMPLE: &str = r#"name = "a"

[mcp-servers.notes]
runtime = "node"
path = "servers/notes"
entry = "dist/index.js"
args = ["--root", "${WORKSPACE}"]
env.NOTES_TOKEN = "{token}"

[mcp-servers.notes.inputs.token]
description = "Notes API token"
secret = true
required = true
"#;

#[test]
fn reads_a_bundled_server() {
    let definition =
        Definition::parse(BUNDLED_EXAMPLE, &ReservedEnv::pandra()).expect("the example is valid");
    let token = NativeInput {
        description: Some("Notes API token".to_owned()),
        required: true,
        secret: true,
        ..NativeInput::default()
    };
    assert_eq!(
        definition.mcp_servers()[0].server,
        NativeServer {
            name: "notes".parse().expect("a server name"),
            required: false,
            form: NativeForm::Bundled {
                runtime: Runtime::Node,
                path: "servers/notes".to_owned(),
                entry: "dist/index.js".to_owned(),
                args: vec!["--root".to_owned(), "${WORKSPACE}".to_owned()],
                env: vec![(
                    "NOTES_TOKEN".parse().expect("a variable name"),
                    "{token}".to_owned()
                )],
                inputs: BTreeMap::from([("token".to_owned(), token)]),
            },
        }
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn refuses_a_broken_bundled_table() {
    let table = |keys: &str| {
        format!("name = \"a\"\n[mcp-servers.x]\nruntime = \"node\"\npath = \"tools\"\n{keys}\n")
    };
    let rows: [(&str, String, &str, &str); 17] = [
        (
            "runtime with package",
            table("entry = \"a.js\"\npackage = \"npm\"\nname = \"a\"\nversion = \"1.0.0\""),
            "mcp-servers.x",
            "exactly one of registry, package, url, or runtime",
        ),
        (
            "a runtime no form has",
            "name = \"a\"\n[mcp-servers.x]\nruntime = \"python\"\npath = \"tools\"\nentry = \"a.py\"\n"
                .to_owned(),
            "mcp-servers.x.runtime",
            "must be `node`, `uv`, or `binary`",
        ),
        (
            "no path",
            "name = \"a\"\n[mcp-servers.x]\nruntime = \"node\"\nentry = \"a.js\"\n".to_owned(),
            "mcp-servers.x.path",
            "missing",
        ),
        (
            "no entry",
            table(""),
            "mcp-servers.x.entry",
            "missing",
        ),
        (
            "an entry outside the server's directory",
            table("entry = \"../index.js\""),
            "mcp-servers.x.entry",
            "must be a package path",
        ),
        (
            "the project directory",
            table("entry = \"a.js\"").replace("\"tools\"", "\".\""),
            "mcp-servers.x.path",
            "a directory inside the project directory",
        ),
        (
            "the project directory through ..",
            table("entry = \"a.js\"").replace("\"tools\"", "\"tools/..\""),
            "mcp-servers.x.path",
            "a directory inside the project directory",
        ),
        (
            "outside the project directory",
            table("entry = \"a.js\"").replace("\"tools\"", "\"../x\""),
            "mcp-servers.x.path",
            "a directory inside the project directory",
        ),
        (
            "the project's Git directory",
            table("entry = \"a.js\"").replace("\"tools\"", "\".git\""),
            "mcp-servers.x.path",
            "a directory named `.git`",
        ),
        (
            "the Git directory through ..",
            table("entry = \"a.js\"").replace("\"tools\"", "\"x/../.git\""),
            "mcp-servers.x.path",
            "a directory named `.git`",
        ),
        (
            "the Git directory in capitals",
            table("entry = \"a.js\"").replace("\"tools\"", "\".GIT\""),
            "mcp-servers.x.path",
            "a directory named `.git`",
        ),
        (
            "the Git directory with a code point HFS+ ignores",
            table("entry = \"a.js\"").replace("\"tools\"", "\".g\u{200C}it\""),
            "mcp-servers.x.path",
            "a directory named `.git`",
        ),
        (
            "a directory inside a Git directory",
            table("entry = \"a.js\"").replace("\"tools\"", "\"sub/.git/hooks\""),
            "mcp-servers.x.path",
            "a directory named `.git`",
        ),
        (
            "an absolute path",
            table("entry = \"a.js\"").replace("\"tools\"", "\"/srv/x\""),
            "mcp-servers.x.path",
            "relative path",
        ),
        (
            "choices on an input",
            table("entry = \"a.js\"\nargs = [\"{zone}\"]\n[mcp-servers.x.inputs.zone]\nchoices = [\"UTC\"]"),
            "mcp-servers.x.inputs.zone.choices",
            "no choices",
        ),
        (
            "a variable of the home directory in args",
            table("entry = \"a.js\"\nargs = [\"--home\", \"${HOME}\"]"),
            "mcp-servers.x.args[1]",
            "${WORKSPACE} and ${SERVER_ROOT}",
        ),
        (
            "an MCPB variable in env",
            table("entry = \"a.js\"\nenv.TOKEN = \"${user_config.token}\""),
            "mcp-servers.x.env.TOKEN",
            "${WORKSPACE} and ${SERVER_ROOT}",
        ),
    ];
    for (label, text, key, message) in rows {
        let found = problems(&text);
        let [problem] = found.as_slice() else {
            panic!("{label}: one problem: {found:?}");
        };
        assert_eq!(problem.key, key, "{label}: {problem}");
        assert!(problem.to_string().contains(message), "{label}: {problem}");
    }
}
