//! The cases of a quest step: how its `next` and its `ask-user` are read from the quest file and
//! matched against a step's output.

use serde_json::{Number, Value};
use toml_edit::{Item, Value as TomlValue};

use super::{Spot, report_absent};
use crate::definition::{Field, TableAt, Walker};
use crate::guild::template::{FieldMissing, field_of};

/// The keys of a `when`: the step's output, as `${{ steps.<name>.output }}` names it.
const WHEN_KEYS: &[&str] = &["output"];

/// The keys of a case of `next`.
const CASE_KEYS: &[&str] = &["when", "to"];

/// The keys of a case of `ask-user`.
const ASK_CASE_KEYS: &[&str] = &["when"];

/// One case of a step's `next`.
#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    /// The fields to compare, each a path of property names under `output`, with its value, in
    /// file order; the nested tables of `when` are flattened into paths. A command step without
    /// `output-schema` has one field, the empty path, which is the whole output.
    pub when: Vec<(Vec<String>, Scalar)>,
    /// Where the quest goes when every field matches.
    pub to: Next,
}

/// One case of a step's `ask-user`, which stops the quest to ask the user when every field
/// matches.
#[derive(Debug, Clone, PartialEq)]
pub struct AskCase {
    /// The fields to compare, as [`Case::when`] holds them; `ask-user` is only on a step with
    /// `output-schema`, so never the empty path.
    pub when: Vec<(Vec<String>, Scalar)>,
}

/// Where a case of `next` sends the quest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// The quest ends, completed, with the step's output.
    End,
    /// The quest fails with `quest_failed_by_step`.
    Fail,
    /// The step at this index, a later one, runs next.
    Step(usize),
}

/// A value of a case of `next`, which equals only a JSON value of the same type.
#[derive(Debug, Clone, PartialEq)]
pub enum Scalar {
    /// A string.
    String(String),
    /// An integer.
    Integer(i64),
    /// A float.
    Float(f64),
    /// A boolean.
    Boolean(bool),
}

impl Case {
    /// Reports whether every field of `when` equals its value in `output`.
    ///
    /// # Errors
    ///
    /// Returns [`FieldMissing`] for the first field that `output` does not have, or that is a
    /// field of something that is not an object, even after a comparison that failed, so that a
    /// misspelled field never falls through.
    pub fn matches(&self, output: &Value) -> Result<bool, FieldMissing> {
        all_match(&self.when, output)
    }
}

impl AskCase {
    /// Reports whether every field of `when` equals its value in `output`, by the rules of
    /// [`Case::matches`].
    ///
    /// # Errors
    ///
    /// Returns [`FieldMissing`] as [`Case::matches`] does.
    pub fn matches(&self, output: &Value) -> Result<bool, FieldMissing> {
        all_match(&self.when, output)
    }
}

/// Reports whether every field of `when` equals its value in `output`; a field `output` lacks is
/// an error even after a comparison that failed.
fn all_match(when: &When, output: &Value) -> Result<bool, FieldMissing> {
    let mut all = true;
    for (path, expected) in when {
        all &= expected.equals(field_of(output, path)?);
    }
    Ok(all)
}

/// Reports whether a case of `cases`, tried in order, matches `output`, so the quest stops to ask
/// the user.
///
/// # Errors
///
/// Returns [`FieldMissing`] from the first case tried that names a field `output` lacks.
pub fn asks_user(cases: &[AskCase], output: &Value) -> Result<bool, FieldMissing> {
    for case in cases {
        if case.matches(output)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns where the first case of `cases` that matches `output` sends the quest, or `None` when
/// none does and the next step runs.
///
/// # Errors
///
/// Returns [`FieldMissing`] from the first case tried that names a field `output` lacks.
pub fn decide<'cases>(
    cases: &'cases [Case],
    output: &Value,
) -> Result<Option<&'cases Next>, FieldMissing> {
    for case in cases {
        if case.matches(output)? {
            return Ok(Some(&case.to));
        }
    }
    Ok(None)
}

