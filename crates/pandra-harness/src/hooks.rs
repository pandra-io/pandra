//! The agent's hooks in a generation: the package's hook files, one wrapper per hook that the
//! harness runs, and the home link through which the wrappers find them.

use pandra_package::{FileMode, HOOKS_DIR, Hook, HookEvent, HookRun, Package, PackagePath, Tree};
use pandra_protocol::CommandLine;

use crate::adapter::{FileRole, HomeEntry, RoleRef};

/// The home link to the generation's `hooks/`.
const HOME_LINK: &str = "pandra-hooks";

/// The directory below the home link of the wrappers, one per hook by its index from 1.
const WRAPPERS: &str = "run";

/// The directory in the session's harness home of each plugin's data, which persists across the
/// session's runs.
const PLUGIN_DATA: &str = "pandra-hook-data";

/// A hook as the harness gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredHook {
    /// The event it runs on.
    pub event: HookEvent,
    /// The values of the event it runs for, or `None` for every value.
    pub matcher: Option<String>,
    /// The text the harness runs: `"$<home variable>/pandra-hooks/run/<index>"`.
    pub command: String,
    /// The longest it runs, in seconds.
    pub timeout: u32,
}

/// The hooks as the harness gets them, in `hooks`' order, each running its wrapper in the home
/// that `home_variable` names.
pub fn delivered_hooks(hooks: &[Hook], home_variable: &str) -> Vec<DeliveredHook> {
    hooks
        .iter()
        .zip(1..)
        .map(|(hook, index): (&Hook, u32)| DeliveredHook {
            event: hook.event,
            matcher: hook.matcher.as_ref().map(|m| m.as_str().to_owned()),
            command: format!("\"${home_variable}/{HOME_LINK}/{WRAPPERS}/{index}\""),
            timeout: hook.timeout_seconds(),
        })
        .collect()
}

/// Lays `hooks` out in `generation`: the package's `hooks/` as it is, an executable wrapper
/// `hooks/run/<index>` per hook, and the home link `pandra-hooks` to the generation's `hooks/`. A
/// wrapper finds the files through the home that `home_variable` names, so it runs in every
/// session's home. Adds nothing for no hooks.
///
/// # Panics
///
/// When `generation` already holds something below `hooks/`, which nothing else prepares.
pub fn prepare_hooks(
    hooks: &[Hook],
    package: &Package,
    home_variable: &str,
    generation: &mut Tree,
    home: &mut Vec<HomeEntry>,
) {
    if hooks.is_empty() {
        return;
    }
    let prefix = format!("{HOOKS_DIR}/");
    for (path, node) in package.tree().iter() {
        if path.as_str().starts_with(&prefix) {
            generation
                .insert_node(path.clone(), node)
                .expect("the generation holds nothing below hooks/");
        }
    }
    let root = format!("\"${home_variable}/{HOME_LINK}/\"");
    for (hook, index) in hooks.iter().zip(1_u32..) {
        let path = PackagePath::try_new(&format!("{HOOKS_DIR}/{WRAPPERS}/{index}"))
            .expect("a wrapper's path is a package path");
        generation
            .insert_file(
                path,
                wrapper(hook, home_variable, &root).into_bytes(),
                FileMode::Executable,
            )
            .expect("the package's hooks/ holds no run/");
    }
    home.push(HomeEntry::Link {
        path: HOME_LINK.to_owned(),
        target: RoleRef::new(FileRole::Generation, HOOKS_DIR),
    });
}

/// The script that runs `hook`; `root` is the home link's path, double-quoted for `/bin/sh`.
fn wrapper(hook: &Hook, home_variable: &str, root: &str) -> String {
    match &hook.run {
        HookRun::File(path) => {
            let rest = path
                .as_str()
                .strip_prefix(HOOKS_DIR)
                .and_then(|rest| rest.strip_prefix('/'))
                .expect("a hook's file lies below hooks/");
            format!(
                "#!/bin/sh\nexec {root}{}\n",
                CommandLine::new([rest]).render()
            )
        }
        // The plugin's name follows the namespace grammar, so it needs no quotes; the command is
        // the package's only text in the script, quoted once.
        HookRun::Plugin { plugin, command } => format!(
            "#!/bin/sh\n\
             CLAUDE_PLUGIN_ROOT={root}plugins/{plugin}\n\
             PLUGIN_ROOT=\"$CLAUDE_PLUGIN_ROOT\"\n\
             CLAUDE_PLUGIN_DATA=\"${home_variable}/{PLUGIN_DATA}/{plugin}\"\n\
             PLUGIN_DATA=\"$CLAUDE_PLUGIN_DATA\"\n\
             export CLAUDE_PLUGIN_ROOT PLUGIN_ROOT CLAUDE_PLUGIN_DATA PLUGIN_DATA\n\
             mkdir -p \"$CLAUDE_PLUGIN_DATA\"\n\
             exec {}\n",
            CommandLine::new(["/bin/sh", "-c", command]).render()
        ),
    }
}
