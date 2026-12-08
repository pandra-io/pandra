//! How the results of `pandra init`, `build`, `add`, `remove`, and `lock` are shown.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io;
use std::path::Path;

use pandra_ops::{Coloring, diff_lines, fields_text, package_title, short_commit};
use pandra_package::{Digest, Escaped, ShellCommand, ShownCommand, Untrusted};
use pandra_protocol::{
    AddDocument, BaseReportDocument, BuildDocument, CommandLine, ComponentChange, ComponentKind,
    ComponentUpdate, HookSummary, InitDocument, LockDocument, LockfileChanges, MarkedEntry,
    McpAdded, McpMethodSource, NameSource, PluginReport, RemoveComponentsDocument, SkillTools,
    plugin_header,
};

use crate::change::{Side, update_fields};
use crate::inspect_text::{BaseHeading, base_text};
use crate::output;
use crate::plugin::plugins_text;
use crate::render::{Shown, Style, comma_list, json_or_warnings, stored_text};
use crate::skill_links::outside_text;

/// Shows the result of `pandra init`. People see it on stderr, as a status line, unless `--quiet`.
pub(crate) fn render_init(style: Style, document: &InitDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    if style.quiet {
        return Ok(());
    }
    let project = &document.project;
    let hint = match project.name_source {
        NameSource::Directory => {
            " (name derived from the directory name; use --name to choose another)"
        }
        NameSource::Flag => "",
    };
    output::stderr_text(&format!(
        "Created pandra.toml for agent {}{hint}\n",
        Untrusted(&project.name)
    ))
}

/// Shows the result of `pandra build`. The result line goes to stdout, since it is the command's
/// answer. A package file is named as `typed` on the command line; without one the package went to
/// the store.
pub(crate) fn render_build(
    style: Style,
    document: &BuildDocument,
    typed: Option<&Path>,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let package = &document.package;
    let Some(typed) = typed else {
        return output::stdout_text(&stored_text("Built", package));
    };
    output::stdout_text(&format!(
        "Wrote {}\n{}\n",
        package_title(&package.name, package.version.as_deref()),
        fields_text(&[
            ("File:", Escaped(typed.display()).to_string()),
            ("Digest:", package.package_digest.to_string()),
        ])
    ))
}

/// Shows the result of `pandra add`: each component added, updated, or left as it was, the
/// lockfile's changes, and the tools and hooks of the skills pinned, new entries marked. Its
/// steps start with `words`, `pandra` and the configuration file this command used, and end
/// with `offline`, the `--offline` of a command that ran offline.
pub(crate) fn render_add(
    style: Style,
    words: &[String],
    offline: Option<&str>,
    document: &AddDocument,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&add_text(document, words, offline, style.stdout))
}

