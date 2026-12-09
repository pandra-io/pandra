//! The Harnesses section: the installations `pandra harness list` lists, a `not installed` row for
//! each other harness Pandra supports, the targets of each harness, and the actions of the
//! `pandra harness` commands, with `D` making a harness the default's.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::Arc;

use pandra_ops::{
    ConfigChange, HarnessTarget, InstallRequest, OpError, Platform, Question, ReleaseVersion,
    TargetSetRequest, TargetUseRequest, TextCheck, UseRequest, adapter_names, config_target_ls,
    harness_install, harness_ls, harness_rm, proposed_target_name, release_version, source_name,
};
use pandra_protocol::{
    HarnessEntry, HarnessInstallDocument, HarnessKind, InUse, InstallationSource, Issue,
    SupportReason,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;

use crate::forms::{Answers, Created, Facts, Field, Form, FormScreen, Kind, list_field};
use crate::item::{HarnessRow, Item, ItemId, Known, Open};
use crate::jobs::{Job, JobOutput, value};
use crate::layout::ScreenMode;
use crate::list::{Rows, Table, Warnings, with_lines_above};
use crate::mouse::Click;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::common::{error_item, take_output};
use crate::screens::confirm::{Changed, ConfirmScreen, changed};
use crate::screens::parts::used_by_rows;
use crate::screens::save::SaveScreen;
use crate::style::{Styles, Tone, row_tones};
use crate::text::{ErrorView, Naming, cell, error_view, warning_view};
use crate::used_by::{PartRef, read_lists, users_of};
use crate::widgets::question::{Asked, Escape, QuestionBox, QuestionView, Reply};
use crate::widgets::typed::Typed;
use pandra_ops::Answer;

/// An installation of a row, as the actions need it.
#[derive(Debug, Clone)]
struct Installed {
    version: Option<String>,
    source: InstallationSource,
    path: String,
    /// The platform of another platform's installation, such as the VM guest's build, which
    /// runs on this machine never use; `None` for this machine's.
    platform: Option<String>,
}

/// A row: a harness, and its installation, or none for a `not installed` row.
#[derive(Debug, Clone)]
struct Entry {
    kind: HarnessKind,
    installed: Option<Installed>,
}

/// What a load of the list gives.
struct Listing {
    items: Vec<Entry>,
    /// The rows as the main pane shows them.
    shown: Vec<HarnessRow>,
    /// Each target's name and harness, in the file's order.
    targets: Vec<(String, HarnessKind)>,
    /// The harness of `defaults.target`.
    default: Option<HarnessKind>,
    /// The name a new target of each harness gets.
    proposed: Vec<(HarnessKind, String)>,
    /// The warnings of the listings, such as a pin that names no installation, each its lines.
    warnings: Vec<ErrorView>,
    /// This machine's platform, such as `darwin-arm64`, or `unknown` where Pandra cannot tell it.
    platform: String,
}

/// The Harnesses section.
pub(crate) struct Harnesses {
    table: Table,
    listing: Option<Listing>,
    /// The screen mode whose set of columns a row shows, from the panel's width.
    mode: ScreenMode,
    warnings: Warnings,
    /// How the last action ended, which the bottom line says, or a notice screen when it has
    /// several lines, so the rows stay in sight; taken once.
    said: Option<ErrorView>,
}

impl Harnesses {
    pub(crate) fn new() -> Self {
        Self {
            table: Table::panel("No harnesses."),
            listing: None,
            mode: ScreenMode::Normal,
            warnings: Warnings::default(),
            said: None,
        }
    }

    /// Shows the listing's rows with the columns of `mode`.
    fn show_rows(&mut self) {
        let Some(listing) = &self.listing else {
            return;
        };
        let mut rows: Rows = Vec::new();
        let mut tones = Vec::new();
        let mut kept_starts = Vec::new();
        for row in &listing.shown {
            let (cells, tone, kept) = row_cells(row, &listing.shown, self.mode, &listing.platform);
            tones.push(row_tones(cells.len(), tone));
            rows.push(cells);
            kept_starts.push(kept);
        }
        self.table.set_cells_toned(rows, tones);
        self.table.set_kept_starts(kept_starts);
    }

    fn selected(&self) -> Option<&Entry> {
        let listing = self.listing.as_ref()?;
        self.table
            .selected()
            .and_then(|index| listing.items.get(index))
    }

    /// What `D` does for `kind`: nothing when the default's target already is one of `kind`,
    /// else the save screen of `config target use`, after a picker when `kind` has several
    /// targets, and with a new target when it has none.
    fn make_default(&self, kind: HarnessKind) -> Action {
        let Some(listing) = &self.listing else {
            return Action::None;
        };
        if listing.default == Some(kind) {
            return Action::None;
        }
        let mine: Vec<String> = listing
            .targets
            .iter()
            .filter(|(_, harness)| *harness == kind)
            .map(|(name, _)| name.clone())
            .collect();
        let title = format!("Default target of {kind}");
        match mine.as_slice() {
            [] => {
                let Some((_, name)) = listing.proposed.iter().find(|(of, _)| *of == kind) else {
                    return Action::None;
                };
                let name = name.clone();
                Action::Push(Box::new(SaveScreen::new(title, move || {
                    vec![
                        ConfigChange::TargetSet(TargetSetRequest {
                            name: name.clone(),
                            harness: Some(kind),
                            ..TargetSetRequest::default()
                        }),
                        use_target(&name),
                    ]
                })))
            }
            [name] => {
                let name = name.clone();
                Action::Push(Box::new(SaveScreen::new(title, move || {
                    vec![use_target(&name)]
                })))
            }
            _ => Action::Push(Box::new(FormScreen::new(
                title,
                Form::new(DefaultPicker { targets: mine }),
            ))),
        }
    }
}

/// `config target use NAME`, for every agent that follows the default.
fn use_target(name: &str) -> ConfigChange {
    ConfigChange::TargetUse(TargetUseRequest {
        name: name.to_owned(),
        agent: None,
    })
}

/// The picker of `D` for a harness with several targets.
struct DefaultPicker {
    targets: Vec<String>,
}

impl Kind for DefaultPicker {
    fn fields(&self, _answers: &Answers, _facts: &Facts, _created: &Created) -> Vec<Field> {
        let rows: Vec<String> = self.targets.iter().map(|name| cell(name)).collect();
        let mut field = list_field("target", "Default target".to_owned(), &rows);
        // Each row picks the target's own name, not its escaped cell.
        field.rows = self
            .targets
            .iter()
            .map(|name| crate::forms::Row::Pick(name.clone()))
            .collect();
        vec![field]
    }

    fn changes(&self, answers: &Answers) -> Vec<ConfigChange> {
        answers
            .picked("target")
            .map(use_target)
            .into_iter()
            .collect()
    }
}

impl Screen for Harnesses {
    fn title(&self) -> Naming {
        "Harnesses".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.table.keys();
        if self.table.typing() {
            return keys;
        }
        keys.extend(
            self.warnings
                .key_with("Shows what the harness listing warned about."),
        );
        keys.extend([
            KeyHint::new("i", "install the newest", "Install the newest release", "Installs the newest stable release of the harness."),
            KeyHint::new("I", "install a version", "Install a version", "Asks for an exact version and installs it."),
            KeyHint::new("D", "make the default", "Make this harness the default", "Sets defaults.target to a target of this harness, creating one when the file has none."),
        ]);
        if let Some(installed) = self.selected().and_then(|item| item.installed.as_ref()) {
            keys.extend([
                KeyHint::new(
                    "u",
                    "use",
                    "Pin this installation",
                    "Makes every run of this harness use the selected installation.",
                ),
                KeyHint::new(
                    "U",
                    "stop pinning",
                    "Remove the pin",
                    "Lets runs choose the installation again.",
                ),
            ]);
            if installed.source == InstallationSource::Managed {
                keys.push(KeyHint::new(
                    "x",
                    "remove",
                    "Remove this installation",
                    "Removes the managed installation; its pin stays.",
                ));
            }
        }
        keys
    }

    fn command(&self, key: &str) -> Option<Vec<String>> {
        let item = self.selected()?;
        let kind = item.kind;
        let installed = item.installed.as_ref();
        let words: Vec<String> = match key {
            "i" => vec!["install".to_owned(), kind.to_string()],
            "I" => vec!["install".to_owned(), format!("{kind}@VERSION")],
            "u" => match pin_of(kind, installed?)? {
                UseRequest::Version { version, .. } => {
                    vec!["use".to_owned(), format!("{kind}@{}", version.as_str())]
                }
                UseRequest::Path { path, .. } => vec![
                    "use".to_owned(),
                    kind.to_string(),
                    "--path".to_owned(),
                    path.display().to_string(),
                ],
            },
            "U" => vec!["unuse".to_owned(), kind.to_string()],
            "x" => {
                let installed = installed?;
                let version = installed.version.as_deref()?;
                let mut words = vec!["remove".to_owned(), format!("{kind}@{version}")];
                if let Some(platform) = &installed.platform {
                    words.extend(["--platform".to_owned(), platform.clone()]);
                }
                words
            }
            _ => return None,
        };
        Some(std::iter::once("harness".to_owned()).chain(words).collect())
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.table.draw(frame, area, styles);
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        self.table.click(column, row)
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.table.handle(key) {
            return Action::None;
        }
        if let Some(screen) = self.warnings.opened(key) {
            return Action::Push(screen);
        }
        let Some(item) = self.selected().cloned() else {
            return Action::None;
        };
        let kind = item.kind;
        match (key.code, &item.installed) {
            (KeyCode::Char('i'), _) => Action::Run(install_job(kind, None)),
            (KeyCode::Char('I'), _) => Action::Push(Box::new(VersionScreen::new(kind))),
            (KeyCode::Char('D'), _) => self.make_default(kind),
            (KeyCode::Char('u'), Some(installed)) => match pin_of(kind, installed) {
                Some(pin) => Action::Push(Box::new(SaveScreen::new(
                    format!("Pin {kind}"),
                    move || vec![ConfigChange::HarnessUse(pin.clone())],
                ))),
                None => Action::None,
            },
            (KeyCode::Char('U'), Some(_)) => Action::Push(Box::new(SaveScreen::new(
                format!("Remove the pin of {kind}"),
                move || vec![ConfigChange::HarnessUnuse(kind)],
            ))),
            (KeyCode::Char('x'), Some(installed))
                if installed.source == InstallationSource::Managed =>
            {
                let Some(version) = installed
                    .version
                    .as_deref()
                    .and_then(|version| release_version(version).ok())
                else {
                    return Action::None;
                };
                // Another platform's installation is removed as `harness remove --platform`
                // removes it, never this machine's of the same version.
                let platform = match installed.platform.as_deref().map(Platform::from_str) {
                    None => None,
                    Some(Ok(platform)) => Some(platform),
                    Some(Err(_)) => return Action::None,
                };
                let shown = platform_suffix(installed.platform.as_deref());
                Action::Push(Box::new(ConfirmScreen::new(
                    "Remove".to_owned(),
                    format!("Remove {kind} {}{shown}?", cell(version.as_str())),
                    Box::new(move || remove_job(kind, version.clone(), platform)),
                )))
            }
            _ => Action::None,
        }
    }

    fn paste(&mut self, text: &str) {
        self.table.paste(text);
    }

    fn loaded(&mut self, output: JobOutput) {
        let output = match take_output::<Changed>(output) {
            Ok(changed) => {
                self.said = Some(match changed.0 {
                    Ok(notice) => ErrorView::notice(&notice),
                    Err(error) => error_view(&error),
                });
                return;
            }
            Err(output) => output,
        };
        match value::<Listing>(output) {
            Ok(listing) => {
                self.warnings.set(listing.warnings.clone());
                self.listing = Some(listing);
                self.show_rows();
            }
            Err(lines) => self.table.set_failed(lines),
        }
    }

    fn reload(&self) -> Option<Job> {
        Some(Job::new(|cx| async move { listing(&cx).await }))
    }

    fn said(&mut self) -> Option<ErrorView> {
        self.said.take().or_else(|| self.warnings.said())
    }

    fn typing(&self) -> bool {
        self.table.typing()
    }

    fn item(&self) -> Option<Item> {
        if let Some(error) = error_item(&self.table) {
            return Some(error);
        }
        let listing = self.listing.as_ref()?;
        let index = self.table.selected()?;
        listing.shown.get(index).cloned().map(Item::Harness)
    }

    fn copied(&self) -> Option<String> {
        let row = self.listing.as_ref()?.shown.get(self.table.selected()?)?;
        let version = row
            .installed
            .as_ref()
            .and_then(|entry| entry.version.as_deref());
        Some(match version {
            Some(version) => format!("{}@{}", row.kind, cell(version)),
            None => row.kind.to_string(),
        })
    }

    fn select_item(&mut self, id: &ItemId) -> bool {
        let ItemId::Harness(kind, path) = id else {
            return false;
        };
        let Some(index) = self.listing.as_ref().and_then(|listing| {
            listing
                .shown
                .iter()
                .position(|row| row.kind == *kind && row.path() == path.as_deref())
        }) else {
            return false;
        };
        self.table.select(index);
        true
    }

    fn position(&self) -> Option<(usize, usize)> {
        self.table.position()
    }

    fn rows(&self) -> usize {
        self.table.rows()
    }

    fn filter(&self) -> Option<&Typed> {
        self.table.filter()
    }

    fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
        // A load's error stays in place of the rows it replaced.
        if !self.table.failed() {
            self.show_rows();
        }
    }

    fn known(&self, known: &mut Known) {
        if let Some(listing) = &self.listing {
            known.harnesses.clone_from(&listing.shown);
        }
    }
}

