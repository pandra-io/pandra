//! The Targets, MCP configurations, and Secrets sections: each lists its parts with the columns of
//! its `config ... list` command, and a part's screen shows its fields and the stored agents it
//! reaches. `n` creates a target or a secret, `x` removes a part through the save screen, `c`
//! checks a secret as `config secret check` does, and `U` on a part's field takes it back as
//! `config unset` does.

#[cfg(test)]
mod tests;

use pandra_ops::{
    ConfigChange, Force, NewTargetFor, OpError, TargetRemoveRequest, config_secret_check,
};
use pandra_protocol::{
    Effort, HarnessKind, InputSourceKind, ListedTarget, SecretCheckDocument, SecretName,
    ShownCredential,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;

use crate::forms::mcp::{Assign, McpEdit, key_segment};
use crate::forms::secret::SecretForm;
use crate::forms::shared::Sharing;
use crate::forms::target::{CredentialSecret, TargetEdit, TargetField};
use crate::forms::unset::{RowUnset, Taken, U_UNSET, said, unset};
use crate::forms::{Form, FormScreen};
use crate::item::{Item, ItemId, Known, Open};
use crate::jobs::{Job, JobOutput};
use crate::layout::ScreenMode;
use crate::list::{Rows, Table, Warnings, with_lines_above};
use crate::mouse::Click;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::common::{error_item, take_output};
use crate::screens::new_target::NewTargetScreen;
use crate::screens::save::SaveScreen;
use crate::style::{Styles, Tone, row_tones};
use crate::text::{ErrorView, Naming, cell, error_view, warning_view};
use crate::used_by::{DirectUser, Lists, PartRef, UserRef, reached_agents, read_lists, users_of};
use crate::widgets::typed::Typed;

/// The kind of part a section lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PartKind {
    Target,
    Mcp,
    Secret,
}

