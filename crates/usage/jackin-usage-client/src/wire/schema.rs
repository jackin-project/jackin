// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::path::PathBuf;

use schemars::JsonSchema;
use schemars::r#gen::{SchemaGenerator, SchemaSettings};
use schemars::schema::{InstanceType, Schema, SchemaObject, SubschemaValidation};
use serde_json::{Value, json};

use super::{Document, Fields, Num, OneOrMany, Reading, SchemaProbe};

fn any_of(alternatives: Vec<Schema>) -> Schema {
    Schema::Object(SchemaObject {
        subschemas: Some(Box::new(SubschemaValidation {
            any_of: Some(alternatives),
            ..SubschemaValidation::default()
        })),
        ..SchemaObject::default()
    })
}

impl JsonSchema for Num {
    fn schema_name() -> String {
        "Num".to_owned()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let numeric_text = Schema::Object(SchemaObject {
            instance_type: Some(InstanceType::String.into()),
            format: Some("numeric".to_owned()),
            ..SchemaObject::default()
        });
        any_of(vec![generator.subschema_for::<f64>(), numeric_text])
    }
}

impl JsonSchema for OneOrMany {
    fn schema_name() -> String {
        "OneOrMany".to_owned()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        any_of(vec![
            generator.subschema_for::<i64>(),
            generator.subschema_for::<Vec<i64>>(),
        ])
    }
}

impl JsonSchema for Reading {
    fn schema_name() -> String {
        "Reading".to_owned()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        generator.subschema_for::<Fields>()
    }
}

fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, child)| (key, sorted(child)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

fn generated() -> String {
    let mut generator = SchemaSettings::draft07().into_generator();
    let documents = vec![
        generator.subschema_for::<SchemaProbe>(),
        generator.subschema_for::<Document>(),
    ];
    let root = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "jackin usage wire documents, schema 3",
        "allOf": documents,
        "definitions": generator.take_definitions(),
    });
    let mut text = serde_json::to_string_pretty(&sorted(root)).expect("a schema serializes");
    text.push('\n');
    text
}

fn committed_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tools/wire-schema.json")
}

#[test]
fn committed_wire_schema_is_current() {
    let path = committed_path();
    let generated = generated();
    if std::env::var_os("UPDATE_WIRE_SCHEMA").is_some_and(|value| value == "1") {
        std::fs::write(&path, &generated).expect("the schema file is writable");
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == generated,
        "tools/wire-schema.json is stale; run `UPDATE_WIRE_SCHEMA=1 cargo nextest run -p jackin-usage-client committed_wire_schema_is_current` and commit it",
    );
}