/// A harness's `Details` tab: its installation's fields from `harness list`, in words of the
/// console's own, whether it is the harness of `defaults.target`, then under `Used by` each target
/// of that harness with the agents that use it, which Enter opens, from the Harnesses tab's own
/// load, so it reads nothing itself.
pub(crate) struct HarnessDetails {
    row: HarnessRow,
    table: Table,
    /// What each row names, which Enter opens; `None` for a field.
    links: Vec<Option<Open>>,
}

impl HarnessDetails {
    pub(crate) fn new(row: HarnessRow) -> Self {
        let mut details = Self {
            row,
            table: Table::new(&[], "No harness."),
            links: Vec::new(),
        };
        details.show();
        details
    }

    fn show(&mut self) {
        let row = &self.row;
        let mut rows: Rows = Vec::new();
        let mut tones = Vec::new();
        let mut links = Vec::new();
        let mut field = |label: &str, value: String, tone: Tone, link: Option<Open>| {
            rows.push(vec![label.to_owned(), value]);
            tones.push(tone);
            links.push(link);
        };
        match &row.installed {
            Some(entry) => {
                field("Version", version_text(Some(entry)), Tone::Plain, None);
                if let Some(platform) = &entry.platform {
                    field("Platform", cell(platform), Tone::Plain, None);
                }
                field(
                    "Source",
                    source_name(entry.source).to_owned(),
                    Tone::Plain,
                    None,
                );
                field("Path", cell(&entry.path), Tone::Plain, None);
                let (support, tone) = support_text(entry);
                field("Support", support, tone, None);
                let in_use = match entry.in_use {
                    InUse::Yes => "yes",
                    InUse::Pinned => "yes (pinned)",
                    InUse::No => "no",
                };
                field("In use", in_use.to_owned(), Tone::Plain, None);
            }
            None => field("Version", version_text(None), Tone::Waiting, None),
        }
        if row.default {
            field(
                "Default",
                "the harness of defaults.target".to_owned(),
                Tone::Plain,
                None,
            );
        }
        let empty = if row.users.is_empty() { "-" } else { "" };
        field("Used by", empty.to_owned(), Tone::Plain, None);
        let spanning = rows.len();
        for (cells, link, tone) in used_by_rows(&row.users, None) {
            rows.push(cells);
            tones.push(tone);
            links.push(link);
        }
        let underlined = links.iter().map(Option::is_some).collect();
        self.links = links;
        self.table.set_rows_spanning(rows, spanning);
        self.table.set_tones(tones);
        self.table.set_links(underlined);
    }
}

