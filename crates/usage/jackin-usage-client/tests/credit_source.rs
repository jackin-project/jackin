// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_client::{ClientError, Reading, SUPPORTED_SCHEMA, decode_snapshot};
use serde_json::json;

#[test]
fn credit_source_decodes_and_rejects_non_string_values() -> Result<(), ClientError> {
    let valid = serde_json::to_vec(&json!({
        "schema": SUPPORTED_SCHEMA,
        "generated_at": 1_800_000_000,
        "accounts": [{
            "account": {
                "id": "00000000-0000-4000-8000-000000000026",
                "provider": "anthropic-platform",
                "email": null,
                "label": "Console"
            },
            "acquisition": "browser_capture",
            "freshness": "fresh",
            "stale": false,
            "fetched_at": 1_800_000_000,
            "expires_at": 1_800_086_400,
            "outcome": {"state": "ok"},
            "usage": {
                "resources": {
                    "platformCredits": {
                        "kind": "balance",
                        "unit": "usd",
                        "currency": "USD",
                        "available": 14000,
                        "exponent": 2,
                        "credit_source": "profile + admin API estimate"
                    }
                }
            }
        }]
    }))
    .map_err(|err| ClientError::Internal {
        detail: err.to_string(),
    })?;
    let snapshot = decode_snapshot(&valid)?;
    let Reading::Balance(balance) = &snapshot.accounts[0]
        .usage
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing usage".into(),
        })?
        .resources[0]
        .reading
    else {
        return Err(ClientError::Internal {
            detail: "expected balance reading".into(),
        });
    };
    assert_eq!(
        balance.credit_source.as_deref(),
        Some("profile + admin API estimate")
    );

    let invalid = serde_json::to_vec(&json!({
        "schema": SUPPORTED_SCHEMA,
        "generated_at": 1_800_000_000,
        "accounts": [{
            "account": {
                "id": "00000000-0000-4000-8000-000000000026",
                "provider": "anthropic-platform",
                "email": null,
                "label": "Console"
            },
            "acquisition": "browser_capture",
            "freshness": "fresh",
            "stale": false,
            "fetched_at": 1_800_000_000,
            "expires_at": 1_800_086_400,
            "outcome": {"state": "ok"},
            "usage": {
                "resources": {
                    "platformCredits": {
                        "kind": "balance",
                        "unit": "usd",
                        "currency": "USD",
                        "available": 14000,
                        "exponent": 2,
                        "credit_source": 42
                    }
                }
            }
        }]
    }))
    .map_err(|err| ClientError::Internal {
        detail: err.to_string(),
    })?;
    assert!(matches!(
        decode_snapshot(&invalid),
        Err(ClientError::InvalidDocument { .. })
    ));
    Ok(())
}