impl PartKind {
    fn title(self) -> &'static str {
        match self {
            PartKind::Target => "Targets",
            PartKind::Mcp => "MCP configurations",
            PartKind::Secret => "Secrets",
        }
    }

    /// What the part is called at the start of a title or a heading, such as `Target work`.
    fn heading(self) -> &'static str {
        match self {
            PartKind::Target => "Target",
            PartKind::Mcp => "MCP configuration",
            PartKind::Secret => "Secret",
        }
    }

    /// What the part is called inside a title, such as `Remove target work`.
    fn noun(self) -> &'static str {
        match self {
            PartKind::Target => "target",
            PartKind::Mcp => "MCP configuration",
            PartKind::Secret => "secret",
        }
    }

    fn empty(self) -> &'static str {
        match self {
            PartKind::Target => "No targets.",
            PartKind::Mcp => "No MCP configurations.",
            PartKind::Secret => "No secrets.",
        }
    }

    fn part(self, name: &str) -> PartRef {
        match self {
            PartKind::Target => PartRef::Target(name.to_owned()),
            PartKind::Mcp => PartRef::Mcp(name.to_owned()),
            PartKind::Secret => PartRef::Secret(name.to_owned()),
        }
    }

    /// Each part's name and its row in its panel in `mode`: a target with its harness, an MCP
    /// configuration by its name, and a secret with its store, with the columns the half and full
    /// modes add.
    fn rows(self, lists: &Lists, mode: ScreenMode) -> Vec<(String, Vec<String>)> {
        match self {
            // The target, its model in the half mode, its model and its credential's secret in
            // the full mode, then its harness; a value the target leaves unset is a blank cell.
            PartKind::Target => lists
                .targets
                .iter()
                .map(|listed| {
                    let target = &listed.target;
                    let mark = if listed.default { " *" } else { "" };
                    let mut row = vec![format!("{}{mark}", cell(&target.name))];
                    if mode != ScreenMode::Normal {
                        row.push(target.model.as_deref().map_or_default(cell));
                    }
                    if mode == ScreenMode::Full {
                        row.push(
                            target
                                .credential
                                .as_ref()
                                .map_or_default(|credential| cell(&credential.secret)),
                        );
                    }
                    row.push(target.harness.to_string());
                    (target.name.clone(), row)
                })
                .collect(),
            PartKind::Mcp => lists
                .mcp
                .iter()
                .map(|shown| (shown.name.clone(), vec![cell(&shown.name)]))
                .collect(),
            PartKind::Secret => lists
                .secrets
                .iter()
                .map(|listed| {
                    let secret = &listed.secret;
                    // Its reference in the half and full modes, before its store.
                    let mut row = vec![cell(&secret.name)];
                    if mode != ScreenMode::Normal {
                        row.push(cell(&secret.reference));
                    }
                    row.push(cell(&secret.store));
                    (secret.name.clone(), row)
                })
                .collect(),
        }
    }

    /// The fields of the part `name`; `None` when the file has no such part.
    fn fields(self, lists: &Lists, name: &str) -> Option<Vec<FieldRow>> {
        Some(match self {
            PartKind::Target => {
                let listed = lists
                    .targets
                    .iter()
                    .find(|listed| listed.target.name == name)?;
                target_fields(listed)
            }
            PartKind::Mcp => {
                let shown = lists.mcp.iter().find(|shown| shown.name == name)?;
                shown
                    .inputs
                    .iter()
                    .map(|input| {
                        let source = &input.source;
                        let secret = source.kind == InputSourceKind::Secret;
                        let secret_kind = secret;
                        let value = if secret {
                            format!(
                                "secret {}",
                                cell(source.secret.as_deref().unwrap_or_default())
                            )
                        } else {
                            format!("\"{}\"", cell(source.value.as_deref().unwrap_or_default()))
                        };
                        let edit = Edit::Mcp {
                            input: input.name.clone(),
                            secret,
                            current: if secret {
                                source.secret.clone()
                            } else {
                                source.value.clone()
                            },
                            format: source.format.clone(),
                        };
                        // A secret's row links to the secret, and Space changes which it is.
                        let link = match source.secret.as_deref() {
                            Some(secret) if secret_kind => RowLink::Part {
                                open: secret_open(secret),
                                edit: Some(edit),
                            },
                            _ => RowLink::Edit(edit),
                        };
                        FieldRow {
                            label: cell(&input.name),
                            value,
                            link,
                            unset: RowUnset::McpInput {
                                name: name.to_owned(),
                                input: input.name.clone(),
                            },
                        }
                    })
                    .collect()
            }
            PartKind::Secret => {
                let listed = lists
                    .secrets
                    .iter()
                    .find(|listed| listed.secret.name == name)?;
                let secret = &listed.secret;
                // Only the keychain item `pandra/NAME`, which a typed value is written to, is
                // replaced; a keychain source of another service or account is not that item.
                let edit = RowLink::Edit(Edit::Secret {
                    in_keychain: secret.store == "keychain"
                        && secret.reference == format!("pandra/{}", secret.name),
                });
                let override_set = if secret.override_set {
                    "set"
                } else {
                    "not set"
                };
                vec![
                    FieldRow::new("Store", cell(&secret.store), edit.clone()),
                    FieldRow::new("Reference", cell(&secret.reference), edit),
                    FieldRow::new("Override", override_set.to_owned(), RowLink::None),
                ]
            }
        })
    }

    /// The change that removes the part `name` with every key that names it.
    fn removal(self, name: &str) -> Option<ConfigChange> {
        Some(match self {
            PartKind::Target => ConfigChange::TargetRemove(TargetRemoveRequest {
                name: name.to_owned(),
                force: Force::Yes,
            }),
            PartKind::Mcp => ConfigChange::McpRemove(name.to_owned(), Force::Yes),
            PartKind::Secret => {
                ConfigChange::SecretRemove(SecretName::try_new(name).ok()?, Force::Yes)
            }
        })
    }
}

/// A field of a part's `Details`.
struct FieldRow {
    label: String,
    value: String,
    /// What Enter on it does.
    link: RowLink,
    /// What `U` on it takes back.
    unset: RowUnset,
}

impl FieldRow {
    /// A field that holds no key `U` takes back.
    fn new(label: &str, value: String, link: RowLink) -> Self {
        Self {
            label: label.to_owned(),
            value,
            link,
            unset: RowUnset::Nothing,
        }
    }
}