/// The text of [`render_add`], its diffs colored as `coloring` says.
fn add_text(
    document: &AddDocument,
    words: &[String],
    offline: Option<&str>,
    coloring: Coloring,
) -> String {
    if let Some(mcp) = &document.mcp {
        // Bringing the lockfile up to date may pin plugins and skills the definition names.
        let mut text = mcp_text(document, mcp, coloring);
        text.push_str(&pinned_text(
            document.base.as_ref(),
            &document.plugins,
            &document.skills,
            &document.previous_unavailable,
        ));
        return text;
    }
    let mut text = String::new();
    let mut header = LockfileHeader::Shown;
    // The lockfile's lines come after an update's diff, so the line of an added table names
    // them only when no diff follows it.
    let diff_follows = document.updated.iter().any(has_diff);
    for added in &document.added {
        match table_of(added.component, added.name.as_deref()) {
            Some(table) => {
                let lockfile = (!diff_follows).then_some(&document.lockfile);
                added_line(&mut text, &table, lockfile, &mut header);
            }
            None => {
                let _ = writeln!(text, "Added {}", component_text(added));
            }
        }
    }
    for updated in &document.updated {
        let what = updated.hook.as_ref().map(hook_text);
        let what = what.or_else(|| table_of(updated.component, updated.name.as_deref()));
        let what = what.unwrap_or_else(|| {
            let name = component_name(updated.name.as_deref());
            format!("{}{name}", kind_text(updated.component, updated.index))
        });
        update_block(&mut text, &what, updated, coloring);
    }
    for unchanged in &document.unchanged {
        match table_of(unchanged.component, unchanged.name.as_deref()) {
            Some(table) => {
                let _ = writeln!(text, "{table} is unchanged.");
            }
            None => {
                let _ = writeln!(text, "Unchanged {}", component_text(unchanged));
            }
        }
    }
    let view = LockfileView {
        header,
        shown: &document.updated,
        coloring,
    };
    text.push_str(&lockfile_text(&document.lockfile, &view));
    text.push_str(&pinned_text(
        document.base.as_ref(),
        &document.plugins,
        &document.skills,
        &document.previous_unavailable,
    ));
    if let Some(command) = &document.plugin_command {
        let _ = writeln!(
            text,
            "\nTo add the whole plugin instead, following its skills when it is upgraded:"
        );
        // The skills this command selected from the plugin would be its names a second time.
        let selected = (document.added.iter())
            .chain(&document.unchanged)
            .map(|change| (change.component, &change.name))
            .chain((document.updated.iter()).map(|update| (update.component, &update.name)))
            .filter(|(kind, _)| *kind == ComponentKind::Skill)
            .filter_map(|(_, name)| name.as_deref());
        for name in selected {
            let remove = (words.iter().map(String::as_str))
                .chain(["remove", name])
                .chain(offline);
            let _ = writeln!(
                text,
                "  {}",
                ShownCommand(&CommandLine::new(remove).render())
            );
        }
        let _ = writeln!(text, "  {}", ShownCommand(command));
    }
    text
}

/// What the base, the plugins, and the skills pinned bring: the base's block and each plugin's,
/// the tools and hooks of the skills, after a blank line when a block came before them, and
/// which previous pins could not be compared.
fn pinned_text(
    base: Option<&BaseReportDocument>,
    plugins: &[PluginReport],
    skills: &[SkillTools],
    unavailable: &[String],
) -> String {
    let mut text = base.map_or_default(|base| base_text(base, BaseHeading::SourceOnly));
    text.push_str(&plugins_text(plugins));
    let tools = tools_text(skills);
    if !text.is_empty() && !tools.is_empty() {
        text.push('\n');
    }
    text.push_str(&tools);
    text.push_str(&outside_text(skills));
    if !unavailable.is_empty() {
        // Skill names and namespaces hold nothing `Untrusted` would change.
        let _ = writeln!(
            text,
            "\nThe previous pins of {} could not be read or fetched again, so all their entries are marked new.",
            unavailable.join(", ")
        );
    }
    text
}

/// A skill's or a plugin's table as people write it, or `None` for another component.
fn table_of(kind: ComponentKind, name: Option<&str>) -> Option<String> {
    match (kind, name) {
        (ComponentKind::Skill, Some(name)) => Some(format!("`[skills.{}]`", Untrusted(name))),
        // A plugin's name is a namespace, which holds nothing `Untrusted` would change.
        (ComponentKind::Plugin, Some(name)) => Some(format!("`{}`", plugin_header(name))),
        (ComponentKind::Base, _) => Some("`[base]`".to_owned()),
        _ => None,
    }
}

/// Whether the two sides of `update` show different fields, so that a diff shows it.
fn has_diff(update: &ComponentUpdate) -> bool {
    update_fields(update, Side::Old) != update_fields(update, Side::New)
}

/// Writes `Updated <what>` and the diff of `update`, or `Updated <what>.` when both sides show
/// the same fields: a table that changed other keys, which its report shows.
fn update_block(text: &mut String, what: &str, update: &ComponentUpdate, coloring: Coloring) {
    let old = update_fields(update, Side::Old);
    let new = update_fields(update, Side::New);
    if old == new {
        let _ = writeln!(text, "Updated {what}.");
        return;
    }
    let _ = writeln!(text, "Updated {what}");
    for line in diff_lines(&old, &new, 2, coloring) {
        let _ = writeln!(text, "{line}");
    }
}

