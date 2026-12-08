//! The Settings panel, whose one row sums up `[defaults]`, and its main pane's `Defaults` tab,
//! which shows each key of `[defaults]`, as lazygit's status panel names the repository in one row
//! and lazydocker's project panel shows its project in the main pane's tabs.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;

use pandra_ops::{Scope, config_show};
use pandra_package::Escaped;
use pandra_protocol::{AddedSource, Backend, ConfigShowDocument, PermissionMode, ValueOriginKind};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::forms::choice::ChoiceForm;
use crate::forms::defaults::{KeyText, NewVariable, Sources, toml_list};
use crate::forms::mcp::key_segment;
use crate::forms::picker::TargetPicker;
use crate::forms::unset::{NOTHING_TO_UNSET, Taken, U_UNSET, unset};
use crate::forms::{Form, FormScreen};
use crate::item::{Item, ItemId, Open};
use crate::jobs::{Job, JobOutput};
use crate::list::{Cut, Table, cut};
use crate::mouse::Click;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::agent::SPACE_CHANGE;
use crate::screens::common::take_output;
use crate::screens::parts::PartKind;
use crate::style::{Styles, Tone};
use crate::text::{ErrorView, Naming, cell, error_view};

/// The variables the `Defaults` tab lists, the first by name; `config show` shows the rest.
const SHOWN_VARIABLES: usize = 100;

/// The characters of a value the `Defaults` tab shows, counted as the file holds them, before any
/// is escaped; `y` copies the whole value.
const SHOWN_CHARACTERS: usize = 1_000;

/// A key's value as the file holds it, or its built-in value, and whether the file sets it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Setting<T> {
    pub(crate) value: T,
    pub(crate) set: bool,
}

impl<T> Setting<T> {
    /// The tone of its value: plain where the file sets it, dim where it is built in.
    fn tone(&self) -> Tone {
        if self.set { Tone::Plain } else { Tone::Dim }
    }
}

/// The keys of `[defaults]` as `config show` gives them, every value raw, never escaped.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Defaults {
    /// `defaults.target`, which has no built-in value.
    pub(crate) target: Option<String>,
    pub(crate) backend: Setting<String>,
    pub(crate) permission_mode: Setting<String>,
    /// The first [`SHOWN_VARIABLES`] variables of `[defaults.env]` by name, the order a run
    /// sets them in, and the only ones the tab shows.
    pub(crate) env: BTreeMap<String, String>,
    /// How many variables `[defaults.env]` sets, all of them.
    pub(crate) env_count: usize,
    pub(crate) hooks: Setting<bool>,
    pub(crate) instruction_sources: Setting<Vec<String>>,
    pub(crate) skill_sources: Setting<Vec<String>>,
    pub(crate) preload_skills: Setting<Vec<String>>,
}

impl Defaults {
    /// Counts a variable, and keeps it while it is among the first [`SHOWN_VARIABLES`] by name,
    /// whatever order the file lists them in.
    fn variable(&mut self, name: &str, value: Option<&str>) {
        self.env
            .insert(name.to_owned(), value.unwrap_or_default().to_owned());
        if self.env.len() > SHOWN_VARIABLES {
            self.env.pop_last();
        }
        self.env_count += 1;
    }
}

/// The keys of `[defaults]` in `document`: the values whose key's first segment is `defaults`,
/// an object value standing for its fields and `defaults.env`'s object for its variables.
pub(crate) fn defaults_of(document: &ConfigShowDocument) -> Defaults {
    // Each value by its path below `defaults`, the empty path standing for `defaults` itself,
    // which an inline table gives as one object.
    let mut values: Vec<_> = document
        .values
        .iter()
        .filter_map(|shown| {
            let path = match shown.key.strip_prefix("defaults")? {
                "" => "",
                rest => rest.strip_prefix('.')?,
            };
            let set = shown.origin.kind == ValueOriginKind::File;
            Some((path.to_owned(), &shown.value, set))
        })
        .collect();
    let mut defaults = Defaults::default();
    let mut at = 0;
    while let Some((path, value, set)) = values.get(at).cloned() {
        at += 1;
        let word = || Setting {
            value: value.as_str().unwrap_or_default().to_owned(),
            set,
        };
        let list = || Setting {
            value: value
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| item.as_str().unwrap_or_default().to_owned())
                .collect(),
            set,
        };
        let fields = |prefix: &str| -> Vec<_> {
            value
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, value)| (format!("{prefix}{key}"), value, set))
                .collect()
        };
        match path.as_str() {
            // An object's fields are read next, in their order.
            "" => drop(values.splice(at..at, fields(""))),
            "env" => drop(values.splice(at..at, fields("env."))),
            "target" => defaults.target = value.as_str().map(str::to_owned),
            "backend" => defaults.backend = word(),
            "permission-mode" => defaults.permission_mode = word(),
            "hooks" => {
                defaults.hooks = Setting {
                    value: value.as_bool().unwrap_or_default(),
                    set,
                };
            }
            "instruction-sources" => defaults.instruction_sources = list(),
            "skill-sources" => defaults.skill_sources = list(),
            "preload-skills" => defaults.preload_skills = list(),
            other => {
                // A variable name needs no quotes in a dotted key.
                if let Some(name) = other.strip_prefix("env.") {
                    defaults.variable(name, value.as_str());
                }
            }
        }
    }
    defaults
}

