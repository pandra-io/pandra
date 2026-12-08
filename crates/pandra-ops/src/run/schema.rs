//! The JSON Schema of a structured answer (`--output-schema FILE`): the checks every harness
//! shares before the adapter's own, and the validation of the final answer against it.
//!
//! The file is named by the user but may have been written by someone else, and the answer is
//! written by the model, so the schema is read within a size limit, every reference must stay
//! inside the file, and the compiler's loader refuses every URL: a schema never makes Pandra
//! read another file or contact a server.

use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use boon::{CompileError, Compiler, Draft, ErrorKind, SchemaIndex, Schemas, UrlLoader};
use pandra_fs::error_chain;
use pandra_package::{Digest, Escaped, Untrusted};
use pandra_protocol::{ErrorCode, Issue, IssueCode};
use serde_json::{Value, json};

use crate::error::OpError;

/// The most bytes an output schema file may hold.
pub const OUTPUT_SCHEMA_MAX: usize = 1024 * 1024;

/// The URI of JSON Schema draft-07, which `$schema` names with or without a trailing `#`.
const DRAFT_07: &str = "http://json-schema.org/draft-07/schema";

/// The URL the schema is compiled under. A `$ref` that leaves the file resolves against it to a
/// URL the loader refuses, never to a path next to the schema file, and the compiler is never
/// given a path, which it would make absolute against the current directory.
const SCHEMA_URL: &str = "https://pandra.invalid/output-schema.json";

/// The URL of a schema that holds only `not` of the output schema. Boon checks what `not` holds
/// without describing what fails, so this schema tells whether an answer matches at a cost that
/// does not grow with how much of it fails.
const NEGATED_URL: &str = "https://pandra.invalid/not-output-schema.json";

/// The most values, an answer and each value it holds, of an answer whose failures
/// [`AnswerValidator::failures`] describes: what boon builds to describe them grows with the
/// values that fail, so a larger answer is only told that it does not match.
const DESCRIBED_VALUES: usize = 10_000;

/// The keywords whose value is data, not a schema: a `$ref` inside them refers to nothing.
const DATA_KEYWORDS: &[&str] = &["const", "default", "enum", "examples"];

/// An output schema that passed the checks every harness shares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSchema {
    /// The schema as the file holds it.
    pub value: Value,
    /// The SHA-256 of the file, as 64 lowercase hexadecimal digits, for the run record.
    pub sha256: String,
    /// The bytes checked, which the answer tool's server reads as they are, since writing the
    /// value again could take it past the size the server accepts.
    pub bytes: Vec<u8>,
}

/// Reads the output schema at `path` and checks the rules every harness shares: at most
/// [`OUTPUT_SCHEMA_MAX`] bytes, one JSON object, every `$ref` inside the file (starting with
/// `#`), a root whose `type` is `"object"`, and `$schema`, when present, naming draft-07. Any
/// other file, and one that cannot be read, is `output_schema_invalid`.
pub(crate) fn load_output_schema(path: &Path) -> Result<OutputSchema, Issue> {
    // One byte more than the limit tells a file of exactly the limit from a larger one without
    // reading the larger one whole.
    let limit = u64::try_from(OUTPUT_SCHEMA_MAX + 1).expect("1 MiB fits in a u64");
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit).read_to_end(&mut bytes))
        .map_err(|error| invalid(path, &format!("cannot be read: {error}"), None))?;
    parse_output_schema(path, &bytes)
}

/// The `output_schema_invalid` issue of the schema `name` names.
fn invalid(name: &Path, message: &str, details: Option<Value>) -> Issue {
    Issue {
        code: IssueCode::OutputSchemaInvalid,
        message: format!("the output schema {} {message}", Escaped(name.display())),
        details,
    }
}

