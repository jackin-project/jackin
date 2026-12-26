// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::path::PathBuf;

use schemars::JsonSchema;
use schemars::r#gen::{SchemaGenerator, SchemaSettings};
use schemars::schema::{InstanceType, Schema, SchemaObject, SubschemaValidation};
use serde_json::{Value, json};

use super::{
    Account, AccountRef, Activity, Catalog, Days, Document, ExpectedMark, ExpectedReset,
    ExtraUsageCap, Fields, History, Kind, Num, ObservedReset, OneOrMany, Outcome, PeriodSpend,
    Range, Reading, Reset, SchemaProbe, Spend, SpendFirst, Step, Summary, Usage,
};
use crate::model::{
    Acquisition, CatalogStatus, EmailSource, FailureKind, Freshness, HintForm, HintKind,
    HintStatus, KeyType, Recovery, ResetCause, SkipReason, SpendFirstKind, SpendFirstPace,
    SpendFirstSource, SpendKind, SpendRoute, StartState, Status,
};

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
        "title": "jackin usage wire documents, schema 4",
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

const MODELLED_SERDE_KEYS: [&str; 5] = ["default", "rename", "rename_all", "tag", "untagged"];
const MODELLED_SCHEMARS_KEYS: [&str; 1] = ["with"];

fn matching(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut quoted = false;
    let mut at = open;
    while at < bytes.len() {
        let byte = bytes[at];
        if quoted {
            if byte == b'\\' {
                at += 1;
            } else if byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'(' | b'[' => depth += 1,
                b')' | b']' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(at);
                    }
                }
                _ => {}
            }
        }
        at += 1;
    }
    None
}

fn argument_keys(arguments: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut from = 0;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut pieces = Vec::new();
    for (at, character) in arguments.char_indices() {
        if quoted {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                quoted = false;
            }
            continue;
        }
        match character {
            '"' => quoted = true,
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                pieces.push(&arguments[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    pieces.push(&arguments[from..]);
    for piece in pieces {
        let key: String = piece
            .trim()
            .chars()
            .take_while(|character| character.is_alphanumeric() || *character == '_')
            .collect();
        if !key.is_empty() {
            keys.push(key);
        }
    }
    keys
}

fn attribute_keys(body: &str, name: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut from = 0;
    while let Some(found) = body[from..].find(name) {
        let start = from + found;
        let end = start + name.len();
        from = end;
        let word = |character: char| character.is_alphanumeric() || character == '_';
        let before = body[..start].chars().next_back();
        let after = body[end..].trim_start();
        if before.is_some_and(word) || after.chars().next().is_some_and(word) {
            continue;
        }
        if after.starts_with('(') {
            let open = end + (body[end..].len() - after.len());
            let Some(close) = matching(body, open) else {
                keys.push("an attribute that is not closed".to_owned());
                break;
            };
            keys.extend(argument_keys(&body[open + 1..close]));
            from = close + 1;
        }
    }
    keys
}

fn attribute_keys_in(source: &str, name: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut resume = 0;
    for (open, _) in source.match_indices('[') {
        let before = &source[..open];
        if open < resume || !(before.ends_with('#') || before.ends_with("#!")) {
            continue;
        }
        let Some(close) = matching(source, open) else {
            keys.push("an attribute that is not closed".to_owned());
            break;
        };
        keys.extend(attribute_keys(&source[open + 1..close], name));
        resume = close;
    }
    keys
}

#[test]
fn wire_types_use_only_serde_attributes_that_schemars_models() {
    let keys = attribute_keys_in(include_str!("../wire.rs"), "serde");
    assert!(
        keys.iter().any(|key| key == "rename_all"),
        "the scan found no serde attribute in wire.rs: {keys:?}",
    );
    let unmodelled: Vec<&String> = keys
        .iter()
        .filter(|key| !MODELLED_SERDE_KEYS.contains(&key.as_str()))
        .collect();
    assert!(
        unmodelled.is_empty(),
        "wire.rs uses serde attributes the generated schema may not reflect: {unmodelled:?}; check what schemars 0.8 does with them, then extend MODELLED_SERDE_KEYS",
    );
}

#[test]
fn wire_types_use_only_schemars_attributes_the_scan_models() {
    let keys = attribute_keys_in(include_str!("../wire.rs"), "schemars");
    assert!(
        keys.iter().any(|key| key == "with"),
        "the scan found no schemars attribute in wire.rs: {keys:?}",
    );
    let unmodelled: Vec<&String> = keys
        .iter()
        .filter(|key| !MODELLED_SCHEMARS_KEYS.contains(&key.as_str()))
        .collect();
    assert!(
        unmodelled.is_empty(),
        "wire.rs uses schemars attributes that can change the generated schema: {unmodelled:?}; check what they do, then extend MODELLED_SCHEMARS_KEYS",
    );
}

#[test]
fn the_schemars_scan_reads_plain_and_cfg_attr_forms() {
    let source = r#"
        #[schemars(with = "A", rename = "b")]
        struct S {
            #[cfg_attr(test, schemars(skip, with = "C"))]
            x: u8,
            #[cfg_attr(test, serde(default))]
            y: u8,
        }
    "#;
    assert_eq!(
        attribute_keys_in(source, "schemars"),
        ["with", "rename", "skip", "with"],
    );
}

#[test]
fn the_serde_scan_reads_every_attribute_form() {
    let source = r#"
        use serde::Deserialize;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct A {
            #[serde(default, alias = "a,b")]
            x: u8,
            #[cfg_attr(test, serde(
                from = "Other"
            ))]
            #[doc = "serde(skip)"]
            y: u8,
        }
        #![serde(try_from = "T")]
    "#;
    assert_eq!(
        attribute_keys_in(source, "serde"),
        [
            "rename_all",
            "deny_unknown_fields",
            "default",
            "alias",
            "from",
            "skip",
            "try_from"
        ],
    );
}