/// A target's setting on its `Details`: its value, or `HARNESS's default` when the target leaves
/// it to its harness.
fn chosen(value: Option<&str>, harness: HarnessKind) -> String {
    value.map_or_else(|| format!("{harness}'s default"), cell)
}

/// A target's fields: its harness and its credential's secret link to them, the others change in
/// a form, and `U` takes back each that the target sets but its harness.
fn target_fields(listed: &ListedTarget) -> Vec<FieldRow> {
    let target = &listed.target;
    let edit = |field, current: Option<String>| {
        RowLink::Edit(Edit::Target(field, current, target.harness))
    };
    // `U` takes `key` back while the target sets it.
    let unset = |key: String, set: bool| {
        if set {
            RowUnset::Target {
                name: target.name.clone(),
                key,
            }
        } else {
            RowUnset::Nothing
        }
    };
    let credential_edit = edit(
        TargetField::Credential,
        target
            .credential
            .as_ref()
            .map(|credential| credential.secret.clone()),
    );
    // A set credential links to its secret, and Space chooses another secret for it.
    let credential_link = match &target.credential {
        Some(credential) => RowLink::Part {
            open: secret_open(&credential.secret),
            edit: Some(Edit::CredentialSecret(credential.clone())),
        },
        None => credential_edit,
    };
    vec![
        FieldRow::new(
            "Harness",
            target.harness.to_string(),
            RowLink::Part {
                open: Open::Harness(target.harness),
                edit: Some(Edit::Target(
                    TargetField::Harness,
                    Some(target.harness.to_string()),
                    target.harness,
                )),
            },
        ),
        FieldRow {
            unset: unset("provider".to_owned(), target.provider.is_some()),
            ..FieldRow::new(
                "Provider",
                chosen(target.provider.as_deref(), target.harness),
                edit(TargetField::Provider, target.provider.clone()),
            )
        },
        FieldRow {
            unset: unset("model".to_owned(), target.model.is_some()),
            ..FieldRow::new(
                "Model",
                chosen(target.model.as_deref(), target.harness),
                edit(TargetField::Model, target.model.clone()),
            )
        },
        FieldRow {
            unset: unset("effort".to_owned(), target.effort.is_some()),
            ..FieldRow::new(
                "Effort",
                chosen(target.effort.map(Effort::as_str), target.harness),
                edit(
                    TargetField::Effort,
                    target.effort.map(|effort| effort.as_str().to_owned()),
                ),
            )
        },
        FieldRow {
            // The credential's variable alone, as `config unset` takes it back: a gateway's base
            // URL stays.
            unset: target
                .credential
                .as_ref()
                .map_or(RowUnset::Nothing, |credential| {
                    unset(format!("env.{}", key_segment(&credential.variable)), true)
                }),
            ..FieldRow::new(
                "Credential",
                target.credential.as_ref().map_or_else(
                    || format!("none: {}'s own login", target.harness),
                    |credential| {
                        format!(
                            "{} {}, secret {}",
                            cell(&credential.provider),
                            credential.login,
                            cell(&credential.secret)
                        )
                    },
                ),
                credential_link,
            )
        },
    ]
}

/// What opens the secret `name` in its own panel.
fn secret_open(name: &str) -> Open {
    Open::Part {
        kind: PartKind::Secret,
        name: name.to_owned(),
        opener: None,
    }
}

/// What Enter on a field of a part changes.
#[derive(Debug, Clone)]
enum Edit {
    /// A target's field, with its value now and the target's harness.
    Target(TargetField, Option<String>, HarnessKind),
    /// The secret of a target's set credential, its provider and login kept.
    CredentialSecret(ShownCredential),
    /// A secret's source, given anew, with whether its value is now its keychain item.
    Secret { in_keychain: bool },
    /// An MCP configuration's input, with its value now when it is not a secret.
    Mcp {
        input: String,
        secret: bool,
        /// The literal value, or the logical secret's name.
        current: Option<String>,
        /// The header template a secret is sent with.
        format: Option<String>,
    },
}

