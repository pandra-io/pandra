//! Chains of bases: their depth limit and the source budget they share.

use std::fs;
use std::path::Path;

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{LockRequestMode, OpError, OperationLimits};
use pandra_package::{Limits, Package};
use pandra_project::LockMode;
use pandra_protocol::ErrorCode;

use super::{built, git_base, write_project};

/// Writes a chain of `bases` local bases below the fixture's project, each named `b<n>` at
/// `<root>/b<n>` with a skill of its own, the last with none.
fn chain_of_bases(fixture: &Fixture, bases: usize) {
    for n in 1..=bases {
        let tables = if n < bases {
            format!("\n[base]\npath = \"../b{}\"\n", n + 1)
        } else {
            String::new()
        };
        write_project(
            &fixture.root.path().join(format!("b{n}")),
            &format!("b{n}"),
            &tables,
            &[&format!("s{n}")],
        );
    }
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../b1\"\n",
        &[],
    );
}

/// The stack of the thread `pandra` runs a command on: its main thread, 8 MiB on Linux and macOS.
const MAIN_THREAD_STACK: usize = 8 * 1024 * 1024;

/// What `run` gives back, run on a thread with the stack of `pandra`'s main thread, since each
/// base in a chain nests its build in the one above it.
fn on_the_main_stack<T: Send>(run: impl FnOnce(&tokio::runtime::Runtime) -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(MAIN_THREAD_STACK)
            .spawn_scoped(scope, || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime");
                run(&runtime)
            })
            .expect("a thread")
            .join()
            .expect("the build does not panic")
    })
}

/// Builds the fixture's project as [`built`] does, on the main thread's stack.
fn built_on_the_main_stack(fixture: &Fixture) -> Result<Package, OpError> {
    on_the_main_stack(|runtime| runtime.block_on(built(fixture, NetworkMode::Offline)))
}

#[test]
fn a_chain_of_4_bases_builds() {
    let fixture = Fixture::new();
    chain_of_bases(&fixture, 4);

    let package = built_on_the_main_stack(&fixture).expect("built");

    assert_eq!(package.manifest().skills.len(), 4);
}

#[test]
fn a_chain_of_5_bases_is_refused() {
    let fixture = Fixture::new();
    chain_of_bases(&fixture, 5);

    let error = built_on_the_main_stack(&fixture).expect_err("one base too many");

    assert_eq!(error.code(), ErrorCode::BaseChainTooDeep);
    let message = error.to_error_object().message;
    assert!(
        message.starts_with("the chain of bases is deeper than 4: ")
            && message.ends_with(" -> ../b5"),
        "{message}"
    );
}

/// Commits a chain of `bases` local bases at `agents/b<n>` of the fixture's repository, tagged
/// `chain-v1`, and puts the project on `agents/b1` as a Git base, so that the chain continues
/// through a fetched repository.
fn git_chain_of_bases(fixture: &Fixture, bases: usize) {
    for n in 1..=bases {
        let tables = if n < bases {
            format!("\n[base]\npath = \"../b{}\"\n", n + 1)
        } else {
            String::new()
        };
        write_project(
            &fixture.repo.path().join(format!("agents/b{n}")),
            &format!("b{n}"),
            &tables,
            &[&format!("s{n}")],
        );
    }
    fixture.repo.commit_all("chain");
    fixture.repo.git(&["tag", "chain-v1"]);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(fixture, "agents/b1", "tag = \"chain-v1\""),
        &[],
    );
}

#[test]
fn a_git_chain_of_4_bases_builds() {
    let fixture = Fixture::new();
    git_chain_of_bases(&fixture, 4);

    let package = on_the_main_stack(|runtime| {
        runtime.block_on(async {
            fixture.lock(LockMode::Sync).await?;
            built(&fixture, NetworkMode::Offline).await
        })
    })
    .expect("built");

    assert_eq!(package.manifest().skills.len(), 4);
}

#[test]
fn a_git_chain_of_5_bases_is_refused() {
    let fixture = Fixture::new();
    git_chain_of_bases(&fixture, 5);

    let error = on_the_main_stack(|runtime| runtime.block_on(fixture.lock(LockMode::Sync)))
        .expect_err("one base too many");

    assert_eq!(error.code(), ErrorCode::BaseChainTooDeep);
    assert!(!fixture.project().join("pandra.lock").exists());
}

/// Adds `files` small files to the skill `skill` of the project at `dir`.
fn fill_skill(dir: &Path, skill: &str, files: usize) {
    let data = dir.join("skills").join(skill).join("data");
    fs::create_dir_all(&data).expect("a directory");
    for n in 0..files {
        fs::write(data.join(format!("{n}.txt")), "x").expect("a file");
    }
}

#[test]
fn a_chain_shares_one_source_budget() {
    // Each base has a skill of 400 files, which the base above it leaves out. Each build reads
    // the package of its base and its own skill, about 800 entries, within the budget of 1,000;
    // the operation reads the three packages, about 1,200.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    for (name, base) in [("b1", Some("b2")), ("b2", Some("b3")), ("b3", None)] {
        let dir = fixture.root.path().join(name);
        let tables = base.map_or_else(String::new, |base| {
            format!("\n[base]\npath = \"../{base}\"\nexclude-skills = [\"{base}-big\"]\n")
        });
        write_project(&dir, name, &tables, &[&format!("{name}-big")]);
        fill_skill(&dir, &format!("{name}-big"), 400);
    }
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../b1\"\nexclude-skills = [\"b1-big\"]\n",
        &[],
    );

    let error = built_on_the_main_stack(&fixture).expect_err("the chain reads too much");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
    let message = error.to_error_object().message;
    assert!(
        message.contains("the sources this command reads, up to the base ../b"),
        "{message}"
    );
}