/// Checks the output schema `bytes`, which `name` names in a refusal, as `--output-schema`'s
/// file is checked: at most [`OUTPUT_SCHEMA_MAX`] bytes, one JSON object, every `$ref` inside the
/// file, a root whose `type` is `"object"`, and `$schema`, when present, naming draft-07.
///
/// # Errors
///
/// `output_schema_invalid` when the bytes break one of those rules.
pub fn parse_output_schema(name: &Path, bytes: &[u8]) -> Result<OutputSchema, Issue> {
    let invalid = |message: String, details: Option<Value>| invalid(name, &message, details);
    if bytes.len() > OUTPUT_SCHEMA_MAX {
        return Err(invalid(
            format!(
                "is larger than the {} MiB allowed",
                OUTPUT_SCHEMA_MAX / (1024 * 1024)
            ),
            Some(json!({ "max_bytes": OUTPUT_SCHEMA_MAX })),
        ));
    }

    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| invalid(format!("is not valid JSON: {error}"), None))?;
    let Value::Object(root) = &value else {
        return Err(invalid("must be one JSON object".to_owned(), None));
    };
    if let Some(reference) = external_ref(&value) {
        return Err(invalid(
            format!(
                "refers to another schema (`$ref` {}); every `$ref` must start with `#`",
                Untrusted(reference)
            ),
            Some(json!({ "ref": reference })),
        ));
    }
    if root.get("type").and_then(Value::as_str) != Some("object") {
        return Err(invalid(
            "must describe an object: the root's `type` must be \"object\"".to_owned(),
            None,
        ));
    }
    if let Some(dialect) = root.get("$schema") {
        let draft_07 = dialect
            .as_str()
            .is_some_and(|url| url == DRAFT_07 || url == format!("{DRAFT_07}#"));
        if !draft_07 {
            return Err(invalid(
                format!(
                    "names a dialect other than draft-07 (`$schema` {}); only `{DRAFT_07}#` is supported",
                    Untrusted(dialect)
                ),
                Some(json!({ "schema": dialect })),
            ));
        }
    }

    Ok(OutputSchema {
        value,
        sha256: Digest::sha256(bytes).hex(),
        bytes: bytes.to_vec(),
    })
}

/// The first `$ref` in `value` that does not start with `#`, looking through every object and
/// array except the values of [`DATA_KEYWORDS`].
fn external_ref(value: &Value) -> Option<&str> {
    match value {
        Value::Object(object) => object.iter().find_map(|(key, member)| match member {
            Value::String(reference) if key == "$ref" && !reference.starts_with('#') => {
                Some(reference.as_str())
            }
            _ if DATA_KEYWORDS.contains(&key.as_str()) => None,
            _ => external_ref(member),
        }),
        Value::Array(items) => items.iter().find_map(external_ref),
        _ => None,
    }
}

/// A compiled output schema that final answers are checked against.
pub struct AnswerValidator {
    schemas: Schemas,
    index: SchemaIndex,
    negated: SchemaIndex,
}

impl fmt::Debug for AnswerValidator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnswerValidator")
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}

impl AnswerValidator {
    /// Compiles `schema` as draft-07 with format assertions on. A schema the compiler cannot
    /// accept, including one with a `$ref` to another document, is `output_schema_invalid`:
    /// every URL is refused, so nothing is read or fetched.
    ///
    /// # Errors
    ///
    /// `output_schema_invalid` when the schema does not compile.
    pub fn new(schema: &OutputSchema) -> Result<Self, Issue> {
        let mut compiler = Compiler::new();
        compiler.set_default_draft(Draft::V7);
        compiler.enable_format_assertions();
        compiler.use_loader(Box::new(RefusingLoader));
        let mut schemas = Schemas::new();
        compiler
            .add_resource(SCHEMA_URL, schema.value.clone())
            .map_err(|error| compile_issue(&error))?;
        let index = compiler
            .compile(SCHEMA_URL, &mut schemas)
            .map_err(|error| compile_issue(&error))?;
        compiler
            .add_resource(NEGATED_URL, json!({ "not": { "$ref": SCHEMA_URL } }))
            .map_err(|error| compile_issue(&error))?;
        let negated = compiler
            .compile(NEGATED_URL, &mut schemas)
            .map_err(|error| compile_issue(&error))?;
        Ok(Self {
            schemas,
            index,
            negated,
        })
    }

    /// The final answer as a JSON value that matches the schema: `structured`, the value the
    /// harness reported, else `text` parsed as JSON. Otherwise `output_schema_mismatch` with
    /// the raw answer in `details.answer` and what failed in `details.errors`.
    ///
    /// # Errors
    ///
    /// `output_schema_mismatch` when the answer does not match, when the text is not JSON, or
    /// when there is no answer at all.
    pub fn check(&self, structured: Option<&Value>, text: Option<&str>) -> Result<Value, OpError> {
        let (value, raw) = match (structured, text) {
            (Some(value), _) => (value.clone(), value.to_string()),
            (None, Some(text)) => match serde_json::from_str::<Value>(text) {
                Ok(value) => (value, text.to_owned()),
                Err(error) => {
                    return Err(mismatch(
                        text,
                        &[Reason {
                            location: None,
                            message: format!("the answer is not JSON: {error}"),
                        }],
                    ));
                }
            },
            (None, None) => {
                return Err(mismatch(
                    "",
                    &[Reason {
                        location: None,
                        message: "the harness gave no final answer".to_owned(),
                    }],
                ));
            }
        };
        match self.schemas.validate(&value, self.index) {
            Ok(()) => Ok(value),
            Err(error) => Err(mismatch(&raw, &validation_reasons(&error, usize::MAX).0)),
        }
    }