/// The agent whose screen opened a part's screen.
#[derive(Debug, Clone)]
pub(crate) struct Opener {
    /// The agent as commands name it.
    pub(crate) reference: String,
    /// Its identity.
    pub(crate) identity: String,
    /// The agent's server that uses the part, for an MCP configuration.
    pub(crate) server: Option<String>,
}

/// The job that reads the lists.
fn lists() -> Job {
    Job::new(|cx| async move { read_lists(&cx).await })
}

/// The result of `c` on a secret.
struct SecretChecked(Result<SecretCheckDocument, OpError>);

impl crate::jobs::Failure for SecretChecked {
    fn failure(&self) -> Option<&OpError> {
        self.0.as_ref().err()
    }
}

/// What `x` or `c` does on the part `name` of `kind`.
fn part_key(kind: PartKind, name: &str, key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Char('x') => {
            let name = name.to_owned();
            let title = format!("Remove {} {}", kind.noun(), cell(&name));
            Some(Action::Push(Box::new(SaveScreen::new(title, move || {
                kind.removal(&name).into_iter().collect()
            }))))
        }
        KeyCode::Char('c') if kind == PartKind::Secret => {
            let name = SecretName::try_new(name).ok()?;
            Some(Action::Run(
                Job::new(move |cx| async move {
                    Ok(SecretChecked(config_secret_check(&cx, name).await))
                })
                .failing::<SecretChecked>(),
            ))
        }
        _ => None,
    }
}

/// What says how a check of a secret ended, never with its value.
fn checked_lines(checked: SecretChecked) -> ErrorView {
    match checked_naming(checked) {
        Ok(resolved) => ErrorView::notice(resolved.as_str()),
        Err(error) => error,
    }
}

/// How a check of a secret ended: that it resolves, the secret's name marked to be cut first, or
/// its error.
fn checked_naming(checked: SecretChecked) -> Result<Naming, ErrorView> {
    match checked.0 {
        Ok(document) => {
            let from = document.shown.map_or_else(String::new, |shown| {
                format!(" ({} {})", cell(&shown.store), cell(&shown.reference))
            });
            Ok(Naming::new(
                "secret ",
                &cell(&document.secret),
                &format!(" resolves{from}"),
            ))
        }
        Err(error) => Err(error_view(&error)),
    }
}

/// The arguments of the command that `key` runs or matches on a part of `kind`, the part `name`
/// when one is selected: `n` names the part to create as `NAME`.
fn part_command(kind: PartKind, key: &str, name: Option<&str>) -> Option<Vec<String>> {
    let group = match kind {
        PartKind::Target => "target",
        PartKind::Mcp => "mcp",
        PartKind::Secret => "secret",
    };
    let (verb, name) = match key {
        "n" => ("set", "NAME"),
        "x" => ("remove", name?),
        "c" if kind == PartKind::Secret => ("check", name?),
        _ => return None,
    };
    Some(["config", group, verb, name].map(str::to_owned).to_vec())
}

/// The keys of a part, which its list and its screen take.
fn part_keys(kind: PartKind) -> Vec<KeyHint> {
    let mut keys = vec![KeyHint::new(
        "x",
        "remove",
        "Remove this part",
        "Removes it, and every key that names it, from the configuration.",
    )];
    if kind == PartKind::Secret {
        keys.push(KeyHint::new(
            "c",
            "check",
            "Check this secret",
            "Reads the value once and says whether it resolves, never showing it.",
        ));
    }
    keys
}

/// A section's list of parts.
pub(crate) struct PartsScreen {
    kind: PartKind,
    table: Table,
    names: Vec<String>,
    /// The lists of the last load, whose rows the screen mode's columns show.
    lists: Option<Lists>,
    mode: ScreenMode,
    /// How a check ended, said by the console in the bottom line or the error pop-up, since the
    /// panel is only as tall as its rows.
    checked: Option<Result<Naming, ErrorView>>,
    /// The warnings of the lists, such as a store record `agent list` left out.
    warnings: Warnings,
}