impl Scalar {
    /// Reports whether `value` is of the same type and equal; numbers compare by exact value.
    fn equals(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::String(expected), Value::String(actual)) => expected == actual,
            (Self::Boolean(expected), Value::Bool(actual)) => expected == actual,
            (Self::Integer(expected), Value::Number(actual)) => {
                Exact::Integer(i128::from(*expected)) == Exact::of(actual)
            }
            (Self::Float(expected), Value::Number(actual)) => {
                Exact::Float(*expected) == Exact::of(actual)
            }
            _ => false,
        }
    }
}

/// A number with its exact value: integers through `i128`, so no comparison goes through `f64`.
#[derive(Clone, Copy)]
enum Exact {
    Integer(i128),
    Float(f64),
}

impl Exact {
    fn of(number: &Number) -> Self {
        number
            .as_i64()
            .map(i128::from)
            .or_else(|| number.as_u64().map(i128::from))
            .map_or_else(
                || Self::Float(number.as_f64().unwrap_or(f64::NAN)),
                Self::Integer,
            )
    }
}

impl PartialEq for Exact {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Integer(a), Self::Integer(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Integer(integer), Self::Float(float))
            | (Self::Float(float), Self::Integer(integer)) => integral(float) == Some(integer),
        }
    }
}

/// Returns the exact value of `float` when it is an integer smaller than 2^64 in magnitude, the
/// range of the JSON integers it is compared with.
fn integral(float: f64) -> Option<i128> {
    if float.fract() != 0.0 || float.abs() >= 2f64.powi(64) {
        return None;
    }
    // A float prints as its exact decimal value; `-0` parses as 0.
    format!("{float:.0}").parse().ok()
}

/// The fields of a `when`, each a path of property names with its value.
pub(super) type When = Vec<(Vec<String>, Scalar)>;

/// A case's `to` as read.
pub(super) enum RawNext {
    End,
    Fail,
    Named(String, Spot),
}

/// Reads one case of `next`, with its `to` as written, of a step that compares what `compared`
/// says. `budget` is what the field paths of the guild's `when` tables may still add up to, or
/// `None` once they went past it, which is reported at the first `when` that did.
pub(super) fn case(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    compared: Compared,
    budget: &mut Option<usize>,
) -> Option<(When, RawNext)> {
    let mut when = None;
    let mut to = None;
    for field in walker.fields(&at.path, at.table, CASE_KEYS) {
        if field.key.get() == "when" {
            when = when_table(walker, &field, compared, budget);
        } else {
            to = walker.string(&field).map(|text| match text {
                "end" => RawNext::End,
                "fail" => RawNext::Fail,
                name => RawNext::Named(name.to_owned(), Spot::of(&field)),
            });
        }
    }
    report_absent(walker, at, [("when", when.is_some()), ("to", to.is_some())]);
    when.zip(to)
}

/// Reads one case of `ask-user`, whose `when` compares the fields of the step's output and is
/// charged to `budget` as a case of `next` is.
pub(super) fn ask_case(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    budget: &mut Option<usize>,
) -> Option<AskCase> {
    let mut when = None;
    // `fields` returns only `when`.
    for field in walker.fields(&at.path, at.table, ASK_CASE_KEYS) {
        when = when_table(walker, &field, Compared::Fields, budget);
    }
    report_absent(walker, at, [("when", when.is_some())]);
    when.map(|when| AskCase { when })
}

/// Reads the `when` table of a case, charging its paths to `budget` and reporting the first table
/// that takes them past the bound; `None` when it is not a table.
fn when_table(
    walker: &mut Walker<'_>,
    field: &Field<'_>,
    compared: Compared,
    budget: &mut Option<usize>,
) -> Option<When> {
    let table = walker.table(field)?;
    let mut fields = Vec::new();
    if let Some(left) = budget
        && output(walker, &table, compared, left, &mut fields).is_none()
    {
        walker.invalid(
            table.offset,
            &table.path,
            format!(
                "takes the field paths of the guild's `when` tables past {MAX_WHEN_PATH_BYTES} bytes in all"
            ),
        );
        *budget = None;
    }
    Some(fields)
}