    /// Whether `value` matches the schema, found without describing what fails.
    pub fn accepts(&self, value: &Value) -> bool {
        self.schemas.validate(value, self.negated).is_err()
    }

    /// What fails when `value` does not match: the first `limit` reasons, each as
    /// `output_schema_mismatch`'s `details` keeps it, and how many more there are. Only the
    /// reasons returned are written out, and an answer of more than 10,000 values gets one
    /// reason that says it does not match.
    pub fn failures(&self, value: &Value, limit: usize) -> Option<(Vec<String>, usize)> {
        if self.accepts(value) {
            return None;
        }
        if holds_more_than(value, DESCRIBED_VALUES) {
            let reason = format!(
                "the answer holds more than {DESCRIBED_VALUES} values, too many to say where it fails"
            );
            return Some((vec![reason], 0));
        }
        let error = self.schemas.validate(value, self.index).err()?;
        let (reasons, more) = validation_reasons(&error, limit);
        Some((reasons.iter().map(Reason::detail).collect(), more))
    }
}

/// Whether `value` holds more than `max` values, itself and each value inside it, counted
/// without walking past `max`.
fn holds_more_than(value: &Value, max: usize) -> bool {
    let mut count = 1;
    let mut stack = vec![value];
    while let Some(value) = stack.pop() {
        count += match value {
            Value::Array(items) => items.len(),
            Value::Object(members) => members.len(),
            _ => continue,
        };
        if count > max {
            return true;
        }
        match value {
            Value::Array(items) => stack.extend(items),
            Value::Object(members) => stack.extend(members.values()),
            _ => {}
        }
    }
    false
}

/// How many reasons of a mismatch its message shows; `details` keeps them all.
const MISMATCH_REASONS_SHOWN: usize = 5;

/// Why an answer does not match: where in the answer, when the schema says it, and what fails
/// there. Both come from the agent's answer.
struct Reason {
    location: Option<String>,
    message: String,
}

impl Reason {
    /// The reason as `details` keeps it, unescaped.
    fn detail(&self) -> String {
        match &self.location {
            Some(location) => format!("at {location:?}: {}", self.message),
            None => self.message.clone(),
        }
    }

    /// The reason as the message shows it, each part escaped on its own.
    fn shown(&self) -> String {
        match &self.location {
            Some(location) => format!(
                "at \"{}\": {}",
                Untrusted(location),
                Untrusted(&self.message)
            ),
            None => Untrusted(&self.message).to_string(),
        }
    }
}

/// The error of an answer that does not match: exit code 1, Pandra's own, with the first
/// reasons in the message and the raw answer and every reason in the details.
fn mismatch(answer: &str, reasons: &[Reason]) -> OpError {
    let mut shown: Vec<String> = reasons
        .iter()
        .take(MISMATCH_REASONS_SHOWN)
        .map(Reason::shown)
        .collect();
    let more = reasons.len().saturating_sub(MISMATCH_REASONS_SHOWN);
    if more > 0 {
        shown.push(format!("and {more} more"));
    }
    let errors: Vec<String> = reasons.iter().map(Reason::detail).collect();
    OpError::new(
        ErrorCode::OutputSchemaMismatch,
        format!(
            "the final answer does not match the output schema: {}",
            shown.join("; ")
        ),
    )
    .with_details(json!({ "answer": answer, "errors": errors }))
}

/// One reason per failed keyword, each naming where in the answer it failed.
fn validation_reasons(error: &boon::ValidationError<'_, '_>, limit: usize) -> (Vec<Reason>, usize) {
    // The units of boon's basic output, in its order, without building the output itself:
    // every node in pre-order but a reference with one cause and a schema's own node.
    let mut reasons = Vec::new();
    let mut found = 0;
    let mut stack = vec![error];
    while let Some(node) = stack.pop() {
        stack.extend(node.causes.iter().rev());
        let skipped = node.causes.len() == 1 && matches!(node.kind, ErrorKind::Reference { .. });
        if skipped || matches!(node.kind, ErrorKind::Schema { .. }) {
            continue;
        }
        found += 1;
        if reasons.len() < limit {
            reasons.push(Reason {
                location: Some(node.instance_location.to_string()),
                message: node.kind.to_string(),
            });
        }
    }
    if found == 0 {
        reasons.push(Reason {
            location: Some(error.instance_location.to_string()),
            message: error.kind.to_string(),
        });
        found = 1;
    }
    let more = found - reasons.len();
    (reasons, more)
}