impl PartsScreen {
    pub(crate) fn new(kind: PartKind) -> Self {
        Self {
            kind,
            table: Table::panel(kind.empty()),
            names: Vec::new(),
            lists: None,
            mode: ScreenMode::Normal,
            checked: None,
            warnings: Warnings::default(),
        }
    }

    /// Shows the parts of the last load with the columns of `mode`.
    fn show_rows(&mut self) {
        let Some(lists) = &self.lists else {
            return;
        };
        let (names, rows): (Vec<String>, Rows) =
            self.kind.rows(lists, self.mode).into_iter().unzip();
        self.names = names;
        // The harness or the store at the right edge is dim too, since neither is a state.
        let tones = rows
            .iter()
            .map(|cells| row_tones(cells.len(), Tone::Dim))
            .collect();
        self.table.set_cells_toned(rows, tones);
        // A secret's reference, after its name in the half and full modes, keeps its end.
        if self.kind == PartKind::Secret {
            self.table.keep_ends(vec![1]);
        }
    }

    fn selected(&self) -> Option<&str> {
        self.table
            .selected()
            .and_then(|index| self.names.get(index))
            .map(String::as_str)
    }
}

impl Screen for PartsScreen {
    fn title(&self) -> Naming {
        self.kind.title().into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.table.keys();
        if !self.table.typing() {
            keys.push(KeyHint::new(
                "enter",
                "open",
                "Show this part's details",
                "Focuses the main pane on the part's fields and what uses it.",
            ));
            if self.kind != PartKind::Mcp {
                keys.push(KeyHint::new(
                    "n",
                    "new",
                    "Create a part",
                    "Asks for the fields of a new part, then shows what the save would write.",
                ));
            }
            keys.extend(self.warnings.key());
            keys.extend(part_keys(self.kind));
        }
        keys
    }

    fn command(&self, key: &str) -> Option<Vec<String>> {
        part_command(self.kind, key, self.selected())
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
        match key.code {
            KeyCode::Char('n') => match self.kind {
                PartKind::Target => {
                    Action::Push(Box::new(NewTargetScreen::new(NewTargetFor::Nothing)))
                }
                PartKind::Secret => Action::Push(Box::new(FormScreen::new(
                    "New secret",
                    Form::new(SecretForm::default()),
                ))),
                PartKind::Mcp => Action::None,
            },
            _ => self
                .selected()
                .and_then(|name| part_key(self.kind, name, key))
                .unwrap_or(Action::None),
        }
    }

    fn paste(&mut self, text: &str) {
        self.table.paste(text);
    }

    fn loaded(&mut self, output: JobOutput) {
        let output = match take_output::<SecretChecked>(output) {
            Ok(checked) => {
                self.checked = Some(checked_naming(checked));
                return;
            }
            Err(output) => output,
        };
        match take_output::<Lists>(output) {
            Ok(lists) => {
                // Escaped by the operations.
                self.warnings
                    .set(lists.warnings.iter().map(warning_view).collect());
                self.lists = Some(lists);
                self.show_rows();
            }
            Err(Err(error)) => self.table.set_failed(error_view(&error)),
            Err(Ok(_)) => {}
        }
    }

    fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
        // A load's error stays in place of the rows it replaced.
        if !self.table.failed() {
            self.show_rows();
        }
    }

    fn reload(&self) -> Option<Job> {
        Some(lists())
    }

    fn noticed(&mut self) -> Option<Naming> {
        self.checked.take_if(|checked| checked.is_ok())?.ok()
    }

    fn said(&mut self) -> Option<ErrorView> {
        self.checked
            .take_if(|checked| checked.is_err())
            .and_then(Result::err)
            .or_else(|| self.warnings.said())
    }

    fn typing(&self) -> bool {
        self.table.typing()
    }

    fn copied(&self) -> Option<String> {
        self.selected().map(cell)
    }

    fn item(&self) -> Option<Item> {
        if let Some(error) = error_item(&self.table) {
            return Some(error);
        }
        self.selected().map(|name| Item::Part {
            kind: self.kind,
            name: name.to_owned(),
        })
    }

    fn select_item(&mut self, id: &ItemId) -> bool {
        let ItemId::Part(kind, name) = id else {
            return false;
        };
        let Some(index) = self.names.iter().position(|each| each == name) else {
            return false;
        };
        if *kind != self.kind {
            return false;
        }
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

    fn known(&self, known: &mut Known) {
        if self.kind == PartKind::Target {
            known.targets.clone_from(&self.names);
        }
    }
}