/// `count` of `noun`, such as `2 variables` or `1 more character`.
fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// The spans of the Settings panel's row: `target NAME · backend BACKEND`, then ` · N env` for
/// the variables when there are any, a value the file sets plain and the rest dim.
pub(crate) fn summary(defaults: &Defaults) -> Vec<(String, Tone)> {
    let target = match &defaults.target {
        Some(name) => (cell(name), Tone::Plain),
        None => ("none".to_owned(), Tone::Dim),
    };
    let mut spans = vec![
        ("target ".to_owned(), Tone::Dim),
        target,
        (" · backend ".to_owned(), Tone::Dim),
        (cell(&defaults.backend.value), defaults.backend.tone()),
    ];
    if defaults.env_count > 0 {
        spans.push((format!(" · {} env", defaults.env_count), Tone::Dim));
    }
    spans
}

/// The Settings panel: one row that sums up `[defaults]`.
pub(crate) struct SettingsPanel {
    /// The last load's keys, or its error; `None` until the first load arrives.
    loaded: Option<Result<Arc<Defaults>, ErrorView>>,
}

impl SettingsPanel {
    pub(crate) fn new() -> Self {
        Self { loaded: None }
    }
}

impl Screen for SettingsPanel {
    fn title(&self) -> Naming {
        "Settings".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        Vec::new()
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        let row = Rect { height: 1, ..area };
        if area.is_empty() {
            return;
        }
        let spans = match &self.loaded {
            None => vec![Span::styled("Loading...", styles.secondary)],
            Some(Err(_)) => vec![Span::styled("error", styles.tone(Tone::Failed))],
            Some(Ok(defaults)) => cut_spans(&summary(defaults), usize::from(area.width))
                .into_iter()
                .map(|(text, tone)| Span::styled(text, styles.tone(tone)))
                .collect(),
        };
        frame.render_widget(Line::from(spans), row);
        // Its one row is always the selected one.
        frame.buffer_mut().set_style(row, styles.selected);
    }

    fn click(&mut self, area: Rect, column: u16, row: u16) -> Click {
        let on_row = row == area.y && column >= area.x && column < area.right();
        if on_row && self.loaded.is_some() {
            Click::OnSelected
        } else {
            Click::Missed
        }
    }

    fn handle(&mut self, _key: KeyEvent) -> Action {
        // One row has nothing to move to or filter.
        Action::None
    }

    fn loaded(&mut self, output: JobOutput) {
        self.loaded = Some(match take_output::<Defaults>(output) {
            Ok(defaults) => Ok(Arc::new(defaults)),
            Err(Err(error)) => Err(error_view(&error)),
            Err(Ok(_)) => return,
        });
    }

    fn reload(&self) -> Option<Job> {
        Some(Job::new(|cx| async move {
            config_show(&cx)
                .await
                .map(|document| defaults_of(&document))
        }))
    }

    fn item(&self) -> Option<Item> {
        match self.loaded.as_ref()? {
            Ok(defaults) => Some(Item::Settings(Arc::clone(defaults))),
            Err(error) => Some(Item::Error {
                title: "error".to_owned(),
                error: error.clone(),
            }),
        }
    }