/// Writes that `table` was added to `pandra.toml`, and that `pandra.lock` was updated when
/// `lockfile` is given and says it was written, which `header` then leaves out.
fn added_line(
    text: &mut String,
    table: &str,
    lockfile: Option<&LockfileChanges>,
    header: &mut LockfileHeader,
) {
    let updated = if lockfile.is_some_and(|lockfile| lockfile.written) {
        *header = LockfileHeader::AlreadySaid;
        " and updated pandra.lock"
    } else {
        ""
    };
    let _ = writeln!(text, "Added {table} to pandra.toml{updated}.");
}

/// Whether the line above already said that the lockfile was updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockfileHeader {
    /// Print `Updated pandra.lock`.
    Shown,
    /// Leave it out.
    AlreadySaid,
}

/// The lines of `pandra add --mcp`: the method of a registry entry and, when Pandra chose it, why
/// the others cannot be selected, or the inputs of an MCP Bundle it renamed, then what happened to
/// the table, its diff colored as `coloring` says.
fn mcp_text(document: &AddDocument, mcp: &McpAdded, coloring: Coloring) -> String {
    let mut text = String::new();
    if let Some(renamed) = mcp
        .renamed_inputs
        .as_deref()
        .filter(|list| !list.is_empty())
    {
        let pairs = renamed
            .iter()
            .map(|input| format!("{} to {}", Untrusted(&input.from), Untrusted(&input.to)));
        let _ = writeln!(text, "Renamed inputs: {}", comma_list(pairs, ", "));
    }
    if let Some(method) = &mcp.method {
        let (kind, place) = method.split_once(':').unwrap_or((method.as_str(), ""));
        let detail = match &mcp.runs {
            Some(runs) => format!("runs {runs}"),
            None => format!("requests go to {}", pandra_ops::host_of(place)),
        };
        let how = match mcp.method_source {
            Some(McpMethodSource::Flag) => "given with --method",
            Some(McpMethodSource::Terminal) => "chosen",
            Some(McpMethodSource::Project) => "already selected",
            Some(McpMethodSource::Only) | None => "the only supported method",
        };
        let _ = writeln!(
            text,
            "Method: {}, {} ({}), {how}",
            Untrusted(kind),
            Untrusted(place),
            Untrusted(&detail)
        );
    }
    // The methods Pandra could not choose explain a choice only when Pandra made it: after the user
    // picked or named a method, they would read as a warning about that choice.
    let chosen_by_pandra = matches!(mcp.method_source, Some(McpMethodSource::Only) | None);
    for unsupported in mcp.unsupported.iter().filter(|_| chosen_by_pandra) {
        let (kind, place) = unsupported
            .method
            .split_once(':')
            .unwrap_or((unsupported.method.as_str(), ""));
        let _ = writeln!(
            text,
            "  Unsupported: {} {} ({})",
            Untrusted(kind),
            Untrusted(place),
            comma_list(unsupported.reasons.iter().map(Untrusted), "; ")
        );
    }
    let table = format!("`[mcp-servers.{}]`", Untrusted(&mcp.name));
    let mut header = LockfileHeader::Shown;
    if document.added.is_empty() {
        if let Some(update) = document.updated.first() {
            update_block(&mut text, &table, update, coloring);
        } else {
            let _ = writeln!(text, "{table} is unchanged.");
        }
        // An update of a bundled server lists its files; a first conversion adds every one.
        if let Some(files) = &mcp.files {
            for (label, paths) in [
                ("added", &files.added),
                ("changed", &files.changed),
                ("removed", &files.removed),
            ] {
                for path in paths {
                    let _ = writeln!(text, "  {label:<8} {}", Untrusted(path));
                }
            }
        }
    } else {
        added_line(&mut text, &table, Some(&document.lockfile), &mut header);
    }
    // Every pin the add made beside the table's, as `pandra lock` lists them.
    let view = LockfileView {
        header,
        shown: &document.updated,
        coloring,
    };
    text.push_str(&lockfile_text(&document.lockfile, &view));
    text
}

