//! Hooks in the manifest and the digests of their directories (specification section 3.2).

use pandra_package::{
    FileMode, Hook, HookEvent, HookRun, MAX_TIMEOUT_SECONDS, Manifest, Matcher, Namespace,
    PackagePath, Tree, hook_dir_digests,
};
use proptest::prelude::*;

/// The canonical bytes of the minimal manifest.
const MINIMAL: &[u8] =
    br#"{"$schema":"https://pandra.io/schemas/agent-package/0.1.0.schema.json","name":"minimal"}"#;

/// A matcher: a list of names, or a regular expression the parser accepts, including ones
/// JavaScript reads differently.
fn matcher() -> impl Strategy<Value = Matcher> {
    let names = prop::collection::vec("[A-Za-z0-9_]{1,6}", 1..4).prop_map(|names| names.join("|"));
    let regex = prop::sample::select(vec![
        "mcp__github__.*",
        "mcp__my-server__x",
        "Edit, Write",
        "^(Edit|Write)$",
        "(?i)bash",
        r"x\z",
        r"[\p{L}_]+",
        "Bash( .*)?",
    ])
    .prop_map(str::to_owned);
    prop_oneof![names, regex].prop_map(|text| {
        Matcher::parse(&text)
            .expect("the generator gives accepted matchers")
            .expect("the generator gives no matcher of every value")
    })
}

/// What a hook runs: a file below an agent's directory, or a plugin's command of any characters
/// but NUL.
fn run() -> impl Strategy<Value = HookRun> {
    let file = ("[a-z0-9]{1,6}", "[a-z]{1,6}(/[a-z]{1,6}[.]sh)?").prop_map(|(agent, file)| {
        HookRun::File(PackagePath::try_new(&format!("hooks/agents/{agent}/{file}")).expect("path"))
    });
    let command = prop::collection::vec(any::<char>().prop_filter("no NUL", |c| *c != '\0'), 1..12)
        .prop_map(String::from_iter);
    let plugin = ("[A-Za-z0-9]{1,4}", "([._-][A-Za-z0-9]{1,4})?")
        .prop_map(|(a, b)| Namespace::try_from(format!("{a}{b}")).expect("a namespace"));
    prop_oneof![
        file,
        (plugin, command).prop_map(|(plugin, command)| HookRun::Plugin { plugin, command }),
    ]
}

fn hook() -> impl Strategy<Value = Hook> {
    let event = prop::sample::select(HookEvent::ALL.to_vec());
    let timeout = prop::option::of(1..=MAX_TIMEOUT_SECONDS);
    (event, prop::option::of(matcher()), run(), timeout).prop_map(
        |(event, matcher, run, timeout)| Hook {
            event,
            matcher: matcher.filter(|_| event.takes_matcher()),
            run,
            timeout,
        },
    )
}

/// A list of hooks, sometimes with its first hook repeated at the end.
fn hooks() -> impl Strategy<Value = Vec<Hook>> {
    (prop::collection::vec(hook(), 0..8), any::<bool>()).prop_map(|(mut hooks, repeat)| {
        if repeat && let Some(first) = hooks.first().cloned() {
            hooks.push(first);
        }
        hooks
    })
}

proptest! {
    #[test]
    fn a_manifest_hook_reads_and_writes_back(hooks in hooks()) {
        let mut manifest = Manifest::from_bytes(MINIMAL).expect("the minimal manifest");
        manifest.hooks = hooks;
        let read = Manifest::from_bytes(&manifest.to_bytes());
        prop_assert_eq!(read.ok(), Some(manifest));
    }
}

/// A tree with `files`, each a path, its contents, and whether it is executable.
fn tree(files: &[(&str, &[u8], bool)]) -> Tree {
    let mut tree = Tree::new();
    for (path, contents, executable) in files {
        let mode = if *executable {
            FileMode::Executable
        } else {
            FileMode::Regular
        };
        let path = PackagePath::try_new(path).expect("a package path");
        tree.insert_file(path, contents.to_vec(), mode)
            .expect("the files do not collide");
    }
    tree
}

#[test]
fn a_directory_digest_follows_its_files() {
    let files = |helper: &'static [u8]| {
        tree(&[
            ("agent.json", b"{}", false),
            (
                "hooks/agents/reviewer/deny.sh",
                b"#!/bin/sh\nexit 0\n",
                true,
            ),
            ("hooks/agents/reviewer/lib/common.sh", helper, false),
            ("hooks/plugins/ponytail/x.js", b"console.log(1)\n", false),
        ])
    };
    let before = hook_dir_digests(&files(b"A=1\n"));
    let after = hook_dir_digests(&files(b"A=2\n"));

    let keys: Vec<&str> = before.keys().map(String::as_str).collect();
    assert_eq!(keys, ["hooks/agents/reviewer", "hooks/plugins/ponytail"]);
    assert_ne!(
        before["hooks/agents/reviewer"],
        after["hooks/agents/reviewer"]
    );
    assert_eq!(
        before["hooks/plugins/ponytail"],
        after["hooks/plugins/ponytail"]
    );
    // The directory is the root of the tree it is digested as, as a plugin's own tree is.
    let plugin = tree(&[("x.js", b"console.log(1)\n", false)]);
    assert_eq!(before["hooks/plugins/ponytail"], plugin.digest());
}