    fn select_item(&mut self, id: &ItemId) -> bool {
        *id == ItemId::Settings && matches!(self.loaded, Some(Ok(_)))
    }
}

/// `spans` cut at their end with `…` to `width` columns.
fn cut_spans(spans: &[(String, Tone)], width: usize) -> Vec<(String, Tone)> {
    let whole: String = spans.iter().map(|(text, _)| text.as_str()).collect();
    let cut = cut(&whole, width, Cut::KeepStart);
    if cut == whole {
        return spans.to_vec();
    }
    // The cut keeps a start of the text, then `…` in the tone of the span it cuts.
    let mut kept = cut.strip_suffix('…').unwrap_or(&cut);
    let mut out = Vec::new();
    for (text, tone) in spans {
        if kept.len() < text.len() {
            out.push((format!("{kept}…"), *tone));
            break;
        }
        out.push((text.clone(), *tone));
        kept = &kept[text.len()..];
    }
    out
}

/// A row of the `Defaults` tab, in the tab's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DefaultsRow {
    Target,
    Backend,
    PermissionMode,
    Env,
    /// A variable of `[defaults.env]`, by its name, one of the first [`SHOWN_VARIABLES`].
    Variable(String),
    /// The row that counts the variables the tab leaves out.
    MoreVariables(usize),
    Hooks,
    InstructionSources,
    SkillSources,
    PreloadSkills,
}

/// A row's value as the file holds it, raw, by how the row writes it.
enum Raw<'a> {
    /// A word, bare.
    Word(&'a str),
    /// `true` or `false`.
    Bool(bool),
    /// A variable's value, in quotes.
    Quoted(&'a str),
    /// A TOML list of strings.
    List(&'a [String]),
}

impl Raw<'_> {
    /// The value as the row writes it, escaped and cut after `budget` of its raw characters, and
    /// how many raw characters the cut left out.
    fn written(&self, budget: usize) -> (String, usize) {
        match self {
            // A word is never cut: the file's check keeps it to one of a few.
            Raw::Word(word) => (cell(word), 0),
            Raw::Bool(value) => (value.to_string(), 0),
            Raw::Quoted(text) => quoted(text, budget),
            Raw::List(items) => listed(items, budget),
        }
    }
}

/// `text` in quotes, escaped, cut after `budget` of its raw characters; returns the written text
/// and how many raw characters the cut left out.
fn quoted(text: &str, budget: usize) -> (String, usize) {
    let total = text.chars().count();
    let kept: String = text.chars().take(budget).collect();
    let written = format!("\"{}\"", Escaped(&kept));
    if total > budget {
        // A cut string is left open, so that it does not read as the whole value.
        (written[..written.len() - 1].to_owned(), total - budget)
    } else {
        (written, 0)
    }
}

/// `items` as a TOML list of strings, each escaped, the raw characters of its items counted in
/// order and cut after `budget`; returns the written text and how many raw characters the cut
/// left out.
fn listed(items: &[String], budget: usize) -> (String, usize) {
    let mut written = "[".to_owned();
    let mut left = budget;
    let mut out = 0;
    for (index, item) in items.iter().enumerate() {
        let count = item.chars().count();
        // The items after the cut, and those after a budget spent at an item's end, are left out.
        if out > 0 || (left == 0 && count > 0) {
            out += count;
            continue;
        }
        if index > 0 {
            written.push_str(", ");
        }
        let (text, cut) = quoted(item, left);
        written.push_str(&text);
        left = left.saturating_sub(count);
        out = cut;
    }
    if out == 0 {
        written.push(']');
    }
    (written, out)
}

/// A word setting's raw value.
fn word(setting: &Setting<String>) -> Setting<Raw<'_>> {
    Setting {
        value: Raw::Word(&setting.value),
        set: setting.set,
    }
}

/// A list setting's raw value.
fn list(setting: &Setting<Vec<String>>) -> Setting<Raw<'_>> {
    Setting {
        value: Raw::List(&setting.value),
        set: setting.set,
    }
}