/// `output_schema_invalid` for a schema the compiler refused, with the error's causes and
/// without the URL the schema is compiled under, which means nothing to the user.
fn compile_issue(error: &CompileError) -> Issue {
    // The compiler quotes the schema's text, such as a `$ref` someone else may have written.
    Issue {
        code: IssueCode::OutputSchemaInvalid,
        message: format!(
            "the output schema cannot be compiled: {}",
            Untrusted(error_chain(error).replace(SCHEMA_URL, "the schema"))
        ),
        details: None,
    }
}

/// The loader the compiler asks for any document it does not have. It refuses every URL, so a
/// `$ref` that reached the compiler, to a file or a server, is a compile error and nothing else.
struct RefusingLoader;

impl UrlLoader for RefusingLoader {
    fn load(&self, _url: &str) -> Result<Value, Box<dyn Error>> {
        Err("references to other schemas are not loaded".into())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pandra_protocol::{ErrorCode, IssueCode, Origin};
    use pandra_test_support::TempDir;
    use serde_json::{Value, json};

    use super::*;

    /// A schema whose values must be at least 5, with one string that must be an email address.
    fn number_schema() -> OutputSchema {
        OutputSchema {
            value: json!({
                "type": "object",
                "properties": {
                    "n": { "type": "integer", "minimum": 5 },
                    "e": { "type": "string", "format": "email" }
                },
                "required": ["n"]
            }),
            sha256: String::new(),
            bytes: Vec::new(),
        }
    }

    /// Writes `bytes` as `name` in `dir` and loads it as an output schema.
    fn load(dir: &TempDir, name: &str, bytes: &[u8]) -> Result<OutputSchema, IssueCode> {
        let path = dir.path().join(name);
        fs::write(&path, bytes).expect("the schema file is written");
        load_output_schema(&path).map_err(|issue| issue.code)
    }

    /// The `answer` and `errors` of a mismatch, or the code of another error.
    fn mismatch(error: &OpError) -> (String, Vec<Value>) {
        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::OutputSchemaMismatch, "{error}");
        assert_eq!(object.origin, Origin::Pandra);
        assert_eq!(error.exit_code(), 1);
        let details = object.details.expect("a mismatch has details");
        let answer = details["answer"]
            .as_str()
            .expect("the answer is a string")
            .to_owned();
        let errors = details["errors"]
            .as_array()
            .expect("the errors are a list")
            .clone();
        (answer, errors)
    }