#[test]
fn a_chain_charges_what_a_base_inherits_once() {
    // Four bases of 100 files each, each inheriting all of its base: the operation reads about 400
    // entries, while the packages built down the chain hold about 1,000 together.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    for n in 1..=4 {
        let dir = fixture.root.path().join(format!("b{n}"));
        let tables = if n < 4 {
            format!("\n[base]\npath = \"../b{}\"\n", n + 1)
        } else {
            String::new()
        };
        write_project(&dir, &format!("b{n}"), &tables, &[&format!("s{n}")]);
        fill_skill(&dir, &format!("s{n}"), 100);
    }
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../b1\"\n",
        &[],
    );

    let package = built_on_the_main_stack(&fixture).expect("built");

    assert_eq!(package.manifest().skills.len(), 4);
}

#[test]
fn a_git_base_is_charged_once() {
    // A Git base of 130 KiB, read as the repository and built into its package: charged once,
    // it fits the 256 KiB budget; charged twice, it does not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let dir = fixture.repo.path().join("agents/big");
    write_project(&dir, "big", "", &["huge"]);
    fs::write(dir.join("skills/huge/large.txt"), vec![b'x'; 130 << 10])
        .expect("the large skill file");
    fixture.repo.commit_all("big");
    fixture.repo.git(&["tag", "big-v1"]);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/big", "tag = \"big-v1\""),
        &[],
    );

    let package = on_the_main_stack(|runtime| {
        runtime.block_on(async {
            fixture.lock(LockMode::Sync).await?;
            built(&fixture, NetworkMode::Offline).await
        })
    })
    .expect("built");

    assert_eq!(package.manifest().skills.len(), 1);
}

#[test]
fn a_chain_charges_the_external_sources_of_its_bases() {
    // Three local bases, each with its own skill of 400 files from a Git repository and leaving
    // out its base's, locked with the default budget: each base's build reads about 400 entries,
    // within the budget of 1,000, and the chain about 1,200.
    let fixture = Fixture::new();
    for n in 1..=3 {
        let dir = fixture.repo.path().join(format!("skills/x{n}"));
        fs::create_dir_all(&dir).expect("a directory");
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: x{n}\ndescription: X.\n---\nX\n"),
        )
        .expect("a file");
        fill_skill(fixture.repo.path(), &format!("x{n}"), 400);
    }
    fixture.repo.commit_all("skills");
    fixture.repo.git(&["tag", "skills-v1"]);
    let skill = |n: usize| {
        format!(
            "\n[skills.x{n}]\ngit = \"{}\"\npath = \"skills/x{n}\"\ntag = \"skills-v1\"\n",
            fixture.git_url()
        )
    };
    for n in (1..=3).rev() {
        let base = if n < 3 {
            format!(
                "\n[base]\npath = \"../b{}\"\nexclude-skills = [\"x{}\"]\n",
                n + 1,
                n + 1
            )
        } else {
            String::new()
        };
        let dir = fixture.root.path().join(format!("b{n}"));
        write_project(&dir, &format!("b{n}"), &format!("{}{base}", skill(n)), &[]);
        on_the_main_stack(|runtime| {
            runtime.block_on(fixture.lock_in(
                &fixture.context_at(NetworkMode::Online, dir.clone()),
                LockRequestMode::Run(LockMode::Sync),
            ))
        })
        .expect("each base is locked");
    }
    let fixture = fixture.with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../b1\"\nexclude-skills = [\"x1\"]\n",
        &[],
    );
    // Read from the Git cache, a read limited by what the skills hold, where a read from the
    // source store is limited by the stored archive and refused as corrupt past what is left.
    fs::remove_dir_all(fixture.dirs().data_dir().join("sources")).expect("no stored sources");

    let error = on_the_main_stack(|runtime| runtime.block_on(fixture.lock(LockMode::Sync)))
        .expect_err("the chain reads too much");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
}

#[test]
fn a_base_beside_a_git_base_in_its_repository_is_charged_once() {
    // A Git base `app` on the local base `../core` beside it, whose skill has 130 KiB of data:
    // read once with the repository, the chain fits the 256 KiB budget; read again as the local
    // base, it does not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let core = fixture.repo.path().join("agents/core");
    write_project(&core, "core", "", &["huge"]);
    fs::write(core.join("skills/huge/large.txt"), vec![b'x'; 130 << 10])
        .expect("the large skill file");
    write_project(
        &fixture.repo.path().join("agents/app"),
        "app",
        "\n[base]\npath = \"../core\"\n",
        &[],
    );
    fixture.repo.commit_all("app");
    fixture.repo.git(&["tag", "app-v1"]);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/app", "tag = \"app-v1\""),
        &[],
    );

    let package = on_the_main_stack(|runtime| {
        runtime.block_on(async {
            fixture.lock(LockMode::Sync).await?;
            built(&fixture, NetworkMode::Offline).await
        })
    })
    .expect("built");

    assert_eq!(package.manifest().skills.len(), 1);
}