/// Shows the result of `pandra remove`.
pub(crate) fn render_remove(style: Style, document: &RemoveComponentsDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let mut text = String::new();
    for removed in &document.removed {
        match table_of(removed.component, removed.name.as_deref()) {
            Some(table) => {
                let _ = writeln!(text, "Removed {table} from pandra.toml.");
            }
            None => {
                let _ = writeln!(text, "Removed {}", component_text(removed));
            }
        }
    }
    let view = LockfileView {
        header: LockfileHeader::Shown,
        shown: &[],
        coloring: style.stdout,
    };
    text.push_str(&lockfile_text(&document.lockfile, &view));
    output::stdout_text(&text)
}

/// Shows the result of `pandra lock`.
pub(crate) fn render_lock(style: Style, document: &LockDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    // `lock` writes nothing only when the lockfile is up to date, or not needed.
    let mut text = if document.lockfile.written || !document.lockfile.needed {
        let view = LockfileView {
            header: LockfileHeader::Shown,
            shown: &[],
            coloring: style.stdout,
        };
        lockfile_text(&document.lockfile, &view)
    } else {
        "pandra.lock is up to date\n".to_owned()
    };
    text.push_str(&pinned_text(
        document.base.as_ref(),
        &document.plugins,
        &document.skills,
        &document.previous_unavailable,
    ));
    output::stdout_text(&text)
}

/// A component as `skill NAME from SOURCE (REVISION)`.
fn component_text(change: &ComponentChange) -> String {
    if let Some(hook) = &change.hook {
        return hook_text(hook);
    }
    let kind = kind_text(change.component, change.index);
    let name = component_name(change.name.as_deref());
    // A base from a registry has no commit: its digest stands for it.
    let pin = match (&change.revision, change.digest) {
        (Some(revision), _) => format!(" (commit {})", Untrusted(short_commit(revision))),
        (None, Some(digest)) if change.component == ComponentKind::Base => {
            format!(" ({})", digest.short())
        }
        _ => String::new(),
    };
    if change.source.is_empty() {
        return format!("{kind}{name}{pin}");
    }
    // An MCP server's version stands for a commit.
    let version = change
        .version
        .as_deref()
        .map_or_default(|version| format!(" {}", Untrusted(version)));
    format!(
        "{kind}{name} from {}{version}{pin}",
        Untrusted(&change.source)
    )
}

/// A hook as the lists of `add` and `remove` show it: `hook <event> <matcher> runs <file>`.
fn hook_text(hook: &HookSummary) -> String {
    format!("hook {}", ShellCommand(&hook.line()))
}

/// A component's kind as people read it, with an instructions entry's position counted from 1.
fn kind_text(kind: ComponentKind, index: Option<u32>) -> String {
    match (kind, index) {
        (ComponentKind::Skill, _) => "skill".to_owned(),
        (ComponentKind::Instructions, Some(index)) => format!("instructions #{}", index + 1),
        (ComponentKind::Instructions, None) => "instructions".to_owned(),
        (ComponentKind::Prompt, _) => "prompt".to_owned(),
        (ComponentKind::McpServer, _) => "MCP server".to_owned(),
        (ComponentKind::Plugin, _) => "plugin".to_owned(),
        (ComponentKind::Base, _) => "base".to_owned(),
        (ComponentKind::Hook, _) => "hook".to_owned(),
    }
}

/// A component's name after a space, or nothing when it has none.
fn component_name(name: Option<&str>) -> String {
    name.map_or_default(|name| format!(" {}", Untrusted(name)))
}

/// How the lockfile's changes are shown.
struct LockfileView<'a> {
    /// Whether a line above already said that the lockfile was updated.
    header: LockfileHeader,
    /// The updates the command showed above, whose pins the lockfile's lines leave out.
    shown: &'a [ComponentUpdate],
    /// Whether the diffs are colored.
    coloring: Coloring,
}

/// A pin as the lockfile's lines compare it with a table's diff: its commit and its digest.
type PinKey<'a> = (Option<&'a str>, Option<Digest>);