impl DefaultsRow {
    /// The rows of `defaults`, in the tab's order.
    fn all(defaults: &Defaults) -> Vec<DefaultsRow> {
        let mut rows = vec![
            DefaultsRow::Target,
            DefaultsRow::Backend,
            DefaultsRow::PermissionMode,
            DefaultsRow::Env,
        ];
        rows.extend(
            defaults
                .env
                .keys()
                .map(|name| DefaultsRow::Variable(name.clone())),
        );
        let more = defaults.env_count.saturating_sub(defaults.env.len());
        if more > 0 {
            rows.push(DefaultsRow::MoreVariables(more));
        }
        rows.extend([
            DefaultsRow::Hooks,
            DefaultsRow::InstructionSources,
            DefaultsRow::SkillSources,
            DefaultsRow::PreloadSkills,
        ]);
        rows
    }

    /// Its label, escaped.
    fn label(&self) -> String {
        match self {
            DefaultsRow::Target => "target".to_owned(),
            DefaultsRow::Backend => "backend".to_owned(),
            DefaultsRow::PermissionMode => "permission-mode".to_owned(),
            DefaultsRow::Env => "env".to_owned(),
            DefaultsRow::Variable(name) => format!("  {}", cell(name)),
            DefaultsRow::MoreVariables(count) => format!("… {}", counted(*count, "more variable")),
            DefaultsRow::Hooks => "hooks".to_owned(),
            DefaultsRow::InstructionSources => "instruction-sources".to_owned(),
            DefaultsRow::SkillSources => "skill-sources".to_owned(),
            DefaultsRow::PreloadSkills => "preload-skills".to_owned(),
        }
    }

    /// The key of `[defaults]` it shows, as commands name it; `None` for the row that counts the
    /// variables left out.
    fn key(&self) -> Option<String> {
        match self {
            DefaultsRow::MoreVariables(_) => None,
            DefaultsRow::Variable(name) => Some(variable_key(name)),
            _ => Some(format!("defaults.{}", self.label())),
        }
    }

    /// Whether the file sets its key in `defaults`, read from the snapshot's flags alone, so that
    /// asking costs nothing however long the value is.
    fn set(&self, defaults: &Defaults) -> bool {
        match self {
            DefaultsRow::Env => defaults.env_count > 0,
            DefaultsRow::MoreVariables(_) => false,
            row => row.raw(defaults).is_some_and(|raw| raw.set),
        }
    }

    /// Its value in `defaults`, raw; `None` for a row that holds none: `env`'s count, a target
    /// that is not set, and the row that counts the variables left out.
    fn raw<'a>(&self, defaults: &'a Defaults) -> Option<Setting<Raw<'a>>> {
        Some(match self {
            DefaultsRow::Target => Setting {
                value: Raw::Word(defaults.target.as_deref()?),
                set: true,
            },
            DefaultsRow::Backend => word(&defaults.backend),
            DefaultsRow::PermissionMode => word(&defaults.permission_mode),
            DefaultsRow::Env | DefaultsRow::MoreVariables(_) => return None,
            DefaultsRow::Variable(name) => Setting {
                value: Raw::Quoted(defaults.env.get(name)?),
                set: true,
            },
            DefaultsRow::Hooks => Setting {
                value: Raw::Bool(defaults.hooks.value),
                set: defaults.hooks.set,
            },
            DefaultsRow::InstructionSources => list(&defaults.instruction_sources),
            DefaultsRow::SkillSources => list(&defaults.skill_sources),
            DefaultsRow::PreloadSkills => list(&defaults.preload_skills),
        })
    }

    /// What it shows of its value in `defaults`, cut at [`SHOWN_CHARACTERS`] and followed by what
    /// the cut leaves out, then ` (built-in)` where the file leaves it out; `None` for the row
    /// that counts the variables left out.
    fn shown(&self, defaults: &Defaults) -> Option<Setting<String>> {
        if let Some(raw) = self.raw(defaults) {
            let (text, out) = raw.value.written(SHOWN_CHARACTERS);
            let mut text = if out > 0 {
                format!("{text} … {}", counted(out, "more character"))
            } else {
                text
            };
            if !raw.set {
                text.push_str(" (built-in)");
            }
            return Some(Setting {
                value: text,
                set: raw.set,
            });
        }
        let (text, set) = match self {
            DefaultsRow::Target => ("none (Pandra picks the harness)".to_owned(), false),
            DefaultsRow::Env if defaults.env_count > 0 => {
                (counted(defaults.env_count, "variable"), true)
            }
            DefaultsRow::Env => ("none".to_owned(), false),
            _ => return None,
        };
        Some(Setting { value: text, set })
    }
}

