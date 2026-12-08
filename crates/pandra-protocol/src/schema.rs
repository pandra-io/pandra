//! The published JSON Schemas of the documents, generated from their types.
//!
//! Only the schema test needs them, so they are behind the `schema` feature and the binary is
//! built without `schemars`.

use std::borrow::Cow;
use std::marker::PhantomData;

use schemars::generate::SchemaSettings;
use schemars::transform::{Transform, transform_subschemas};
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde_json::{Value, json};

/// Closes every object schema and lists all of its properties as required.
///
/// The CLI specification says every documented field is always present, so the
/// published schema must pin the keys rather than leave them optional.
#[derive(Debug, Clone, Copy)]
struct CloseObjects;

impl Transform for CloseObjects {
    fn transform(&mut self, schema: &mut schemars::Schema) {
        if let Some(properties) = schema.get("properties").and_then(|p| p.as_object()) {
            let required: Vec<serde_json::Value> =
                properties.keys().cloned().map(Into::into).collect();
            schema.insert("required".into(), required.into());
            schema.insert("additionalProperties".into(), false.into());
        }
        schemars::transform::transform_subschemas(self, schema);
    }
}

/// The schema of `T` written in place rather than referenced, for the newtype variants of an
/// internally tagged enum: the variant's tag and the struct's fields must form one closed object,
/// which a reference to a closed definition beside the tag cannot express.
pub(crate) struct Inline<T>(PhantomData<T>);

impl<T: JsonSchema> JsonSchema for Inline<T> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        T::schema_name()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> schemars::Schema {
        T::json_schema(generator)
    }
}

/// The document whose schema describes each error and issue code.
const CODES_DOCUMENT: &str = "error";

/// The definitions of the error and issue codes, which every document that reports an error or a
/// warning carries.
const CODE_DEFINITIONS: [&str; 2] = ["ErrorCode", "IssueCode"];

/// Returns the schema of the document `name`, whose type is `T`.
///
/// Only the error document's schema describes each code; the others list the codes as a plain
/// enum, which accepts the same strings, so that a code's description changes one file.
pub(crate) fn schema_of<T: JsonSchema>(name: &str) -> Value {
    let generator = SchemaSettings::draft2020_12()
        .with_transform(CloseObjects)
        .into_generator();
    let schema = generator.into_root_schema_for::<T>();
    let mut schema = serde_json::to_value(schema).expect("a schema is always valid JSON");
    if name != CODES_DOCUMENT {
        list_codes_plainly(&mut schema);
    }
    schema
}

/// Replaces the `oneOf` of described constants in each code definition by an `enum` of the
/// same strings.
fn list_codes_plainly(schema: &mut Value) {
    for code in CODE_DEFINITIONS {
        let Some(definition) = schema.pointer_mut(&format!("/$defs/{code}")) else {
            continue;
        };
        let Some(Value::Array(variants)) = definition
            .as_object_mut()
            .and_then(|definition| definition.remove("oneOf"))
        else {
            panic!("{code} is generated as a oneOf of constants");
        };
        let names: Vec<Value> = variants
            .into_iter()
            .map(|mut variant| {
                variant
                    .get_mut("const")
                    .map(Value::take)
                    .expect("each variant of a code is a constant")
            })
            .collect();
        definition["type"] = "string".into();
        definition["enum"] = names.into();
    }
}

/// Removes the `null` that schemars allows for an `Option`: TOML has no null, so an optional key
/// is absent rather than null.
#[derive(Debug, Clone, Copy)]
struct TomlHasNoNull;

impl Transform for TomlHasNoNull {
    fn transform(&mut self, schema: &mut Schema) {
        transform_subschemas(self, schema);
        if let Some(Value::Array(types)) = schema.get_mut("type") {
            types.retain(|kind| kind != "null");
            if let [only] = types.as_mut_slice() {
                let only = only.take();
                schema.insert("type".into(), only);
            }
        }
        // A referenced type is allowed to be null as `anyOf: [{$ref}, {type: null}]`.
        let variants = schema
            .get("anyOf")
            .and_then(Value::as_array)
            .map(Vec::as_slice);
        let not_null = match variants {
            Some([Value::Object(variant), null]) if *null == json!({"type": "null"}) => {
                Some(variant.clone())
            }
            _ => None,
        };
        if let Some(variant) = not_null {
            schema.remove("anyOf");
            for (key, value) in variant {
                schema.insert(key, value);
            }
        }
    }
}

/// Returns the JSON Schema of the TOML file that `T` models, draft 2020-12, with `id` as its
/// `$id`: an optional key is absent, never null.
///
/// # Panics
///
/// Never in practice: a generated schema is always JSON.
pub fn toml_schema<T: JsonSchema>(id: &str) -> Value {
    let generator = SchemaSettings::draft2020_12()
        .with_transform(TomlHasNoNull)
        .into_generator();
    let mut schema = generator.into_root_schema_for::<T>();
    schema.insert("$id".into(), id.into());
    serde_json::to_value(schema).expect("a schema is always valid JSON")
}