#[test]
fn schema_names_are_unique_and_cover_every_definition() {
    let names: Vec<String> = vec![
        Num::schema_name(),
        OneOrMany::schema_name(),
        Reading::schema_name(),
        Acquisition::schema_name(),
        CatalogStatus::schema_name(),
        EmailSource::schema_name(),
        FailureKind::schema_name(),
        Freshness::schema_name(),
        Recovery::schema_name(),
        SkipReason::schema_name(),
        SpendFirstKind::schema_name(),
        SpendFirstPace::schema_name(),
        SpendFirstSource::schema_name(),
        SpendKind::schema_name(),
        SpendRoute::schema_name(),
        Status::schema_name(),
        StartState::schema_name(),
        HintForm::schema_name(),
        HintKind::schema_name(),
        HintStatus::schema_name(),
        ResetCause::schema_name(),
        Account::schema_name(),
        AccountRef::schema_name(),
        Activity::schema_name(),
        Catalog::schema_name(),
        Days::schema_name(),
        Document::schema_name(),
        ExpectedMark::schema_name(),
        ExpectedReset::schema_name(),
        ExtraUsageCap::schema_name(),
        Fields::schema_name(),
        History::schema_name(),
        KeyType::schema_name(),
        Kind::schema_name(),
        ObservedReset::schema_name(),
        Outcome::schema_name(),
        PeriodSpend::schema_name(),
        Range::schema_name(),
        Reset::schema_name(),
        SchemaProbe::schema_name(),
        Spend::schema_name(),
        SpendFirst::schema_name(),
        Step::schema_name(),
        Summary::schema_name(),
        Usage::schema_name(),
    ];
    let unique: std::collections::BTreeSet<&String> = names.iter().collect();
    assert_eq!(
        unique.len(),
        names.len(),
        "two types share a schema name, so one definition would replace the other: {names:?}",
    );
    let document: Value = serde_json::from_str(&generated()).expect("the schema is JSON");
    let defined: std::collections::BTreeSet<String> = document["definitions"]
        .as_object()
        .expect("definitions is an object")
        .keys()
        .cloned()
        .collect();
    let listed: std::collections::BTreeSet<String> = names.into_iter().collect();
    assert_eq!(
        defined, listed,
        "a type has a definition this list does not name, or the reverse",
    );
}