/// What Enter on a row of a part's screen does.
#[derive(Debug, Clone)]
enum RowLink {
    /// A field that names no other part: Enter changes it.
    Edit(Edit),
    /// A row that names another part: Enter opens it, and `edit` is the field that chooses
    /// which part it names, when a form can change it.
    Part {
        open: Open,
        edit: Option<Edit>,
    },
    None,
}

/// The rows under `Used by` of `users`, drawn across the table's columns so that a long one never
/// moves the fields above: each user with the kind of part it names in a column of the rows' own,
/// the agents that reach the part through it under it, what Enter on each opens, a target or an
/// MCP configuration in its own panel, opened for `opener` as the part was, or the agent, the
/// variables' agent at its variables, and its tone. An agent that `agent list` does not list reads
/// `not installed` after its name, dim, and opens nothing, since no pane shows it.
pub(crate) fn used_by_rows(
    users: &[DirectUser],
    opener: Option<&Opener>,
) -> Vec<(Vec<String>, Option<Open>, Tone)> {
    let part = |kind, name: &str| {
        Some(Open::Part {
            kind,
            name: name.to_owned(),
            opener: opener.cloned(),
        })
    };
    let row = |label, name, open| (label, name, open, Tone::Plain);
    let mut rows = Vec::new();
    for direct in users {
        let agent = |label, name: String, identity: &str| {
            if direct.missing.iter().any(|missing| missing == identity) {
                (label, format!("{name} not installed"), None, Tone::Dim)
            } else {
                row(label, name, Some(Open::Identity(identity.to_owned())))
            }
        };
        rows.push(match &direct.user {
            UserRef::Target(name) => row("Target", cell(name), part(PartKind::Target, name)),
            UserRef::Mcp(name) => row("MCP configuration", cell(name), part(PartKind::Mcp, name)),
            UserRef::Variables(identity) => agent("Variables of", cell(identity), identity),
            UserRef::Agent(identity) => agent("Agent", cell(identity), identity),
            UserRef::Default => row("Default", String::new(), None),
        });
        for identity in &direct.agents {
            rows.push(agent("  Agent", cell(identity), identity));
        }
        // An agent that only follows `defaults.target` says so, wherever it is listed.
        for identity in &direct.followers {
            let name = format!("{} (default target)", cell(identity));
            rows.push(agent("  Agent", name, identity));
        }
    }
    let kinds = rows
        .iter()
        .map(|(label, ..)| crate::text::width(label))
        .max()
        .unwrap_or_default();
    rows.into_iter()
        .map(|(label, name, open, tone)| {
            let pad = " ".repeat(kinds - crate::text::width(label));
            // The name is a cell of its own, which a narrow pane cuts while the kind stays whole.
            let cells = if name.is_empty() {
                vec![label.to_owned()]
            } else {
                vec![format!("{label}{pad}"), name]
            };
            (cells, open, tone)
        })
        .collect()
}

/// A part's screen: its fields, then each part that uses it, with the agents it reaches.
pub(crate) struct PartScreen {
    kind: PartKind,
    name: String,
    /// The agent whose screen opened it, whose changes may be a copy.
    opener: Option<Opener>,
    table: Table,
    links: Vec<RowLink>,
    /// What `U` takes back on each row.
    unsets: Vec<RowUnset>,
    /// The identity of each stored agent the part reaches, once each.
    users: Vec<String>,
    /// The first agent's server that uses an MCP configuration, which a change for all assigns.
    first_user: Option<Assign>,
    status: Option<ErrorView>,
}

impl PartScreen {
    pub(crate) fn new(kind: PartKind, name: String, opener: Option<Opener>) -> Self {
        Self {
            kind,
            name,
            opener,
            table: Table::new(&[], "Loading..."),
            links: Vec::new(),
            unsets: Vec::new(),
            users: Vec::new(),
            first_user: None,
            status: None,
        }
    }

