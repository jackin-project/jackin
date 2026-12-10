// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_client::{
    ClientError, ProviderId, SUPPORTED_SCHEMA, decode_details, decode_snapshot,
};

const USAGE: &str = include_str!("fixtures/usage.json");
const DETAILS: &str = include_str!("fixtures/details.json");

fn with_schema(document: &str, schema: u32) -> String {
    document.replacen("\"schema\": 3", &format!("\"schema\": {schema}"), 1)
}

fn invalid(result: Result<impl std::fmt::Debug, ClientError>) -> bool {
    matches!(result, Err(ClientError::InvalidDocument { .. }))
}

#[test]
fn supported_schema_is_three() {
    assert_eq!(SUPPORTED_SCHEMA, 3);
}

#[test]
fn other_schemas_are_rejected_by_both_decoders() {
    for found in [2, 4] {
        let expected = Some(ClientError::SchemaMismatch { found, expected: 3 });
        assert_eq!(
            decode_snapshot(with_schema(USAGE, found).as_bytes()).err(),
            expected
        );
        assert_eq!(
            decode_details(with_schema(DETAILS, found).as_bytes()).err(),
            expected
        );
    }
}

#[test]
fn schema_gate_runs_before_the_rest_of_the_document_is_read() {
    let future = br#"{"schema":4,"generated_at":"not a number","accounts":{"shape":"changed"}}"#;
    assert_eq!(
        decode_snapshot(future).err(),
        Some(ClientError::SchemaMismatch {
            found: 4,
            expected: 3
        })
    );
    assert_eq!(
        decode_details(future).err(),
        Some(ClientError::SchemaMismatch {
            found: 4,
            expected: 3
        })
    );
}

#[test]
fn truncated_json_is_an_invalid_document() {
    let cut = &USAGE.as_bytes()[..USAGE.len() / 2];
    assert!(invalid(decode_snapshot(cut)));
    assert!(invalid(decode_details(cut)));
}

#[test]
fn non_json_and_empty_output_are_invalid_documents() {
    for bytes in [&b""[..], b"error: no usage has been fetched\n", b"\xff\xfe"] {
        assert!(invalid(decode_snapshot(bytes)));
        assert!(invalid(decode_details(bytes)));
    }
}

#[test]
fn a_document_without_a_schema_is_invalid() {
    assert!(invalid(decode_snapshot(
        br#"{"generated_at":1,"accounts":[]}"#
    )));
    assert!(invalid(decode_snapshot(br#"{"schema":"3","accounts":[]}"#)));
    assert!(invalid(decode_snapshot(br#"{"schema":-3,"accounts":[]}"#)));
}

fn one_account(account_id: &str, provider: &str, outcome: &str) -> String {
    format!(
        r#"{{"schema":3,"generated_at":1,"accounts":[{{"account":{{"id":"{account_id}","provider":"{provider}","label":"x"}},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{outcome},"usage":null}}]}}"#
    )
}

const ID: &str = "00000000-0000-4000-8000-000000000001";
const OK: &str = r#"{"state":"ok"}"#;

#[test]
fn a_minimal_account_decodes() -> Result<(), ClientError> {
    decode_snapshot(one_account(ID, "claude", OK).as_bytes())?;
    Ok(())
}

#[test]
fn malformed_account_fields_are_invalid_documents() {
    for document in [
        one_account("not-a-uuid", "claude", OK),
        one_account(ID, "Claude", OK),
        one_account(ID, "", OK),
        one_account(ID, &"a".repeat(41), OK),
        one_account(ID, "claude", r#"{"state":"vanished"}"#),
        one_account(ID, "claude", r#"{"state":"failed","kind":"network"}"#),
    ] {
        assert!(invalid(decode_snapshot(document.as_bytes())), "{document}");
    }
}

#[test]
fn provider_id_accepts_only_lowercase_alphanumerics_and_dashes_up_to_forty() {
    for good in [
        "a",
        "claude",
        "google-cloud-billing",
        "x9-",
        &"a".repeat(40),
    ] {
        assert_eq!(
            ProviderId::parse(good).map(|p| p.as_str().to_owned()),
            Ok(good.to_owned())
        );
    }
    for bad in ["", "Claude", "a_b", "a b", "é", &"a".repeat(41)] {
        assert!(invalid(ProviderId::parse(bad)), "{bad:?}");
    }
}

fn with_reading(reading: &str) -> String {
    format!(
        r#"{{"schema":3,"generated_at":1,"accounts":[{{"account":{{"id":"{ID}","provider":"claude","label":"x"}},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{OK},"usage":{{"resources":{{"r":{reading}}}}}}}]}}"#
    )
}

#[test]
fn malformed_readings_are_invalid_documents() {
    for reading in [
        r#"{"unit":"usd"}"#,
        r#"{"kind":"balance","available":"twelve"}"#,
        r#"{"kind":"balance","available":"inf"}"#,
        r#"{"kind":"quota","used":true}"#,
        r#"{"kind":"quota","expires_at":"soon"}"#,
    ] {
        assert!(
            invalid(decode_snapshot(with_reading(reading).as_bytes())),
            "{reading}"
        );
    }
}

#[test]
fn well_formed_readings_decode() {
    for reading in [
        r#"{"kind":"balance","available":"12.50","expires_at":5}"#,
        r#"{"kind":"quota","used":3,"expires_at":[1,2]}"#,
        r#"{"kind":"history","unit":"count"}"#,
    ] {
        assert!(
            decode_snapshot(with_reading(reading).as_bytes()).is_ok(),
            "{reading}"
        );
    }
}

#[test]
fn a_reset_without_an_expiry_is_an_invalid_document() {
    let document = format!(
        r#"{{"schema":3,"generated_at":1,"accounts":[{{"account":{{"id":"{ID}","provider":"codex","label":"x"}},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{OK},"usage":{{"resources":{{}},"resets":[{{"kind":"full","remaining":1,"usable":true}}]}}}}]}}"#
    );
    assert!(invalid(decode_details(document.as_bytes())));
}

#[test]
fn error_messages_escape_terminal_controls_from_outside_text() {
    let failed = ClientError::Failed {
        code: 2,
        stderr: "bad\u{1b}[31m\nline".into(),
    };
    let message = failed.to_string();
    assert!(!message.contains('\u{1b}') && !message.contains('\n'));
    assert!(message.starts_with("jackin failed with exit code 2: bad"));
    let timeout = ClientError::Timeout {
        after: std::time::Duration::from_millis(1500),
    };
    assert_eq!(timeout.to_string(), "jackin did not finish within 1.500s");
}
