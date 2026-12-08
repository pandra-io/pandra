use std::path::PathBuf;

use pandra_config::{Location, Resolved, SetBy, VmSettings};
use pandra_protocol::MemorySize;
use pandra_vm::HostLimits;

use pandra_protocol::IssueCode;

use super::{ResourceOutOfRange, Resources, resources};
use crate::run::VmOptions;

const GIB: u64 = 1 << 30;

fn size(text: &str) -> MemorySize {
    text.parse().expect("a size")
}

fn host(cpus: u32, memory: u64) -> HostLimits {
    HostLimits {
        cpus: 1..=cpus,
        memory_bytes: (128 << 20)..=memory,
        host_cpus: cpus,
        host_memory_bytes: memory,
    }
}

fn at(line: u32) -> Location {
    Location {
        file: PathBuf::from("/c/config.toml").into(),
        line,
    }
}

#[test]
fn resources_by_default() {
    let rows = [
        ("a 10-core 32 GiB host", host(10, 32 * GIB), (4, "4GiB")),
        ("a 2-core 4 GiB host", host(2, 4 * GIB), (2, "2GiB")),
    ];
    for (name, limits, (cpus, memory)) in rows {
        let got = resources(&VmOptions::default(), &VmSettings::default(), &limits);
        assert_eq!(
            got,
            Ok(Resources {
                cpus,
                memory: size(memory),
                cpus_origin: SetBy::Default,
                memory_origin: SetBy::Default,
            }),
            "{name}"
        );
    }
}

#[test]
fn the_flag_wins_over_the_configuration() {
    let options = VmOptions {
        cpus: Some(2),
        memory: Some(size("2GiB")),
        ..VmOptions::default()
    };
    let settings = VmSettings {
        cpus: Some(Resolved {
            value: 6,
            origin: SetBy::File(at(3)),
        }),
        memory: Some(Resolved {
            value: size("8GiB"),
            origin: SetBy::File(at(4)),
        }),
        ..VmSettings::default()
    };
    assert_eq!(
        resources(&options, &settings, &host(10, 32 * GIB)),
        Ok(Resources {
            cpus: 2,
            memory: size("2GiB"),
            cpus_origin: SetBy::Flag("--cpus"),
            memory_origin: SetBy::Flag("--memory"),
        })
    );
    assert_eq!(
        resources(&VmOptions::default(), &settings, &host(10, 32 * GIB)),
        Ok(Resources {
            cpus: 6,
            memory: size("8GiB"),
            cpus_origin: SetBy::File(at(3)),
            memory_origin: SetBy::File(at(4)),
        })
    );
}

#[test]
fn a_value_past_the_range_names_where_it_was_set() {
    let limits = host(8, 16 * GIB);
    let configured = VmSettings {
        cpus: Some(Resolved {
            value: 64,
            origin: SetBy::File(at(3)),
        }),
        memory: Some(Resolved {
            value: size("64GiB"),
            origin: SetBy::File(at(4)),
        }),
        ..VmSettings::default()
    };
    let rows = [
        (
            "--cpus",
            VmOptions {
                cpus: Some(64),
                memory: None,
                ..VmOptions::default()
            },
            VmSettings::default(),
            "--cpus 64 is outside what this host allows (1 to 8 CPUs)",
        ),
        (
            "--memory",
            VmOptions {
                cpus: None,
                memory: Some(size("64GiB")),
                ..VmOptions::default()
            },
            VmSettings::default(),
            "--memory 64GiB is outside what this host allows (128MiB to 16GiB)",
        ),
        (
            "cpus =",
            VmOptions::default(),
            configured.clone(),
            "cpus = 64 (/c/config.toml:3) is outside what this host allows (1 to 8 CPUs)",
        ),
        (
            "memory =",
            VmOptions {
                cpus: Some(2),
                memory: None,
                ..VmOptions::default()
            },
            configured,
            "memory = \"64GiB\" (/c/config.toml:4) is outside what this host allows (128MiB to 16GiB)",
        ),
    ];
    for (name, options, settings, message) in rows {
        let refused: Result<Resources, ResourceOutOfRange> =
            resources(&options, &settings, &limits);
        assert_eq!(
            refused.map_err(|error| error.to_string()),
            Err(message.to_owned()),
            "{name}"
        );
    }
}

/// A `--worktree` VM run shares the planned Git directory only while the repository it was
/// planned in still holds the current directory and still resolves to it: the planner reports
/// the issue that refuses the run.
#[test]
fn a_worktree_source_that_moved_is_refused() {
    let temp = pandra_test_support::TempDir::new();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).expect("the repository");
    pandra_test_support::GitFixture::init(&repo).commit_all("first");
    let outside = temp.path().join("outside");
    std::fs::create_dir(&outside).expect("a directory no repository holds");
    let gone = temp.path().join("gone/.git");
    let rows = [
        (
            "no repository any more",
            &outside,
            repo.join(".git"),
            IssueCode::ValueInvalid,
        ),
        (
            "a planned directory that is gone",
            &repo,
            gone,
            IssueCode::IoError,
        ),
    ];
    let rules = crate::harness::registry::harness_rules();
    let settings = pandra_config::resolve_run(
        None,
        &pandra_config::RunInputs {
            identity: "demo",
            implicit_harness: Some(pandra_protocol::HarnessKind::ClaudeCode),
            adapters: &rules,
            backend: Some(pandra_protocol::Backend::Vm),
            ..pandra_config::RunInputs::default()
        },
    )
    .expect("no configuration resolves");
    for (name, dir, planned, code) in rows {
        let cx = crate::testing::ContextBuilder::new(dir)
            .vars(pandra_test_support::git_env(temp.path()).iter())
            .var("HOME", temp.path())
            .options(crate::ContextOptions {
                test_guest: Some(crate::testing::test_guest(&temp.path().join(name))),
                ..crate::ContextOptions::default()
            })
            .build()
            .expect("a context");
        let workspace = crate::run::PlannedWorkspace::Worktree {
            path: temp.path().join("worktree"),
            worktree: pandra_state::WorktreeRecord {
                common_dir: planned.to_string_lossy().into_owned(),
                branch: "pandra/demo".to_owned(),
                start_commit: "0".repeat(40),
            },
        };
        let input = super::VmPlanInput {
            settings: &settings,
            options: &VmOptions::default(),
            harness: None,
            harness_version: None,
            workspace: Some(&workspace),
            mcp: &crate::run::mcp::McpPlan::default(),
            resumed: None,
            sync: pandra_protocol::CommandLine::new(["pandra", "sync"]),
        };
        let mut problems = crate::problems::Problems::default();

        let _ = super::plan_vm(&cx, &input, &mut problems, &mut Vec::new());

        let codes: Vec<IssueCode> = problems
            .found()
            .iter()
            .map(|(issue, _)| issue.code)
            .collect();
        assert!(codes.contains(&code), "{name}: {codes:?}");
    }
}