    /// Who shares the part, and the agent whose screen opened it.
    fn sharing(&self) -> Sharing {
        Sharing {
            agent: self
                .opener
                .as_ref()
                .map(|opener| (opener.reference.clone(), opener.identity.clone())),
            users: self.users.clone(),
        }
    }

    /// The agent's server whose MCP configuration a change of an input assigns and allows: the
    /// opening agent's, or else the first that uses it.
    fn assign(&self) -> Option<Assign> {
        match &self.opener {
            Some(Opener {
                reference,
                identity,
                server: Some(server),
            }) => Some(Assign {
                agent: reference.clone(),
                identity: identity.clone(),
                server: server.clone(),
            }),
            // An MCP configuration no agent uses is changed in the file alone.
            _ => self.first_user.clone(),
        }
    }

    /// The title of a form or a save of a field, as its heading, which the pop-up then leaves
    /// out, since its title says it.
    fn form_title(&self) -> String {
        format!("{} {}", self.kind.heading(), cell(&self.name))
    }

    /// What `U` takes back on the selected row; `None` where it holds no key.
    fn taken(&self) -> Option<Taken> {
        let selected = self.table.selected()?;
        Some(match self.unsets.get(selected)? {
            // A part's fields hold no agent's key.
            RowUnset::Nothing | RowUnset::Agent(_) | RowUnset::Elsewhere { .. } => return None,
            RowUnset::Target { name, key } => Taken::Target {
                name: name.clone(),
                key: key.clone(),
                sharing: self.sharing(),
            },
            RowUnset::McpInput { name, input } => Taken::McpInput(McpEdit {
                name: name.clone(),
                input: input.clone(),
                secret: false,
                current: None,
                format: None,
                assign: self.assign(),
                sharing: self.sharing(),
            }),
        })
    }

    /// The selected row's [`RowUnset`].
    fn selected_unset(&self) -> RowUnset {
        self.table
            .selected()
            .and_then(|index| self.unsets.get(index).cloned())
            .unwrap_or_default()
    }

    /// The form that makes `edit`.
    fn edit(&self, edit: Edit) -> Action {
        let sharing = self.sharing();
        let title = self.form_title();
        let form = match edit {
            Edit::Target(field, current, harness) => Form::new(TargetEdit {
                name: self.name.clone(),
                harness,
                field,
                current,
                sharing,
            }),
            Edit::CredentialSecret(credential) => Form::new(CredentialSecret {
                name: self.name.clone(),
                credential,
                sharing,
            }),
            Edit::Secret { in_keychain } => Form::new(SecretForm {
                existing: Some(self.name.clone()),
                in_keychain,
                proposed: None,
            }),
            Edit::Mcp {
                input,
                secret,
                current,
                format,
            } => Form::new(McpEdit {
                name: self.name.clone(),
                input,
                secret,
                current,
                format,
                assign: self.assign(),
                sharing,
            }),
        };
        Action::Push(Box::new(FormScreen::new(title, form)))
    }
}

impl Screen for PartScreen {
    fn title(&self) -> Naming {
        Naming::new(&format!("{} ", self.kind.noun()), &cell(&self.name), "")
    }

    fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.table.keys();
        keys.push(KeyHint::new(
            "enter",
            "change or open",
            "Change the field or open its part",
            "Changes the selected field in a pop-up, or opens the part a link names.",
        ));
        let link = self
            .table
            .selected()
            .and_then(|index| self.links.get(index));
        if matches!(link, Some(RowLink::Part { edit: Some(_), .. })) {
            keys.push(crate::screens::agent::SPACE_CHANGE);
        }
        keys.push(U_UNSET);
        keys.extend(part_keys(self.kind));
        keys
    }

    fn unavailable(&self) -> Vec<&'static str> {
        if self.taken().is_none() {
            vec![U_UNSET.key]
        } else {
            Vec::new()
        }
    }

    fn command(&self, key: &str) -> Option<Vec<String>> {
        if key == U_UNSET.key {
            return self.taken().map(|taken| taken.command());
        }
        part_command(self.kind, key, Some(&self.name))
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        with_lines_above(frame, area, self.status.as_ref(), styles, |frame, rest| {
            self.table.draw(frame, rest, styles);
        });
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
            Some(RowLink::Part { open, .. }) => open.name(),
            _ => self.table.selected_value(),
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.table.handle(key) {
            return Action::None;
        }
        self.status = None;
        let link = self
            .table
            .selected()
            .and_then(|index| self.links.get(index).cloned());
        // Space chooses which part a linked field names, in the form Enter opens on a field.
        if key.code == KeyCode::Char(' ') {
            return match link {
                Some(RowLink::Part {
                    edit: Some(edit), ..
                }) => self.edit(edit),
                _ => Action::None,
            };
        }
        if key.code == KeyCode::Enter {
            return match link {
                Some(RowLink::Part { open, .. }) => Action::Open(open),
                Some(RowLink::Edit(edit)) => self.edit(edit),
                Some(RowLink::None) | None => Action::None,
            };
        }
        if key.code == KeyCode::Char('U') {
            return match self.taken() {
                Some(taken) => unset(self.form_title(), taken),
                None => said(&self.selected_unset()).map_or(Action::None, Action::Say),
            };
        }
        part_key(self.kind, &self.name, key).unwrap_or(Action::Unhandled)
    }

    fn loaded(&mut self, output: JobOutput) {
        let output = match take_output::<SecretChecked>(output) {
            Ok(checked) => {
                self.status = Some(checked_lines(checked));
                return;
            }
            Err(output) => output,
        };
        let lists = match take_output::<Lists>(output) {
            Ok(lists) => lists,
            Err(Err(error)) => {
                self.table.set_failed(error_view(&error));
                return;
            }
            Err(Ok(_)) => return,
        };
        // Removed, by `x` or another command: its panel's next load drops its row.
        let Some(fields) = self.kind.fields(&lists, &self.name) else {
            return;
        };
        let users = users_of(&self.kind.part(&self.name), &lists);
        self.users = reached_agents(&users).into_iter().collect();
        // The package of an agent `agent list` does not list, or of a project whose directory is
        // gone, cannot be read, so such an agent's assignment is left as it is and the form
        // changes the file alone.
        self.first_user = lists
            .mcp
            .iter()
            .find(|shown| shown.name == self.name)
            .and_then(|shown| {
                shown
                    .used_by
                    .iter()
                    .filter_map(|user| user.rsplit_once(':'))
                    .find(|(agent, _)| crate::used_by::readable(&lists, agent))
            })
            .map(|(agent, server)| Assign {
                agent: agent.to_owned(),
                identity: agent.to_owned(),
                server: server.to_owned(),
            });
        let mut rows: Rows = Vec::new();
        let mut links = Vec::new();
        let mut unsets = Vec::new();
        for field in fields {
            rows.push(vec![field.label, field.value]);
            links.push(field.link);
            unsets.push(field.unset);
        }
        rows.push(vec![
            "Used by".to_owned(),
            if users.is_empty() { "-" } else { "" }.to_owned(),
        ]);
        let spanning = rows.len();
        links.push(RowLink::None);
        let mut tones = vec![Tone::Plain; rows.len()];
        for (cells, open, tone) in used_by_rows(&users, self.opener.as_ref()) {
            rows.push(cells);
            links.push(open.map_or(RowLink::None, |open| RowLink::Part { open, edit: None }));
            tones.push(tone);
        }
        let underlined = links
            .iter()
            .map(|link| matches!(link, RowLink::Part { .. }))
            .collect();
        self.links = links;
        // The `Used by` rows hold no key.
        unsets.resize(self.links.len(), RowUnset::Nothing);
        self.unsets = unsets;
        self.table.set_rows_spanning(rows, spanning);
        self.table.set_tones(tones);
        self.table.set_links(underlined);
    }

    fn reload(&self) -> Option<Job> {
        Some(lists())
    }

    fn typing(&self) -> bool {
        self.table.typing()
    }
}