/// An installation's version, `unknown` when it cannot be read, or `not installed`.
fn version_text(entry: Option<&HarnessEntry>) -> String {
    match entry {
        Some(entry) => entry
            .version
            .as_deref()
            .map_or_else(|| "unknown".to_owned(), cell),
        None => "not installed".to_owned(),
    }
}

/// A row's cells in `mode`, escaped, its state's tone, and the columns of its first cell that are
/// the harness's name and a space. The first cell is the harness, ` *` after it on the row a run
/// of `defaults.target` uses, then another platform's name in the normal and the half mode, and
/// in the normal mode what tells the row from the others of its harness and platform ([`mark`]).
/// The half and the full mode add the version and the source, and the full mode the platform,
/// `platform` for this machine's installations, between them. The last cell is the state.
fn row_cells(
    row: &HarnessRow,
    rows: &[HarnessRow],
    mode: ScreenMode,
    platform: &str,
) -> (Vec<String>, Tone, usize) {
    let entry = row.installed.as_ref();
    let star = if row.marked { " *" } else { "" };
    let mut first = vec![format!("{}{star}", row.kind)];
    let kept = crate::text::width(&first[0]) + 1;
    // The full mode's Platform column names another platform's installation, unless this
    // machine's platform has the same name, such as a guest's build on a Linux ARM64 host.
    if let Some(other) = row.platform()
        && (mode != ScreenMode::Full || other == platform)
    {
        first.push(cell(other));
    }
    if mode == ScreenMode::Normal {
        first.extend(mark(row, rows));
    }
    let mut cells = vec![first.join(" ")];
    if mode != ScreenMode::Normal {
        // `unknown` for an installation whose version cannot be read, as `harness list` says.
        cells.push(entry.map_or_else(String::new, |entry| version_text(Some(entry))));
    }
    if mode == ScreenMode::Full {
        cells.push(entry.map_or_else(String::new, |entry| {
            entry
                .platform
                .as_deref()
                .map_or_else(|| platform.to_owned(), cell)
        }));
    }
    if mode != ScreenMode::Normal {
        cells.push(entry.map_or_else(String::new, |entry| source_name(entry.source).to_owned()));
    }
    let (state, tone) = match entry {
        None => ("not installed", Tone::Waiting),
        Some(entry) => match entry.in_use {
            InUse::Yes => ("in use", Tone::Ready),
            InUse::Pinned => ("pinned", Tone::Ready),
            InUse::No if !entry.support.supported => ("not supported", Tone::Failed),
            InUse::No => ("", Tone::Plain),
        },
    };
    cells.push(state.to_owned());
    (cells, tone, kept)
}