    #[test]
    fn schema_rules() {
        let dir = TempDir::new();
        let object = br#"{"type":"object"}"#;
        let mut too_large = object.to_vec();
        too_large.resize(OUTPUT_SCHEMA_MAX + 1, b' ');
        let mut large_enough = object.to_vec();
        large_enough.resize(900 * 1024, b' ');
        let cases: Vec<(&str, Vec<u8>, bool)> = vec![
            ("too_large", too_large, false),
            ("array", b"[]".to_vec(), false),
            ("root_array", br#"{"type":"array"}"#.to_vec(), false),
            (
                "external_ref",
                br#"{"type":"object","properties":{"a":{"$ref":"other.json"}}}"#.to_vec(),
                false,
            ),
            (
                "local_ref",
                br##"{"type":"object","properties":{"a":{"$ref":"#/$defs/a"}},"$defs":{"a":{"type":"string"}}}"##.to_vec(),
                true,
            ),
            (
                "ref_inside_data",
                br#"{"type":"object","properties":{"a":{"enum":[{"$ref":"other.json"}]}}}"#.to_vec(),
                true,
            ),
            (
                "draft_2020_12",
                br#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object"}"#.to_vec(),
                false,
            ),
            (
                "draft_07_with_hash",
                br#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"object"}"#.to_vec(),
                true,
            ),
            (
                "draft_07_without_hash",
                br#"{"$schema":"http://json-schema.org/draft-07/schema","type":"object"}"#.to_vec(),
                true,
            ),
            ("large_enough", large_enough, true),
        ];
        for (name, bytes, ok) in cases {
            let result = load(&dir, name, &bytes);
            if ok {
                assert!(result.is_ok(), "{name}: {result:?}");
            } else {
                assert_eq!(result.err(), Some(IssueCode::OutputSchemaInvalid), "{name}");
            }
        }

        let loaded = load(&dir, "digest", object).expect("the object schema loads");
        assert_eq!(
            loaded.sha256,
            "a2c799262a3ce3c19ef5cdd983bf3d12b43ab3c426227091b909dcb7054738c0"
        );
        assert_eq!(loaded.value, json!({ "type": "object" }));
    }

    #[test]
    fn answers_are_validated() {
        let validator = AnswerValidator::new(&number_schema()).expect("the schema compiles");

        let valid = json!({ "n": 7 });
        assert_eq!(validator.check(Some(&valid), None), Ok(valid.clone()));

        let cases: Vec<(Value, &str)> = vec![
            (json!({ "n": 3 }), r#"{"n":3}"#),
            (json!({ "n": 7, "e": "nobody" }), r#"{"e":"nobody","n":7}"#),
        ];
        for (answer, raw) in cases {
            let error = validator
                .check(Some(&answer), Some("text that is ignored"))
                .expect_err("the answer mismatches");
            let (shown, errors) = mismatch(&error);
            assert_eq!(shown, raw);
            assert!(!errors.is_empty(), "{raw}: {error}");
        }
    }

    /// A refusal's reasons are the first of the details' reasons, with a count of the rest, so
    /// an answer that fails everywhere writes out only the reasons a reply shows.
    #[test]
    fn failures_give_the_first_reasons_and_count_the_rest() {
        let validator = AnswerValidator::new(&OutputSchema {
            value: json!({
                "type": "object",
                "properties": { "n": { "minimum": 5 } },
                "additionalProperties": { "type": "integer" }
            }),
            sha256: String::new(),
            bytes: Vec::new(),
        })
        .expect("the schema compiles");
        let answer = json!({ "n": 3, "a": "", "b": "", "c": "", "d": "", "e": "", "f": "" });
        let (reasons, more) = validator.failures(&answer, 3).expect("the answer fails");
        assert_eq!(
            reasons,
            [
                r#"at "/a": want integer, but got string"#,
                r#"at "/b": want integer, but got string"#,
                r#"at "/c": want integer, but got string"#,
            ]
        );
        assert_eq!(more, 4);
        assert_eq!(validator.failures(&json!({ "n": 6, "a": 1 }), 3), None);
    }

    /// What `accepts` finds through the negated schema agrees with the schema itself, also when
    /// the schema names itself with `$id`, refers inside itself, or names another draft.
    #[test]
    fn accepts_agrees_with_the_schema() {
        let cases = [
            (
                "plain",
                json!({ "type": "object", "required": ["n"] }),
                json!({ "n": 1 }),
                json!({}),
            ),
            (
                "an $id and a reference",
                json!({
                    "$id": "https://example.com/answer.json",
                    "definitions": { "n": { "type": "integer" } },
                    "properties": { "n": { "$ref": "#/definitions/n" } }
                }),
                json!({ "n": 1 }),
                json!({ "n": "one" }),
            ),
            (
                "draft 2020-12",
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$defs": { "n": { "type": "integer" } },
                    "properties": { "n": { "$ref": "#/$defs/n" } },
                    "unevaluatedProperties": false
                }),
                json!({ "n": 1 }),
                json!({ "n": 1, "m": 2 }),
            ),
        ];
        for (name, schema, matching, failing) in cases {
            let validator = AnswerValidator::new(&OutputSchema {
                value: schema,
                sha256: String::new(),
                bytes: Vec::new(),
            })
            .expect("the schema compiles");
            assert_eq!(
                (validator.accepts(&matching), validator.accepts(&failing)),
                (true, false),
                "{name}"
            );
        }
    }

    /// An answer of up to 10,000 values, itself and each value inside it, gets its reasons, and
    /// a larger one only one reason that it does not match.
    #[test]
    fn failures_describe_an_answer_of_at_most_10_000_values() {
        let validator = AnswerValidator::new(&OutputSchema {
            value: json!({ "type": "array", "items": { "type": "integer" } }),
            sha256: String::new(),
            bytes: Vec::new(),
        })
        .expect("the schema compiles");
        let at = Value::Array(vec![json!(""); 9_999]);
        let past = Value::Array(vec![json!(""); 10_000]);

        assert_eq!(
            validator.failures(&at, 2),
            Some((
                vec![
                    r#"at "/0": want integer, but got string"#.to_owned(),
                    r#"at "/1": want integer, but got string"#.to_owned(),
                ],
                9_997
            ))
        );
        assert_eq!(
            validator.failures(&past, 2),
            Some((
                vec![
                    "the answer holds more than 10000 values, too many to say where it fails"
                        .to_owned()
                ],
                0
            ))
        );
    }

    /// The message names where the answer fails, each reason escaped, at most five of them;
    /// `details` keeps every reason.
    #[test]
    fn mismatch_messages_name_their_reasons() {
        let two = AnswerValidator::new(&OutputSchema {
            value: json!({
                "type": "object",
                "properties": { "n": { "minimum": 5 } },
                "additionalProperties": { "type": "integer" }
            }),
            sha256: String::new(),
            bytes: Vec::new(),
        })
        .expect("the schema compiles");
        let error = two
            .check(Some(&json!({ "n": 3, "\u{1b}[2J": "s" })), None)
            .expect_err("two keywords fail");
        let message = error.to_error_object().message;
        assert!(!message.contains('\u{1b}'), "{message:?}");
        assert!(message.contains("at \"/n\": "), "{message:?}");
        assert_eq!(message.matches("at \"").count(), 2, "{message:?}");

        let seven = AnswerValidator::new(&OutputSchema {
            value: json!({
                "type": "object",
                "additionalProperties": { "type": "integer" }
            }),
            sha256: String::new(),
            bytes: Vec::new(),
        })
        .expect("the schema compiles");
        let answer = json!({ "a": "", "b": "", "c": "", "d": "", "e": "", "f": "", "g": "" });
        let error = seven.check(Some(&answer), None).expect_err("seven fail");
        let message = error.to_error_object().message;
        let (_, errors) = mismatch(&error);
        assert_eq!(errors.len(), 7, "every reason in the details");
        assert_eq!(message.matches("at \"").count(), 5, "{message:?}");
        assert!(message.ends_with("; and 2 more"), "{message:?}");

        // A keyword message quotes the answer's value: it is escaped and cut too.
        let pattern = AnswerValidator::new(&OutputSchema {
            value: json!({ "type": "object", "properties": { "p": { "pattern": "^x$" } } }),
            sha256: String::new(),
            bytes: Vec::new(),
        })
        .expect("the schema compiles");
        let value = format!("head\u{3164}{}TAIL", "y".repeat(300));
        let error = pattern
            .check(Some(&json!({ "p": value })), None)
            .expect_err("the pattern fails");
        let message = error.to_error_object().message;
        assert!(message.contains("head"), "{message:?}");
        assert!(!message.contains("TAIL"), "cut: {message:?}");
        assert!(!message.contains('\u{3164}'), "escaped: {message:?}");
    }

    #[test]
    fn text_answers_are_parsed() {
        let validator = AnswerValidator::new(&number_schema()).expect("the schema compiles");

        assert_eq!(
            validator.check(None, Some(r#"{"n":7}"#)),
            Ok(json!({ "n": 7 }))
        );

        let error = validator
            .check(None, Some("seven"))
            .expect_err("text that is not JSON mismatches");
        let (shown, errors) = mismatch(&error);
        assert_eq!(shown, "seven");
        assert_ne!(errors, Vec::<Value>::new());
    }

    #[test]
    fn references_are_never_loaded() {
        // A schema that bypassed `load_output_schema` with a `$ref` to a file that exists: if the
        // compiler read it, the schema would compile; and one to a file that does not exist,
        // whose failure must come from the refusal and not from the file system.
        let dir = TempDir::new();
        let other = dir.path().join("other.json");
        fs::write(&other, br#"{"type":"object"}"#).expect("the referenced schema is written");
        let existing = format!("file://{}", other.display());
        let missing = format!("file://{}", dir.path().join("missing.json").display());
        for reference in [existing, missing] {
            let schema = OutputSchema {
                value: json!({ "type": "object", "$ref": reference }),
                sha256: String::new(),
                bytes: Vec::new(),
            };
            let issue = AnswerValidator::new(&schema).expect_err("the reference is refused");
            assert_eq!(issue.code, IssueCode::OutputSchemaInvalid);
            assert!(
                !issue.message.contains("No such file") && !issue.message.contains("os error"),
                "{}",
                issue.message
            );
        }
    }
}