/// What a step's cases compare.
#[derive(Clone, Copy)]
pub(super) enum Compared {
    /// The fields of its output, on a step with `output-schema`.
    Fields,
    /// Its whole output, a string, on a command step without `output-schema`.
    Whole,
}

/// The most bytes that the field paths of every `when` of a guild's quest files may add up to, each
/// field's whole path counted, `output` included: a long key over many fields would otherwise be
/// copied for each.
pub(super) const MAX_WHEN_PATH_BYTES: usize = 64 * 1024;

/// Reads the table of `when` at `at` into `fields`: its one key, `output`, which is a table of the
/// fields to compare, or, for [`Compared::Whole`], the string the whole output must equal, the
/// empty path.
///
/// `output` is charged to `budget` as a field of its own, and each field's path with it; returns
/// `None` once the budget is spent.
fn output(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    compared: Compared,
    budget: &mut usize,
    fields: &mut When,
) -> Option<()> {
    // `fields` reports every key other than `output`, so `when` holds at most this one.
    let Some(field) = walker.fields(&at.path, at.table, WHEN_KEYS).pop() else {
        if at.table.is_empty() {
            walker.invalid(at.offset, &at.path, "needs at least one field to compare");
        }
        return Some(());
    };
    let bytes = "output".len() + 1;
    *budget = budget.checked_sub(bytes)?;
    match (compared, field.item) {
        (Compared::Whole, Item::Value(TomlValue::String(text))) => {
            fields.push((Vec::new(), Scalar::String(text.value().clone())));
        }
        (Compared::Whole, _) => walker.invalid_value(
            &field,
            "must be a string, which the whole output of a command step without `output-schema` must equal",
        ),
        (Compared::Fields, item) => match item.as_table_like() {
            Some(table) => {
                let inner = TableAt {
                    path: field.path.clone(),
                    table,
                    offset: field.value_offset(),
                };
                flatten(walker, &inner, &mut Vec::new(), bytes, budget, fields)?;
            }
            None => walker.invalid_value(
                &field,
                "must be a table of the output's fields on a step with `output-schema`",
            ),
        },
    }
    Some(())
}

/// Flattens the table of `when` at `at` into `fields`, each a path of property names under
/// `prefix` and its value, reporting an empty table and a value that is not a scalar.
///
/// The paths of the table's fields, `prefix_bytes` long before their own names, are charged to
/// `budget` before any is built; returns `None` once it is spent.
fn flatten(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    prefix: &mut Vec<String>,
    prefix_bytes: usize,
    budget: &mut usize,
    fields: &mut When,
) -> Option<()> {
    if at.table.is_empty() {
        walker.invalid(at.offset, &at.path, "needs at least one field to compare");
        return Some(());
    }
    let cost = at
        .table
        .iter()
        .map(|(name, _)| prefix_bytes + name.len() + 1)
        .sum();
    *budget = budget.checked_sub(cost)?;
    for field in walker.entries(&at.path, at.table) {
        let name = field.key.get();
        prefix.push(name.to_owned());
        if let Some(table) = field.item.as_table_like() {
            let inner = TableAt {
                path: field.path.clone(),
                table,
                offset: field.value_offset(),
            };
            let bytes = prefix_bytes + name.len() + 1;
            flatten(walker, &inner, prefix, bytes, budget, fields)?;
        } else if let Some(value) = scalar(&field) {
            fields.push((prefix.clone(), value));
        } else {
            walker.invalid_value(
                &field,
                "must be a string, integer, float, boolean, or table",
            );
        }
        prefix.pop();
    }
    Some(())
}

/// Returns the value of `field` as a [`Scalar`], or `None` for an array, a date, or a table.
fn scalar(field: &Field<'_>) -> Option<Scalar> {
    match field.item {
        Item::Value(TomlValue::String(text)) => Some(Scalar::String(text.value().clone())),
        Item::Value(TomlValue::Integer(number)) => Some(Scalar::Integer(*number.value())),
        Item::Value(TomlValue::Float(number)) => Some(Scalar::Float(*number.value())),
        Item::Value(TomlValue::Boolean(flag)) => Some(Scalar::Boolean(*flag.value())),
        _ => None,
    }
}