/// What tells the installation of `row` from the others of its harness and its platform among
/// `rows`: its source when another of them has another source, its version when another has the
/// same source, both when both hold, and nothing for the only one.
fn mark(row: &HarnessRow, rows: &[HarnessRow]) -> Vec<String> {
    let Some(entry) = row.installed.as_ref() else {
        return Vec::new();
    };
    // The row's own installation is one of `same`.
    let (same, other): (Vec<InstallationSource>, Vec<InstallationSource>) = rows
        .iter()
        .filter(|other| other.kind == row.kind)
        .filter_map(|other| other.installed.as_ref())
        .filter(|other| other.platform == entry.platform)
        .map(|other| other.source)
        .partition(|&source| source == entry.source);
    let mut mark = Vec::new();
    if !other.is_empty() {
        mark.push(source_name(entry.source).to_owned());
    }
    if same.len() > 1 {
        mark.push(version_text(Some(entry)));
    }
    mark
}

/// ` (PLATFORM)` after the version of another platform's installation, as `harness install`
/// names it; nothing for this machine's.
fn platform_suffix(platform: Option<&str>) -> String {
    platform.map_or_else(String::new, |platform| format!(" ({})", cell(platform)))
}

/// Whether this Pandra supports an installation, in words, as a state: `supported`, or what
/// Pandra lacks for it.
fn support_text(entry: &HarnessEntry) -> (String, Tone) {
    let why = match (entry.support.reason, &entry.support.needs) {
        (None, _) => return ("supported".to_owned(), Tone::Ready),
        (Some(SupportReason::TooOld), Some(needs)) => format!(" (needs {})", cell(needs)),
        (Some(SupportReason::TooOld), None) => " (too old)".to_owned(),
        (Some(SupportReason::KnownBroken), _) => " (known broken)".to_owned(),
        (Some(SupportReason::VersionUnknown), _) => " (version unknown)".to_owned(),
    };
    (format!("not supported{why}"), Tone::Failed)
}

