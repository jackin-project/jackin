// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_client::{
    ClientError, ProviderId, SUPPORTED_SCHEMA, decode_details, decode_snapshot,
};

const USAGE: &str = include_str!("fixtures/usage.json");
const DETAILS: &str = include_str!("fixtures/details.json");

fn with_schema(document: &str, schema: u32) -> String {
    document.replacen("\"schema\": 4", &format!("\"schema\": {schema}"), 1)
}

fn invalid(result: Result<impl std::fmt::Debug, ClientError>) -> bool {
    matches!(result, Err(ClientError::InvalidDocument { .. }))
}

#[test]
fn supported_schema_is_four() {
    assert_eq!(SUPPORTED_SCHEMA, 4);
}

#[test]
fn other_schemas_are_rejected_by_both_decoders() {
    for found in [2, 3, 5] {
        let expected = Some(ClientError::SchemaMismatch { found, expected: 4 });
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
    let future = br#"{"schema":5,"generated_at":"not a number","accounts":{"shape":"changed"}}"#;
    assert_eq!(
        decode_snapshot(future).err(),
        Some(ClientError::SchemaMismatch {
            found: 5,
            expected: 4
        })
    );
    assert_eq!(
        decode_details(future).err(),
        Some(ClientError::SchemaMismatch {
            found: 5,
            expected: 4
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
    assert!(invalid(decode_snapshot(br#"{"schema":"4","accounts":[]}"#)));
    assert!(invalid(decode_snapshot(br#"{"schema":-4,"accounts":[]}"#)));
}

fn one_account(account_id: &str, provider: &str, outcome: &str) -> String {
    format!(
        r#"{{"schema":4,"generated_at":1,"accounts":[{{"account":{{"id":"{account_id}","provider":"{provider}","label":"x"}},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{outcome},"usage":null}}]}}"#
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
fn provider_id_accepts_only_lowercase_alphanumerics_and_inner_dashes_up_to_forty() {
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
    for bad in [
        "",
        "Claude",
        "a_b",
        "a b",
        "é",
        "-x",
        "-",
        "--help",
        &"a".repeat(41),
    ] {
        assert!(invalid(ProviderId::parse(bad)), "{bad:?}");
    }
}

fn with_reading(reading: &str) -> String {
    format!(
        r#"{{"schema":4,"generated_at":1,"accounts":[{{"account":{{"id":"{ID}","provider":"claude","label":"x"}},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{OK},"usage":{{"resources":{{"r":{reading}}}}}}}]}}"#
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
fn a_reset_without_an_expiry_decodes_with_no_expiry() -> Result<(), ClientError> {
    let document = format!(
        r#"{{"schema":4,"generated_at":1,"accounts":[{{"account":{{"id":"{ID}","provider":"codex","label":"x"}},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{OK},"usage":{{"resources":{{}},"resets":[{{"kind":"full","remaining":1,"usable":true}}]}}}}]}}"#
    );
    let details = decode_details(document.as_bytes())?;
    let grants = &details
        .first()
        .ok_or_else(|| ClientError::Internal {
            detail: "no account decoded".into(),
        })?
        .resets;
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].expires_at, None);
    assert_eq!(grants[0].kind, "full");
    assert_eq!(grants[0].remaining, 1);
    assert!(grants[0].usable);
    Ok(())
}

#[test]
fn a_reset_without_an_expiry_does_not_hide_the_other_resets() -> Result<(), ClientError> {
    let document = format!(
        r#"{{"schema":4,"generated_at":1,"accounts":[{{"account":{{"id":"{ID}","provider":"claude","label":"x"}},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{OK},"usage":{{"resources":{{}},"resets":[{{"kind":"weekly","remaining":2,"usable":true}},{{"kind":"full","remaining":1,"usable":false,"expiresAt":99}}]}}}}]}}"#
    );
    let details = decode_details(document.as_bytes())?;
    let expiries: Vec<_> = details
        .iter()
        .flat_map(|d| &d.resets)
        .map(|g| {
            (
                g.number,
                g.expires_at.map(jackin_usage_client::UnixSeconds::get),
            )
        })
        .collect();
    assert_eq!(expiries, vec![(1, None), (2, Some(99))]);
    Ok(())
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

#[test]
fn error_messages_escape_bidi_and_other_format_controls() {
    for (c, escaped) in [
        ('\u{061c}', "\\u{61c}"),
        ('\u{200e}', "\\u{200e}"),
        ('\u{200f}', "\\u{200f}"),
        ('\u{202a}', "\\u{202a}"),
        ('\u{202b}', "\\u{202b}"),
        ('\u{202c}', "\\u{202c}"),
        ('\u{202d}', "\\u{202d}"),
        ('\u{202e}', "\\u{202e}"),
        ('\u{2066}', "\\u{2066}"),
        ('\u{2067}', "\\u{2067}"),
        ('\u{2068}', "\\u{2068}"),
        ('\u{2069}', "\\u{2069}"),
        ('\u{feff}', "\\u{feff}"),
    ] {
        let message = ClientError::Failed {
            code: 1,
            stderr: format!("abc{c}def"),
        }
        .to_string();
        assert_eq!(
            message,
            format!("jackin failed with exit code 1: abc{escaped}def")
        );
    }
    let path = ClientError::NotExecutable {
        path: "/bin/x\u{202e}gpj".into(),
        reason: "r\u{2066}".into(),
    }
    .to_string();
    assert!(
        !path.contains('\u{202e}') && !path.contains('\u{2066}'),
        "{path}"
    );
}

#[test]
fn unknown_reading_kinds_are_tolerated_whatever_their_field_types() {
    for reading in [
        r#"{"kind":"history","status":3}"#,
        r#"{"kind":"history","used":{"nested":[1,2]},"expires_at":"soon","rolled_over":"yes"}"#,
        r#"{"kind":"history","utilization":"high","exponent":"two","resets_at":null}"#,
        r#"{"kind":"history","unit":7,"label":[],"currency":false}"#,
    ] {
        let decoded = decode_snapshot(with_reading(reading).as_bytes());
        let kind = decoded
            .ok()
            .and_then(|s| s.accounts.into_iter().next())
            .and_then(|a| a.usage)
            .and_then(|u| u.resources.into_iter().next())
            .map(|r| r.reading);
        assert_eq!(
            kind,
            Some(jackin_usage_client::Reading::Unknown {
                kind: "history".into()
            }),
            "{reading}"
        );
    }
}

#[test]
fn a_reading_without_a_string_kind_is_still_invalid() {
    for reading in [r#"{"status":3}"#, r#"{"kind":5}"#, "[]", r#""quota""#] {
        assert!(
            invalid(decode_snapshot(with_reading(reading).as_bytes())),
            "{reading}"
        );
    }
}

#[test]
fn known_kinds_keep_strict_field_types() {
    for reading in [
        r#"{"kind":"consumption","status":3}"#,
        r#"{"kind":"offer","label":4}"#,
        r#"{"kind":"amount","exponent":"2"}"#,
    ] {
        assert!(
            invalid(decode_snapshot(with_reading(reading).as_bytes())),
            "{reading}"
        );
    }
}

#[test]
fn error_messages_escape_invisible_characters_the_standard_library_escapes() {
    for (c, escaped) in [
        ('\u{200b}', "\\u{200b}"),
        ('\u{2060}', "\\u{2060}"),
        ('\u{e0041}', "\\u{e0041}"),
        ('\u{ad}', "\\u{ad}"),
        ('\u{2028}', "\\u{2028}"),
        ('\u{202e}', "\\u{202e}"),
        ('\u{feff}', "\\u{feff}"),
    ] {
        let message = ClientError::Failed {
            code: 1,
            stderr: format!("abc{c}def"),
        }
        .to_string();
        assert_eq!(
            message,
            format!("jackin failed with exit code 1: abc{escaped}def")
        );
    }
}

#[test]
fn error_messages_keep_ordinary_text_readable() {
    let message = ClientError::Failed {
        code: 1,
        stderr: "caf\u{e9} \u{4e2d}\u{6587} it's \"x\" a b".into(),
    }
    .to_string();
    assert_eq!(
        message,
        "jackin failed with exit code 1: caf\u{e9} \u{4e2d}\u{6587} it's \"x\" a b"
    );
}

#[test]
fn a_reading_that_repeats_a_key_is_an_invalid_document() {
    for reading in [
        r#"{"kind":"quota","used":1,"kind":"history"}"#,
        r#"{"kind":"history","kind":"quota","used":1}"#,
        r#"{"kind":"history","note":1,"note":2}"#,
    ] {
        assert!(
            invalid(decode_snapshot(with_reading(reading).as_bytes())),
            "{reading}"
        );
    }
}

#[test]
fn a_repeated_key_error_does_not_echo_the_document() {
    let reading = r#"{"kind":"quota","kind":"history","used":"SECRETVALUE"}"#;
    let message = match decode_snapshot(with_reading(reading).as_bytes()) {
        Err(error) => error.to_string(),
        Ok(_) => String::new(),
    };
    assert!(message.contains("repeats a key"), "{message}");
    assert!(!message.contains("SECRETVALUE"), "{message}");
}

fn with_details_usage(usage: &str) -> String {
    format!(
        r#"{{"schema":4,"generated_at":1,"accounts":[{{"account":{{"id":"{ID}","provider":"openrouter","label":"x"}},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{OK},"usage":{usage}}}]}}"#
    )
}

#[test]
fn malformed_details_usage_fields_are_invalid_documents() {
    for usage in [
        r#"{"resources":{},"extraUsageCap":{"limit":50}}"#,
        r#"{"resources":{},"extraUsageCap":{"unit":"usd"}}"#,
        r#"{"resources":{},"extraUsageCap":{"limit":"50","unit":"usd"}}"#,
        r#"{"resources":{},"extraUsageCap":{"limit":true,"unit":"usd"}}"#,
        r#"{"resources":{},"extraUsageCap":{"limit":50,"unit":123}}"#,
        r#"{"resources":{},"activity":{"prior30Days":{"spend":"abc"}}}"#,
        r#"{"resources":{},"activity":{"prior30Days":{"spend":"inf"}}}"#,
        r#"{"resources":{},"activity":{"yesterday":{"totals":{"tokens":"abc"}}}}"#,
        r#"{"resources":{},"activity":{"days":{"2026-12-10":{"totals":{"tokens":"inf"}}}}}"#,
        r#"{"resources":{},"activity":{"days":{"2026-12-10":{"by_model":{"m":{"tokens":"bad"}}}}}}"#,
        r#"{"resources":{},"activity":{"expected_days":-1}}"#,
        r#"{"resources":{},"activity":{"observed_days":1.5}}"#,
        r#"{"resources":{},"activity":{"as_of":20261210}}"#,
        r#"{"resources":{},"activity":{"days":null}}"#,
        r#"{"resources":{},"notice":42}"#,
        r#"{"resources":{},"key_type":99}"#,
    ] {
        assert!(
            invalid(decode_details(with_details_usage(usage).as_bytes())),
            "{usage}"
        );
    }
}
