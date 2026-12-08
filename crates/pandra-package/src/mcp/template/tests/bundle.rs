//! Expanding a bundled server (section 4.5).

use std::collections::{BTreeMap, BTreeSet};

use super::{strings, text_values};
use crate::mcp::bundle::{self, BundleExecution, BundleSpec, Runtime};
use crate::mcp::input::InputDecl;
use crate::mcp::template::expand::{
    bundle_command_line, bundle_fixed_arguments, check_bundle_fixed_arguments, expand_bundle,
};
use crate::mcp::template::{ExpandError, MAX_EXPANDED_BYTES, Template, TemplateError};
use crate::{Digest, PackagePath, ServerName};

/// The bundled server `notes` of `runtime`, whose entry point is `dist/index.js`, with
/// `arguments`, and with `NOTES_TOKEN` set from the secret input `token`.
fn notes_bundle(runtime: Runtime, arguments: &[&str]) -> BundleExecution {
    notes_at(runtime, "dist/index.js", arguments)
}

/// [`notes_bundle`] whose entry point is `entry`.
fn notes_at(runtime: Runtime, entry: &str, arguments: &[&str]) -> BundleExecution {
    let name: ServerName = "notes".parse().unwrap();
    let entry = PackagePath::try_new(entry).unwrap();
    let token = InputDecl {
        description: Some("Notes API token".to_owned()),
        is_required: true,
        is_secret: true,
        ..InputDecl::default()
    };
    let manifest = bundle::write(&BundleSpec {
        name: &name,
        runtime,
        entry: &entry,
        arguments: &strings(arguments),
        env: &[("NOTES_TOKEN".to_owned(), "{token}".to_owned())],
        inputs: &BTreeMap::from([("token".to_owned(), token)]),
    })
    .unwrap();
    BundleExecution::new(bundle::parse(&manifest).unwrap(), Digest::sha256(b"notes"))
}

#[test]
fn server_root_is_a_variable_only_in_a_bundle() {
    // A package's template holds it as literal text, whose braces a record doubles.
    let written = |template: Result<Template, TemplateError>| template.map(|t| t.written());
    assert_eq!(
        written(Template::parse("${SERVER_ROOT}/data")),
        Ok("${{SERVER_ROOT}}/data".to_owned())
    );
    assert_eq!(
        written(Template::parse_bundled("${SERVER_ROOT}/data")),
        Ok("${SERVER_ROOT}/data".to_owned())
    );
    let bundle = notes_bundle(Runtime::Node, &["${SERVER_ROOT}/data"]);
    let token = text_values(&[("token", "abc")]);
    let expanded = expand_bundle(&bundle, &token, "/w", "/g/mcp/notes").unwrap();
    assert_eq!(expanded.args[1..], strings(&["/g/mcp/notes/data"]));
    assert_eq!(
        Template::parse_bundled("${HOME}/x"),
        Err(TemplateError::Variable { offset: 0 })
    );
}

#[test]
fn expands_the_command_line_of_each_runtime() {
    let entry = "/g/mcp/notes/dist/index.js";
    for (runtime, program, args) in [
        (Runtime::Node, "node", strings(&[entry, "--root", "/w"])),
        (
            Runtime::Uv,
            "uv",
            strings(&[
                "run",
                "--project",
                "/g/mcp/notes",
                "--locked",
                entry,
                "--root",
                "/w",
            ]),
        ),
        (Runtime::Binary, entry, strings(&["--root", "/w"])),
    ] {
        let bundle = notes_bundle(runtime, &["--root", "${WORKSPACE}"]);
        let token = text_values(&[("token", "abc")]);
        let expanded = expand_bundle(&bundle, &token, "/w", "/g/mcp/notes").unwrap();
        let env: Vec<(String, Option<String>)> = expanded
            .env_vars
            .iter()
            .map(|(name, value)| (name.clone(), value.to_text()))
            .collect();
        assert_eq!(
            (expanded.program.as_str(), expanded.args, env),
            (
                program,
                args,
                vec![("NOTES_TOKEN".to_owned(), Some("abc".to_owned()))]
            ),
            "{runtime}"
        );
    }
}

#[test]
fn the_shown_command_line_keeps_the_server_root() {
    let entry = "${SERVER_ROOT}/dist/index.js";
    let author = ["--root", "${SERVER_ROOT}", "--ws", "${WORKSPACE}"];
    for (runtime, before) in [
        (Runtime::Node, vec!["node", entry]),
        (
            Runtime::Uv,
            vec![
                "uv",
                "run",
                "--project",
                "${SERVER_ROOT}",
                "--locked",
                entry,
            ],
        ),
        (Runtime::Binary, vec![entry]),
    ] {
        let bundle = notes_bundle(runtime, &author);
        let want: Vec<&str> = before.into_iter().chain(author).collect();
        assert_eq!(
            bundle_command_line(&bundle, &BTreeMap::new()),
            Ok(strings(&want)),
            "{runtime}"
        );
    }
    // A brace in the entry point is literal text, shown as the runtime receives it.
    for (runtime, want) in [
        (Runtime::Binary, vec!["${SERVER_ROOT}/bin/notes{prod}"]),
        (
            Runtime::Node,
            vec!["node", "${SERVER_ROOT}/bin/notes{prod}"],
        ),
    ] {
        let bundle = notes_at(runtime, "bin/notes{prod}", &[]);
        assert_eq!(
            bundle_command_line(&bundle, &BTreeMap::new()),
            Ok(strings(&want)),
            "{runtime}"
        );
    }
}