/// The fields of a change's old and new side.
type Fields = [Vec<(&'static str, String)>; 2];

/// A component as the lockfile's lines find its update: its kind, name, and index.
type ComponentKey<'a> = (ComponentKind, Option<&'a str>, Option<u32>);

/// What changed in the lockfile, under `Updated pandra.lock` unless `view` says a line above
/// already said so, each entry pinned again with its diff, and without what a diff of the
/// updates `view` shows already showed: the first pin of an update's component, an entry pinned
/// again whose fields are the update's on both sides, or one removed at the update's old pin;
/// then the line of a lockfile rewritten in the current version, alone when no entry changed.
fn lockfile_text(changes: &LockfileChanges, view: &LockfileView<'_>) -> String {
    if !changes.needed {
        return "pandra.lock is not needed: nothing in pandra.toml is pinned\n".to_owned();
    }
    if !changes.written {
        return "pandra.lock unchanged\n".to_owned();
    }
    let only_rewritten = changes.version_rewritten.is_some()
        && changes.added.is_empty()
        && changes.repinned.is_empty()
        && changes.removed.is_empty();
    // A rewrite that moved no pin says so on its own line, under no header.
    let mut text = match view.header {
        LockfileHeader::Shown if !only_rewritten => String::from("Updated pandra.lock\n"),
        LockfileHeader::Shown | LockfileHeader::AlreadySaid => String::new(),
    };
    // Only an update with a diff shows its fields; a one-line update shows none.
    let shown: HashMap<ComponentKey<'_>, (Fields, PinKey<'_>)> = (view.shown.iter())
        .filter_map(|update| {
            let fields = [Side::Old, Side::New].map(|side| update_fields(update, side));
            let [old, new] = &fields;
            (old != new).then(|| {
                let key = (update.component, update.name.as_deref(), update.index);
                (
                    key,
                    (fields, (update.old_revision.as_deref(), update.old_digest)),
                )
            })
        })
        .collect();
    for added in &changes.added {
        // A first pin is the new pin of the update that shows its component.
        if shown.contains_key(&(added.component, added.name.as_deref(), added.index)) {
            continue;
        }
        let _ = writeln!(text, "  pinned {}", component_text(added));
    }
    for repinned in &changes.repinned {
        let fields = [Side::Old, Side::New].map(|side| update_fields(repinned, side));
        let key = (repinned.component, repinned.name.as_deref(), repinned.index);
        if shown.get(&key).is_some_and(|(diff, _)| *diff == fields) {
            continue;
        }
        let name = component_name(repinned.name.as_deref());
        let kind = kind_text(repinned.component, repinned.index);
        let _ = writeln!(text, "  pinned again {kind}{name}");
        let [old, new] = &fields;
        for line in diff_lines(old, new, 4, view.coloring) {
            let _ = writeln!(text, "{line}");
        }
    }
    for removed in &changes.removed {
        let pin = (removed.revision.as_deref(), removed.digest);
        if shown
            .get(&(removed.component, removed.name.as_deref(), removed.index))
            .is_some_and(|(_, old)| *old == pin)
        {
            continue;
        }
        let _ = writeln!(text, "  removed {}", component_text(removed));
    }
    if let Some(versions) = &changes.version_rewritten {
        let _ = writeln!(
            text,
            "Rewrote pandra.lock at version {}, keeping every pin",
            versions.current
        );
    }
    text
}

/// The tools each pinned skill pre-approves and the hooks preparation removes, entries new since
/// the previous pin marked `(new)`.
fn tools_text(skills: &[SkillTools]) -> String {
    let marked = |entries: &[MarkedEntry]| -> String {
        let marked = entries.iter().map(|entry| {
            let new = if entry.new { " (new)" } else { "" };
            format!("{}{new}", Untrusted(&entry.value))
        });
        comma_list(marked, ", ")
    };
    let mut text = String::new();
    for skill in skills {
        if !skill.allowed_tools.is_empty() {
            let _ = writeln!(
                text,
                "{} pre-approves: {}",
                Untrusted(&skill.name),
                marked(&skill.allowed_tools)
            );
        }
        if !skill.removed_hooks.is_empty() {
            let _ = writeln!(
                text,
                "{} hooks, which preparation removes: {}",
                Untrusted(&skill.name),
                marked(&skill.removed_hooks)
            );
        }
    }
    text
}

#[cfg(test)]
mod tests;
