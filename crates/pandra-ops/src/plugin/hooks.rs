//! A plugin's hooks in what `add` and `lock` report: the hooks a table takes, marked new against
//! the previous pin, what is not taken, and whether the plugin's files changed.

use pandra_fs::Budget;
use pandra_package::Untrusted;
use pandra_project::{
    LockedPlugin, NotTaken, NotTakenReason, Plugin, PluginEntry, PluginHook, Source, fallback_name,
    read_plugin, read_plugin_hooks,
};
use pandra_protocol::{HookSummary, MarkedHook, NotTakenHook, PluginReport};
use pandra_state::SourceStore;

use super::{PreviousReads, plugin_invalid, refetch, stored_previous};
use crate::net::Net;
use crate::{Context, OpError};

/// Puts into `report` the hooks `entry` takes from `plugin`, each marked new unless the plugin
/// at `previous` had a taken hook with the same event, matcher, command, and timeout, what is
/// not taken, and whether the plugin's files changed since `previous`. The previous plugin is
/// read as [`plugin_tools`](super::plugin_tools) reads a previous skill, from the source store by the pin's `digest`,
/// else fetched again; when it cannot be obtained, every hook is new and `plugin <name>` is
/// pushed to `reads.unavailable`. Nothing is read for a table with `hooks = false`.
///
/// # Errors
///
/// `plugin_invalid` when the plugin's hooks files cannot be read or a taken hook cannot be in a
/// package.
#[expect(
    clippy::too_many_arguments,
    reason = "plugin_tools' arguments and the report"
)]
pub(crate) async fn plugin_hooks(
    cx: &Context,
    net: &Net<'_>,
    entry: &PluginEntry,
    plugin: &Plugin,
    previous: Option<&LockedPlugin>,
    budget: &mut Budget,
    reads: &mut PreviousReads,
    report: &mut PluginReport,
) -> Result<(), OpError> {
    let Some(tree) = plugin.whole.as_ref().filter(|_| entry.takes_hooks()) else {
        return Ok(());
    };
    let hooks = read_plugin_hooks(tree, plugin)
        .and_then(|hooks| hooks.check().map(|()| hooks))
        .map_err(|error| plugin_invalid(&Source::shown(&entry.source), &error))?;
    let old = match previous {
        Some(previous) => previous_hooks(cx, net, previous, budget, reads).await,
        None => Some(Vec::new()),
    };
    if old.is_none() {
        reads.unavailable.push(format!("plugin {}", entry.name));
    }
    report.hooks = hooks
        .taken
        .iter()
        .map(|hook| MarkedHook {
            hook: hook_summary(hook),
            new: old.as_ref().is_none_or(|old| !old.contains(hook)),
        })
        .collect();
    report.hooks_not_taken = hooks.not_taken.iter().map(not_taken_hook).collect();
    report.hook_files_changed = previous
        .and_then(|previous| previous.digest)
        .zip(plugin.whole_digest)
        .is_some_and(|(old, now)| old != now);
    Ok(())
}

/// The taken hooks of the plugin `previous` pins: none when it had no hooks, and `None` when its
/// content cannot be obtained within what is left of `budget` or its hooks cannot be read.
async fn previous_hooks(
    cx: &Context,
    net: &Net<'_>,
    previous: &LockedPlugin,
    budget: &mut Budget,
    reads: &mut PreviousReads,
) -> Option<Vec<PluginHook>> {
    let Some(digest) = previous.digest else {
        return Some(Vec::new());
    };
    let store = SourceStore::open(cx.dirs());
    let plugin = match stored_previous(&store, &digest, budget, reads) {
        Some(tree) => {
            let mut plugin = read_plugin(&tree, fallback_name(&previous.source).as_deref()).ok()?;
            plugin.whole = Some(tree);
            plugin
        }
        // Past the budget, nothing more is read.
        None if reads.exhausted => return None,
        None => refetch(net, previous, budget, reads).await?,
    };
    let hooks = read_plugin_hooks(plugin.whole.as_ref()?, &plugin).ok()?;
    Some(hooks.taken)
}

/// A plugin's hook as the documents list it, without the matcher when it matches everything.
pub(crate) fn hook_summary(hook: &PluginHook) -> HookSummary {
    HookSummary {
        event: hook.event.as_str().to_owned(),
        matcher: (!matches!(hook.matcher.as_str(), "" | "*")).then(|| hook.matcher.clone()),
        runs: hook.command.clone(),
        plugin: None,
    }
}

/// A part of a plugin's hooks that is not taken, as a line shows it: `SubagentStart (an event
/// Pandra does not deliver)`, or `modules in hooks/hooks.json` for a key of a hooks file.
pub fn not_taken_text(not_taken: &NotTakenHook) -> String {
    let event = Untrusted(&not_taken.event);
    match &not_taken.file {
        Some(file) => format!("{event} in {}", Untrusted(file)),
        None => format!("{event} ({})", Untrusted(&not_taken.reason)),
    }
}

/// What is not taken of a plugin's hooks, as the documents list it.
pub(crate) fn not_taken_hook(not_taken: &NotTaken) -> NotTakenHook {
    let (reason, file) = match &not_taken.reason {
        NotTakenReason::Event => ("an event Pandra does not deliver".to_owned(), None),
        NotTakenReason::FileKey(path) => ("a key Pandra does not read".to_owned(), Some(path)),
        NotTakenReason::HandlerType(kind) => (format!("a handler of type {kind}"), None),
        NotTakenReason::HandlerKey(key) => (format!("a handler with {key}"), None),
    };
    NotTakenHook {
        event: not_taken.event.clone(),
        reason,
        file: file.cloned(),
    }
}