/// The dotted key of the variable `name` of `[defaults.env]`.
fn variable_key(name: &str) -> String {
    format!("defaults.env.{}", key_segment(name))
}

/// Enter on a set target's row.
const ENTER_OPEN: KeyHint = KeyHint::new(
    "enter",
    "open",
    "Open the target",
    "Opens the target the row names in the Targets panel.",
);

/// Enter on `env`'s row.
const ENTER_ADD: KeyHint = KeyHint::new(
    "enter",
    "add",
    "Add a variable",
    "Asks a new variable's name, then its value, then shows what the save would write.",
);

/// Enter on a value's row.
const ENTER_CHANGE: KeyHint = KeyHint::new(
    "enter",
    "change",
    "Change this setting",
    "Opens the selected key's editor, then shows what the save would write.",
);

/// The `Defaults` tab: a row for each key of `[defaults]`, from the Settings panel's last read,
/// each value whole, a long one going on under its column.
pub(crate) struct DefaultsTab {
    defaults: Arc<Defaults>,
    rows: Vec<DefaultsRow>,
    table: Table,
}

impl DefaultsTab {
    pub(crate) fn new(defaults: Arc<Defaults>) -> Self {
        let mut tab = Self {
            defaults,
            rows: Vec::new(),
            table: Table::new(&[], ""),
        };
        tab.show();
        tab
    }

    /// Shows the rows of the snapshot it holds.
    fn show(&mut self) {
        self.rows = DefaultsRow::all(&self.defaults);
        let mut cells = Vec::new();
        let mut tones = Vec::new();
        let mut links = Vec::new();
        for row in &self.rows {
            let label = row.label();
            if let Some(shown) = row.shown(&self.defaults) {
                tones.push(shown.tone());
                cells.push(vec![label, shown.value]);
                links.push(*row == DefaultsRow::Target && self.defaults.target.is_some());
            } else {
                cells.push(vec![label]);
                tones.push(Tone::Plain);
                links.push(false);
            }
        }
        // The values' column: after the widest label that has a value, and two columns.
        let column = cells
            .iter()
            .filter(|row| row.len() > 1)
            .map(|row| crate::text::width(&row[0]))
            .max()
            .unwrap_or_default()
            + 2;
        self.table.wrapped_under(column);
        self.table.set_toned(cells, tones);
        self.table.set_links(links);
    }

    /// The selected row.
    fn selected(&self) -> Option<&DefaultsRow> {
        self.rows.get(self.table.selected()?)
    }

    /// The key `U` takes back on `row`: one the file sets.
    fn unset_key(&self, row: &DefaultsRow) -> Option<String> {
        row.key().filter(|_| row.set(&self.defaults))
    }

    /// What Enter opens on `row`: the target a set target's row names, and otherwise the row's
    /// editor, which starts from the value as the file holds it.
    fn open(&self, row: &DefaultsRow) -> Action {
        let defaults = &*self.defaults;
        let title = row.label().trim().to_owned();
        let Some(key) = row.key() else {
            return Action::None;
        };
        // The questions differ from the title, which the pop-up's border shows.
        let choice = |words: Vec<&'static str>, current: String, set: bool| ChoiceForm {
            scope: Scope::Root,
            key: key.clone(),
            question: "Value".to_owned(),
            words,
            current: Some(current),
            set,
        };
        let sources = |offered: &'static [AddedSource], current: &Setting<Vec<String>>| Sources {
            key: key.clone(),
            question: "Sources".to_owned(),
            offered,
            current: current.value.clone(),
            set: current.set,
        };
        let form = match row {
            DefaultsRow::Target => match &defaults.target {
                Some(name) => {
                    return Action::Open(Open::Part {
                        kind: PartKind::Target,
                        name: name.clone(),
                        opener: None,
                    });
                }
                None => return self.pick_target(),
            },
            DefaultsRow::Backend => Form::new(choice(
                Backend::ALL.map(Backend::as_str).to_vec(),
                defaults.backend.value.clone(),
                defaults.backend.set,
            )),
            DefaultsRow::PermissionMode => Form::new(choice(
                PermissionMode::ALL.map(PermissionMode::as_str).to_vec(),
                defaults.permission_mode.value.clone(),
                defaults.permission_mode.set,
            )),
            DefaultsRow::Hooks => Form::new(choice(
                vec!["true", "false"],
                defaults.hooks.value.to_string(),
                defaults.hooks.set,
            )),
            DefaultsRow::Env => Form::new(NewVariable),
            DefaultsRow::Variable(name) => Form::new(KeyText {
                key,
                question: "Value".to_owned(),
                current: defaults.env.get(name).cloned().unwrap_or_default(),
                set: true,
            }),
            DefaultsRow::MoreVariables(_) => return Action::None,
            DefaultsRow::InstructionSources => Form::new(sources(
                &AddedSource::INSTRUCTION,
                &defaults.instruction_sources,
            )),
            DefaultsRow::SkillSources => {
                Form::new(sources(&AddedSource::SKILL, &defaults.skill_sources))
            }
            DefaultsRow::PreloadSkills => Form::new(KeyText {
                key,
                question: "Value".to_owned(),
                current: toml_list(&defaults.preload_skills.value),
                set: defaults.preload_skills.set,
            }),
        };
        Action::Push(Box::new(FormScreen::new(title, form)))
    }

    /// The picker of `defaults.target`, titled so that its question, `Target`, does not repeat
    /// its title.
    fn pick_target(&self) -> Action {
        let picker = Form::new(TargetPicker {
            agent: None,
            current: self.defaults.target.clone(),
        });
        Action::Push(Box::new(FormScreen::new("Default target", picker)))
    }
}