#[test]
fn the_shown_command_line_fills_the_values_it_has() {
    let name: ServerName = "notes".parse().unwrap();
    let entry = PackagePath::try_new("bin/notes").unwrap();
    let manifest = bundle::write(&BundleSpec {
        name: &name,
        runtime: Runtime::Binary,
        entry: &entry,
        arguments: &strings(&["--team={team}"]),
        env: &[],
        inputs: &BTreeMap::from([("team".to_owned(), InputDecl::default())]),
    })
    .unwrap();
    let bundle = BundleExecution::new(bundle::parse(&manifest).unwrap(), Digest::sha256(b"notes"));
    for (case, values, want) in [
        (
            "a value given",
            text_values(&[("team", "beta")]),
            vec!["${SERVER_ROOT}/bin/notes", "--team=beta"],
        ),
        (
            "no value",
            BTreeMap::new(),
            vec!["${SERVER_ROOT}/bin/notes"],
        ),
    ] {
        assert_eq!(
            bundle_command_line(&bundle, &values),
            Ok(strings(&want)),
            "{case}"
        );
    }
}

#[test]
fn the_shown_command_line_is_bounded_as_its_expansion_is() {
    // The runtime's `${SERVER_ROOT}/dist/index.js` does not count, as in expansion, so values
    // that fit the run's bound show.
    let name: ServerName = "notes".parse().unwrap();
    let entry = PackagePath::try_new("dist/index.js").unwrap();
    let manifest = bundle::write(&BundleSpec {
        name: &name,
        runtime: Runtime::Node,
        entry: &entry,
        arguments: &strings(&["{team}"]),
        env: &[],
        inputs: &BTreeMap::from([("team".to_owned(), InputDecl::default())]),
    })
    .unwrap();
    let bundle = BundleExecution::new(bundle::parse(&manifest).unwrap(), Digest::sha256(b"notes"));
    let shown = |len: usize| {
        let team = "t".repeat(len);
        bundle_command_line(&bundle, &text_values(&[("team", &team)])).map(|line| line.len())
    };
    assert_eq!(shown(1024 * 1024), Ok(3));
    assert_eq!(
        shown(1024 * 1024 + 1),
        Err(ExpandError::TooLarge {
            len: 1024 * 1024 + 1,
            max: 1024 * 1024
        })
    );
}

#[test]
fn a_bundle_expansion_is_bounded() {
    let bundle = notes_bundle(Runtime::Node, &["${WORKSPACE}"]);
    let token = text_values(&[("token", "abc")]);
    // The workspace in the argument, and the three bytes of the token in `NOTES_TOKEN`.
    let expand = |workspace_len: usize| {
        let workspace = "w".repeat(workspace_len);
        expand_bundle(&bundle, &token, &workspace, "/g").map(|_| ())
    };
    assert_eq!(expand(1024 * 1024 - 3), Ok(()));
    assert_eq!(
        expand(1024 * 1024 - 2),
        Err(ExpandError::TooLarge {
            len: 1024 * 1024 + 1,
            max: 1024 * 1024
        })
    );
}

#[test]
fn the_bundle_arguments_check_takes_each_input_at_its_longest() {
    // `{<64 a>}` repeated past 1 MiB with an empty default: within the bound filled with the
    // default, past it kept as the placeholder a user's value would leave.
    let name: ServerName = "notes".parse().unwrap();
    let entry = PackagePath::try_new("index.js").unwrap();
    let input = format!("b{}", "a".repeat(63));
    let count = MAX_EXPANDED_BYTES / (input.len() + 2) + 1;
    let decl = InputDecl {
        default: Some(String::new()),
        ..InputDecl::default()
    };
    let manifest = bundle::write(&BundleSpec {
        name: &name,
        runtime: Runtime::Binary,
        entry: &entry,
        arguments: &[format!("{{{input}}}").repeat(count)],
        env: &[],
        inputs: &BTreeMap::from([(input, decl)]),
    })
    .unwrap();
    let bundle = BundleExecution::new(bundle::parse(&manifest).unwrap(), Digest::sha256(b"notes"));
    assert_eq!(
        bundle_fixed_arguments(&bundle, &BTreeSet::new()),
        Ok(strings(&[""]))
    );
    assert!(matches!(
        check_bundle_fixed_arguments(&bundle),
        Err(ExpandError::TooLarge {
            max: MAX_EXPANDED_BYTES,
            ..
        })
    ));
}

#[test]
fn the_bundle_arguments_bound_counts_the_runtimes_arguments() {
    // A node server's record starts with `${SERVER_ROOT}/dist/index.js`, 28 bytes, which the
    // record's reader counts toward its 1 MiB as well.
    let at = |len: usize| notes_bundle(Runtime::Node, &[&"a".repeat(len)]);
    let fits = at((1 << 20) - 28);
    let over = at((1 << 20) - 27);
    assert_eq!(check_bundle_fixed_arguments(&fits), Ok(()));
    assert_eq!(
        bundle_fixed_arguments(&fits, &BTreeSet::new()).map(|args| args.concat().len()),
        Ok(1 << 20)
    );
    assert!(matches!(
        check_bundle_fixed_arguments(&over),
        Err(ExpandError::TooLarge { .. })
    ));
}