impl Screen for HarnessDetails {
    fn title(&self) -> Naming {
        self.row.kind.to_string().into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        self.table.keys()
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.table.draw(frame, area, styles);
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        self.table.click(column, row)
    }

    fn copied(&self) -> Option<String> {
        let link = self
            .table
            .selected()
            .and_then(|index| self.links.get(index));
        match link {
            Some(Some(open)) => open.name(),
            _ => self.table.selected_value(),
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if key.code != KeyCode::Char('/') && self.table.handle(key) {
            return Action::None;
        }
        let link = self
            .table
            .selected()
            .and_then(|index| self.links.get(index).cloned().flatten());
        match (key.code, link) {
            (KeyCode::Enter, Some(open)) => Action::Open(open),
            _ => Action::Unhandled,
        }
    }

    fn loaded(&mut self, _output: JobOutput) {}

    fn reload(&self) -> Option<Job> {
        None
    }

    fn refreshed(&mut self, item: &Item) -> bool {
        if let Item::Harness(row) = item
            && *row != self.row
        {
            self.row = row.clone();
            self.show();
        }
        false
    }
}

/// Reads the list: `harness list`, a row for each harness it lists nothing of, and the targets.
async fn listing(cx: &pandra_ops::Context) -> Result<Listing, OpError> {
    let document = harness_ls(cx).await?;
    let listed = config_target_ls(cx).await?;
    // Each target of a harness with the agents that use it, as a part's `Used by` lists them.
    let lists = read_lists(cx).await?;
    // Escaped by the operations.
    let warnings = document
        .warnings
        .iter()
        .chain(&listed.warnings)
        .chain(&lists.warnings)
        .map(warning_view)
        .collect();
    let targets: Vec<(String, HarnessKind, bool)> = listed
        .targets
        .into_iter()
        .map(|listed| (listed.target.name, listed.target.harness, listed.default))
        .collect();
    let default = targets
        .iter()
        .find(|(_, _, default)| *default)
        .map(|(_, harness, _)| *harness);
    let used_by = |kind: HarnessKind| users_of(&PartRef::Harness(kind), &lists);
    let mut items = Vec::new();
    let mut shown = Vec::new();
    let mut proposed = Vec::new();
    // Each harness's installations, then its `not installed` row when this machine has none, so
    // a harness whose only build is another platform's, such as the VM guest's, can be
    // installed here.
    for kind in adapter_names()
        .into_iter()
        .filter_map(|name| HarnessKind::from_str(name).ok())
    {
        proposed.push((kind, proposed_target_name(cx, kind)?));
        let is_default = default == Some(kind);
        let users: Arc<[_]> = used_by(kind).into();
        let mut here = false;
        for entry in document
            .harnesses
            .iter()
            .filter(|entry| entry.harness == kind)
        {
            here |= entry.platform.is_none();
            shown.push(HarnessRow {
                kind,
                installed: Some(entry.clone()),
                users: Arc::clone(&users),
                default: is_default,
                marked: is_default && entry.platform.is_none() && entry.in_use != InUse::No,
            });
            items.push(Entry {
                kind,
                installed: Some(Installed {
                    version: entry.version.clone(),
                    source: entry.source,
                    path: entry.path.clone(),
                    platform: entry.platform.clone(),
                }),
            });
        }
        if !here {
            shown.push(HarnessRow {
                kind,
                installed: None,
                users,
                default: is_default,
                marked: is_default,
            });
            items.push(Entry {
                kind,
                installed: None,
            });
        }
    }
    Ok(Listing {
        items,
        targets: targets
            .into_iter()
            .map(|(name, harness, _)| (name, harness))
            .collect(),
        default,
        proposed,
        warnings,
        shown,
        platform: Platform::detect(Path::new("/")).map_or_else(
            || "unknown".to_owned(),
            |platform| platform.label().to_owned(),
        ),
    })
}

/// What `u` pins of an installation, as `pandra harness use` pins it: a managed version, or the
/// program's path.
fn pin_of(kind: HarnessKind, installed: &Installed) -> Option<UseRequest> {
    // Runs on this machine never use another platform's installation, so it is not pinned.
    if installed.platform.is_some() {
        return None;
    }
    Some(match installed.source {
        InstallationSource::Managed => UseRequest::Version {
            harness: kind,
            version: release_version(installed.version.as_deref()?).ok()?,
        },
        InstallationSource::SearchPath | InstallationSource::PinnedPath => UseRequest::Path {
            harness: kind,
            path: PathBuf::from(&installed.path),
        },
    })
}

/// The job of `i` and `I`: `harness install` of `kind`, at `version` or its newest.
fn install_job(kind: HarnessKind, version: Option<ReleaseVersion>) -> Job {
    Job::new(move |cx| async move {
        let installed = harness_install(
            &cx,
            &InstallRequest {
                targets: vec![HarnessTarget { kind, version }],
                platform: None,
            },
        )
        .await;
        Ok(Changed(installed.map(|document| installed_text(&document))))
    })
    .failing::<Changed>()
    .titled(format!("Install {kind}"))
}

/// What `harness install` says of what it installed.
fn installed_text(document: &HarnessInstallDocument) -> String {
    let installed = document.installed.iter().map(|installed| {
        format!(
            "Installed {} {}",
            installed.harness,
            cell(&installed.version)
        )
    });
    with_warnings(installed.collect(), &document.warnings)
}

/// `lines`, then each of `warnings` with its steps, as one notice.
fn with_warnings(lines: Vec<String>, warnings: &[Issue]) -> String {
    lines
        .into_iter()
        .chain(
            warnings
                .iter()
                .flat_map(|warning| warning_view(warning).lines()),
        )
        .collect::<Vec<_>>()
        .join("\n")
}

fn remove_job(kind: HarnessKind, version: ReleaseVersion, platform: Option<Platform>) -> Job {
    Job::new(move |cx| async move {
        let removed = harness_rm(&cx, kind, &version, platform).await;
        let shown = platform_suffix(platform.and_then(Platform::name));
        Ok(Changed(removed.map(|document| {
            with_warnings(
                vec![format!("Removed {kind} {}{shown}", cell(version.as_str()))],
                &document.warnings,
            )
        })))
    })
}

/// `I`: a version of a harness, refused in place unless it is exact, then installed.
struct VersionScreen {
    kind: HarnessKind,
    questions: QuestionBox,
    running: bool,
    problem: Option<ErrorView>,
    finished: Option<String>,
}

impl VersionScreen {
    fn new(kind: HarnessKind) -> Self {
        Self {
            kind,
            questions: version_question(kind),
            running: false,
            problem: None,
            finished: None,
        }
    }
}

/// The question of `I`, which refuses a version that is not exact.
fn version_question(kind: HarnessKind) -> QuestionBox {
    let mut questions = QuestionBox::default();
    questions.ask(QuestionView::new(
        Asked::Question(Question::Text {
            message: format!("Version of {kind} to install"),
            default: None,
            initial: String::new(),
            check: TextCheck::ReleaseVersion,
        }),
        Escape::Cancels,
    ));
    questions
}

impl Screen for VersionScreen {
    fn title(&self) -> Naming {
        format!("Install {}", self.kind).into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        self.questions.current().map_or_default(QuestionView::keys)
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        with_lines_above(frame, area, self.problem.as_ref(), styles, |frame, rest| {
            self.questions.draw(frame, rest, styles);
        });
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        crate::list::lines_above_height(self.problem.as_ref(), width, styles)
            + self.questions.height(width, styles)
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.running {
            return Action::None;
        }
        match self.questions.handle(key) {
            None => Action::None,
            Some(Reply::Answer(Answer::Text(text))) => {
                let Ok(version) = release_version(&text) else {
                    return Action::None;
                };
                self.running = true;
                self.problem = None;
                Action::Run(install_job(self.kind, Some(version)))
            }
            Some(_) => Action::Pop,
        }
    }

    fn paste(&mut self, text: &str) {
        self.questions.paste(text);
    }

    fn loaded(&mut self, output: JobOutput) {
        self.running = false;
        match changed(output) {
            Ok(notice) => self.finished = Some(notice),
            // The version is asked again, under the error.
            Err(lines) => {
                self.problem = Some(lines);
                self.questions = version_question(self.kind);
            }
        }
    }

    fn reload(&self) -> Option<Job> {
        None
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.finished.as_deref().map(ErrorView::notices)
    }

    fn not_started(&mut self) {
        self.running = false;
        self.questions = version_question(self.kind);
    }

    fn asking(&self) -> bool {
        !self.running
    }

    fn typing(&self) -> bool {
        true
    }
}