impl Screen for DefaultsTab {
    fn title(&self) -> Naming {
        "Defaults".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.table.keys();
        match self.selected() {
            None | Some(DefaultsRow::MoreVariables(_)) => {}
            Some(DefaultsRow::Target) => {
                if self.defaults.target.is_some() {
                    keys.push(ENTER_OPEN);
                } else {
                    keys.push(ENTER_CHANGE);
                }
                keys.push(SPACE_CHANGE);
            }
            Some(DefaultsRow::Env) => keys.push(ENTER_ADD),
            Some(_) => keys.push(ENTER_CHANGE),
        }
        keys.push(U_UNSET);
        keys
    }

    fn unavailable(&self) -> Vec<&'static str> {
        match self.selected().and_then(|row| self.unset_key(row)) {
            Some(_) => Vec::new(),
            None => vec![U_UNSET.key],
        }
    }

    fn command(&self, key: &str) -> Option<Vec<String>> {
        let row = self.selected()?;
        let words = |words: &[&str]| Some(words.iter().map(|word| (*word).to_owned()).collect());
        let target_use = words(&["config", "target", "use", "NAME"]);
        match (key, row) {
            ("U", row) => Some(Taken::Root(self.unset_key(row)?).command()),
            ("space", DefaultsRow::Target) => target_use,
            ("enter", DefaultsRow::Target) if self.defaults.target.is_none() => target_use,
            ("enter", DefaultsRow::Target) => None,
            ("enter", DefaultsRow::Env) => words(&["config", "set", "defaults.env.NAME", "VALUE"]),
            ("enter", row) => Some(vec![
                "config".to_owned(),
                "set".to_owned(),
                row.key()?,
                "VALUE".to_owned(),
            ]),
            _ => None,
        }
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.table.draw(frame, area, styles);
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        self.table.click(column, row)
    }

    fn copied(&self) -> Option<String> {
        let raw = self.selected()?.raw(&self.defaults)?;
        Some(raw.value.written(usize::MAX).0)
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.table.handle(key) {
            return Action::None;
        }
        let Some(row) = self.selected().cloned() else {
            return Action::Unhandled;
        };
        match key.code {
            KeyCode::Enter => self.open(&row),
            KeyCode::Char(' ') if row == DefaultsRow::Target => self.pick_target(),
            KeyCode::Char('U') => match self.unset_key(&row) {
                Some(key) => unset(row.label().trim().to_owned(), Taken::Root(key)),
                None => Action::Say(NOTHING_TO_UNSET.to_owned()),
            },
            _ => Action::Unhandled,
        }
    }

    fn loaded(&mut self, _output: JobOutput) {}

    fn reload(&self) -> Option<Job> {
        None
    }

    fn refreshed(&mut self, item: &Item) -> bool {
        if let Item::Settings(defaults) = item
            && *defaults != self.defaults
        {
            self.defaults = Arc::clone(defaults);
            self.show();
        }
        false
    }
}
