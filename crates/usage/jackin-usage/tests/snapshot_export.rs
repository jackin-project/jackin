// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage::accounts::{
    AccountPreferences, AcquisitionMode, ConnectedAccount, UsageProvider,
};
use jackin_usage::export::snapshot_account;
use serde_json::json;
use uuid::Uuid;

#[test]
fn public_snapshot_keeps_quantities_and_excludes_credentials_inventory_and_history() {
    let account = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::Claude,
        email: None,
        email_source: None,
        label: "Work".into(),
        position: 2,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };
    let private = json!({
        "plan":"Enterprise","resources":{
            "extraUsage":{"kind":"consumption","unit":"jpy","used":0,"limit":4000,"resetsAt":null,"windowSeconds":18000,"header":"secret"},
            "rateLimitResets":{"kind":"balance","unit":"resets","available":2}},
        "resets":[{"id":"private-credit","expiresAt":40},{"id":"another","expiresAt":30}],
        "project":"private-project","history":{"byModel":{"private-name":1}},
        "planReadAt":12,"access_token":"private-token","url":"private-hub"});
    assert_eq!(
        snapshot_account(&account, Some(20), Some(&private), 620),
        json!({
            "account":{"id":account.id,"email":null,"label":"Work","provider":"claude"},
            "acquisition":"polled_api",
            "freshness":"stale",
            "fetched_at":20,
            "expires_at":620,
            "stale":true,
            "outcome":{"state":"ok"},
            "usage":{"plan":"Enterprise","resources":{
                "extraUsage":{"kind":"consumption","unit":"jpy","used":0,"limit":4000,"utilization":0.0,"window_seconds":18000},
                "rateLimitResets":{"kind":"balance","unit":"resets","available":2,"expires_at":[30,40]}}}
        })
    );
    let second = ConnectedAccount {
        id: Uuid::new_v4(),
        ..account
    };
    let missing = snapshot_account(&second, None, None, 620);
    assert_eq!(missing["account"]["id"], second.id.to_string());
    assert_eq!(missing["acquisition"], "polled_api");
    assert_eq!(missing["freshness"], "never_read");
    assert_eq!(missing["outcome"], json!({"state": "ok"}));
    assert!(missing["usage"].is_null());
    assert!(missing.get("fetched_at").is_none());
}

#[test]
fn exact_string_amounts_pass_through_the_snapshot_and_the_details_without_quotes() {
    use jackin_usage::dashboard::DashboardSettings;
    use jackin_usage::export::details_account;

    let account = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::OpenRouter,
        email: None,
        email_source: None,
        label: "Router".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };
    let snapshot = json!({
        "resources":{
            "keyLimit":{"kind":"consumption","unit":"usd","used":"25","limit":"100","remaining":"75"},
            "balance":{"kind":"balance","unit":"usd","available":"0.0000000000000000001"}},
        "period_spend":{"today":{"spend":"0.1000000000000000001","byokSpend":"0.2","tokens":3}},
        "activity":{"as_of":"2025-01-05","expected_days":1,"observed_days":1,
            "prior30Days":{"spend":"0.1000000000000000001"},
            "days":{"2025-01-05":{"totals":{"spend":"0.1000000000000000001","tokens":3},
                "by_model":{"alpha":{"spend":"0.1000000000000000001","tokens":3}}}}}
    });
    let public = snapshot_account(&account, Some(20), Some(&snapshot), 620);
    assert_eq!(
        public["usage"]["resources"],
        json!({
            "keyLimit":{"kind":"consumption","unit":"usd","used":"25","limit":"100","remaining":"75","utilization":0.25},
            "balance":{"kind":"balance","unit":"usd","available":"0.0000000000000000001"}})
    );
    let row = (account, Some(20), Some(snapshot));
    let report = serde_json::to_value(details_account(
        row,
        0,
        &DashboardSettings::default(),
        None,
        jackin_core::Timestamp(620),
    ))
    .unwrap_or_default();
    assert_eq!(
        report["usage"]["period_spend"]["today"],
        json!({"spend":"0.1000000000000000001","byokSpend":"0.2","tokens":3})
    );
    assert_eq!(
        report["usage"]["activity"]["days"]["2025-01-05"]["by_model"]["alpha"]["spend"],
        "0.1000000000000000001"
    );
    assert_eq!(
        report["usage"]["activity"]["prior30Days"]["spend"],
        "0.1000000000000000001"
    );
    let lines: Vec<String> = serde_json::from_value(report["details"].clone()).unwrap_or_default();
    assert!(
        lines
            .iter()
            .any(|line| line == "Activity · 2025-01-05 · spend 0.1000000000000000001 · tokens 3"),
        "{lines:?}"
    );
    assert!(lines.iter().all(|line| !line.contains('"')), "{lines:?}");
}

#[test]
fn stored_amount_text_is_written_in_canonical_form_and_only_amount_fields_take_text() {
    let account = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::OpenRouter,
        email: None,
        email_source: None,
        label: "Router".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };
    let snapshot = json!({
        "resources":{
            "keyLimit":{"kind":"consumption","unit":"usd","used":" +1.50 ","limit":".5e1",
                "remaining":"abc","exponent":"2","starts_at":"7","remaining_ms":"1"}}
    });
    let public = snapshot_account(&account, Some(20), Some(&snapshot), 620);
    let reading = &public["usage"]["resources"]["keyLimit"];
    assert_eq!(reading["used"], "1.5");
    assert_eq!(reading["limit"], "5");
    for absent in ["remaining", "exponent", "starts_at", "remaining_ms"] {
        assert!(reading.get(absent).is_none(), "{absent}: {reading}");
    }
}

#[test]
fn browser_snapshot_offers_and_balance_expiry_are_preserved_in_snapshot_and_details() {
    use jackin_usage::dashboard::DashboardSettings;
    use jackin_usage::export::details_account;

    let openai = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::OpenAiPlatform,
        email: None,
        email_source: None,
        label: "Platform".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::BrowserCapture,
    };
    let openai_snapshot = json!({
        "captured_at": 1_800_000_000,
        "source": "browser-snapshot",
        "resources": {
            "platformCredits": {
                "kind": "balance",
                "unit": "usd",
                "currency": "USD",
                "available": 20000.0,
                "exponent": 2,
                "label": "API credit balance",
                "expires_at": 1_802_592_000
            },
            "dataSharing": {
                "kind": "offer",
                "state": "eligible",
                "label": "Data-sharing free tokens",
                "detail": "Share inputs and outputs"
            },
            "ignored": {
                "kind": "internal",
                "unit": "usd"
            }
        }
    });
    let public_openai = snapshot_account(
        &openai,
        Some(1_800_000_000),
        Some(&openai_snapshot),
        1_800_000_100,
    );
    assert_eq!(public_openai["acquisition"], "browser_capture");
    assert_eq!(public_openai["freshness"], "fresh");
    assert_eq!(public_openai["stale"], false);
    assert_eq!(public_openai["expires_at"], 1_800_000_000 + 86_400);
    assert_eq!(
        public_openai["usage"]["resources"],
        json!({
            "platformCredits": {
                "kind": "balance",
                "label": "API credit balance",
                "unit": "usd",
                "currency": "USD",
                "available": 20000.0,
                "exponent": 2,
                "expires_at": 1_802_592_000,
                "needs_attention": false,
                "per_day": 6.67
            },
            "dataSharing": {
                "kind": "offer",
                "state": "eligible",
                "label": "Data-sharing free tokens",
                "detail": "Share inputs and outputs"
            }
        })
    );
    let details_openai = serde_json::to_value(details_account(
        (openai, Some(1_800_000_000), Some(openai_snapshot)),
        0,
        &DashboardSettings::default(),
        None,
        jackin_core::Timestamp(1_800_000_100),
    ))
    .unwrap_or_default();
    assert_eq!(
        details_openai["usage"]["resources"]["platformCredits"]["expires_at"],
        1_802_592_000
    );
    assert_eq!(
        details_openai["usage"]["resources"]["dataSharing"],
        json!({
            "kind": "offer",
            "state": "eligible",
            "label": "Data-sharing free tokens",
            "detail": "Share inputs and outputs"
        })
    );

    let google = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::GoogleCloudBilling,
        email: None,
        email_source: None,
        label: "Cloud".into(),
        position: 1,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::BrowserCapture,
    };
    let google_snapshot = json!({
        "captured_at": 1_800_000_000,
        "source": "browser-snapshot",
        "resources": {
            "cloudCredits": {
                "kind": "balance",
                "unit": "usd",
                "currency": "USD",
                "available": 30000.0,
                "exponent": 2,
                "expires_at": null
            },
            "freeTrial": {
                "kind": "offer",
                "state": "enrolled",
                "label": "Free trial upgrade",
                "value": 300.0,
                "unit": "usd",
                "expires_at": 1_805_000_000
            }
        }
    });
    let public_google = snapshot_account(
        &google,
        Some(1_800_000_000),
        Some(&google_snapshot),
        1_800_000_100,
    );
    assert!(
        public_google["usage"]["resources"]["cloudCredits"]
            .get("expires_at")
            .is_none()
    );
    assert_eq!(
        public_google["usage"]["resources"]["freeTrial"],
        json!({
            "kind": "offer",
            "state": "enrolled",
            "label": "Free trial upgrade",
            "value": 300.0,
            "unit": "usd",
            "expires_at": 1_805_000_000
        })
    );
}

#[test]
fn public_usage_and_details_export_and_sanitize_extra_usage_cap() {
    use jackin_usage::dashboard::DashboardSettings;
    use jackin_usage::export::details_account;

    let grok = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::Grok,
        email: None,
        email_source: None,
        label: "default".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };

    let with_cap = json!({
        "plan": "SuperGrok Heavy",
        "resources": {},
        "extraUsageCap": { "limit": 25.5, "unit": "usd" }
    });
    let public_with_cap = snapshot_account(&grok, Some(20), Some(&with_cap), 620);
    assert_eq!(
        public_with_cap["usage"]["extraUsageCap"],
        json!({"limit": 25.5, "unit": "usd"})
    );

    let upper_unit = json!({
        "resources": {},
        "extraUsageCap": { "limit": 50.0, "unit": "USD" }
    });
    assert_eq!(
        snapshot_account(&grok, Some(20), Some(&upper_unit), 620)["usage"]["extraUsageCap"],
        json!({"limit": 50.0, "unit": "usd"})
    );

    let missing_unit = json!({
        "resources": {},
        "extraUsageCap": { "limit": 10.0 }
    });
    assert_eq!(
        snapshot_account(&grok, Some(20), Some(&missing_unit), 620)["usage"]["extraUsageCap"],
        json!({"limit": 10.0, "unit": "usd"})
    );

    let eur_cap = json!({
        "resources": {},
        "extraUsageCap": { "limit": 25.5, "unit": "eur" }
    });
    let details_eur = serde_json::to_value(details_account(
        (grok.clone(), Some(20), Some(eur_cap)),
        0,
        &DashboardSettings::default(),
        None,
        jackin_core::Timestamp(620),
    ))
    .unwrap_or_default();
    assert_eq!(
        details_eur["usage"]["extraUsageCap"],
        json!({"limit": 25.5, "unit": "eur"})
    );
    let eur_lines: Vec<String> =
        serde_json::from_value(details_eur["details"].clone()).unwrap_or_default();
    assert!(
        eur_lines
            .iter()
            .any(|line| line == "Extra usage cap · 25.5 eur"),
        "{eur_lines:?}"
    );
    assert!(
        eur_lines
            .iter()
            .all(|line| !line.to_ascii_lowercase().contains("usd")),
        "{eur_lines:?}"
    );

    for invalid in [
        json!({ "resources": {} }),
        json!({ "resources": {}, "extraUsageCap": { "limit": -5.0, "unit": "usd" } }),
        json!({ "resources": {}, "extraUsageCap": { "limit": "25", "unit": "usd" } }),
        json!({ "resources": {}, "extraUsageCap": { "limit": 25.0, "unit": "secret@example.com" } }),
    ] {
        let public = snapshot_account(&grok, Some(20), Some(&invalid), 620);
        assert!(
            public["usage"].get("extraUsageCap").is_none(),
            "{invalid}: {public}"
        );
        let details = serde_json::to_value(details_account(
            (grok.clone(), Some(20), Some(invalid.clone())),
            0,
            &DashboardSettings::default(),
            None,
            jackin_core::Timestamp(620),
        ))
        .unwrap_or_default();
        assert!(
            details["usage"].get("extraUsageCap").is_none(),
            "{invalid}: {details}"
        );
    }
}

#[test]
fn public_usage_and_details_export_and_sanitize_key_type() {
    use jackin_usage::dashboard::DashboardSettings;
    use jackin_usage::export::details_account;

    let openrouter = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::OpenRouter,
        email: None,
        email_source: None,
        label: "Router".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };

    for (raw_key_type, expect_notice) in [("management", false), ("standard", true)] {
        let snapshot = json!({
            "plan": "Pay-as-you-go",
            "resources": {},
            "key_type": raw_key_type
        });
        let public = snapshot_account(&openrouter, Some(20), Some(&snapshot), 620);
        assert_eq!(public["usage"]["key_type"], raw_key_type);

        let details = serde_json::to_value(details_account(
            (openrouter.clone(), Some(20), Some(snapshot)),
            0,
            &DashboardSettings::default(),
            None,
            jackin_core::Timestamp(620),
        ))
        .unwrap_or_default();
        assert_eq!(details["usage"]["key_type"], raw_key_type);
        let lines: Vec<String> =
            serde_json::from_value(details["details"].clone()).unwrap_or_default();
        assert!(
            lines
                .iter()
                .any(|line| line == &format!("Key type · {raw_key_type}")),
            "{lines:?}"
        );
        let has_notice = lines
            .iter()
            .any(|line| line == "Workspace balance and activity history require a management key.");
        assert_eq!(has_notice, expect_notice, "{lines:?}");
    }

    for invalid in [
        json!({ "resources": {} }),
        json!({ "resources": {}, "key_type": null }),
        json!({ "resources": {}, "key_type": 123 }),
        json!({ "resources": {}, "key_type": "enterprise" }),
        json!({ "resources": {}, "key_type": "secret@example.com" }),
    ] {
        let public = snapshot_account(&openrouter, Some(20), Some(&invalid), 620);
        assert!(
            public["usage"].get("key_type").is_none(),
            "{invalid}: {public}"
        );
        let public_serialized = public.to_string();
        assert!(
            !public_serialized.contains("secret@example.com")
                && !public_serialized.contains("enterprise"),
            "{invalid}: {public_serialized}"
        );
        let details = serde_json::to_value(details_account(
            (openrouter.clone(), Some(20), Some(invalid.clone())),
            0,
            &DashboardSettings::default(),
            None,
            jackin_core::Timestamp(620),
        ))
        .unwrap_or_default();
        assert!(
            details["usage"].get("key_type").is_none(),
            "{invalid}: {details}"
        );
        let lines: Vec<String> =
            serde_json::from_value(details["details"].clone()).unwrap_or_default();
        assert!(
            lines.iter().all(|line| {
                !line.contains("Key type")
                    && !line.contains("Workspace balance")
                    && !line.contains("secret@example.com")
                    && !line.contains("enterprise")
            }),
            "{invalid}: {lines:?}"
        );
        let serialized = details.to_string();
        assert!(
            !serialized.contains("secret@example.com") && !serialized.contains("enterprise"),
            "{invalid}: {serialized}"
        );
    }
}

fn notice_test_account(provider: UsageProvider, label: &str) -> ConnectedAccount {
    ConnectedAccount {
        id: Uuid::new_v4(),
        provider,
        email: None,
        email_source: None,
        label: label.into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    }
}

#[test]
fn public_usage_and_details_export_sanitized_notices_with_ok_outcome_unless_refresh_failed() {
    use jackin_usage::accounts::{FailureKind, RefreshFailure};
    use jackin_usage::dashboard::DashboardSettings;
    use jackin_usage::export::details_account;

    for (provider, plan, raw_notice, expected_notice) in [
        (
            UsageProvider::Grok,
            Some("Team"),
            "Grok team accounts have no personal quota.",
            "Grok team accounts have no personal quota.",
        ),
        (
            UsageProvider::Muse,
            None,
            "No Muse Code subscription on this account.",
            "No Muse Code subscription on this account.",
        ),
        (
            UsageProvider::OpenCode,
            None,
            "No OpenCode Go subscription on this account.",
            "No OpenCode Go subscription on this account.",
        ),
        (
            UsageProvider::Grok,
            Some("Team"),
            "  Grok\u{1b}[31m team\nnotice  ",
            r"Grok\u{1b}[31m team\nnotice",
        ),
    ] {
        let acc = notice_test_account(provider, "default");
        let mut snapshot = json!({
            "resources": {},
            "notice": raw_notice,
        });
        if let Some(plan) = plan {
            snapshot["plan"] = json!(plan);
        }

        let public = snapshot_account(&acc, Some(500), Some(&snapshot), 620);
        assert_eq!(public["stale"], false, "{public}");
        assert_eq!(public["outcome"], json!({"state": "ok"}), "{public}");
        assert_eq!(public["usage"]["notice"], expected_notice, "{public}");
        assert_eq!(
            public["usage"]
                .get("plan")
                .and_then(serde_json::Value::as_str),
            plan,
            "{public}"
        );

        let details = serde_json::to_value(details_account(
            (acc.clone(), Some(500), Some(snapshot.clone())),
            0,
            &DashboardSettings::default(),
            None,
            jackin_core::Timestamp(620),
        ))
        .unwrap_or_default();
        assert_eq!(details["stale"], false, "{details}");
        assert_eq!(details["outcome"], json!({"state": "ok"}), "{details}");
        assert_eq!(details["usage"]["notice"], expected_notice, "{details}");

        let concealed = serde_json::to_value(details_account(
            (acc.clone(), Some(500), Some(snapshot.clone())),
            0,
            &DashboardSettings {
                conceal_names: true,
                ..DashboardSettings::default()
            },
            None,
            jackin_core::Timestamp(620),
        ))
        .unwrap_or_default();
        assert_eq!(concealed["account"]["label"], "Account 1", "{concealed}");
        assert!(concealed["account"]["email"].is_null(), "{concealed}");
        assert_eq!(concealed["outcome"], json!({"state": "ok"}), "{concealed}");

        let failure = RefreshFailure {
            kind: FailureKind::Limitation,
            message: "no active GLM Coding Plan".to_owned(),
            retry_at: 1_200,
            failures: 1,
            failed_at: Some(600),
        };
        let with_failure = serde_json::to_value(details_account(
            (acc, Some(500), Some(snapshot)),
            0,
            &DashboardSettings::default(),
            Some(&failure),
            jackin_core::Timestamp(620),
        ))
        .unwrap_or_default();
        assert_eq!(with_failure["stale"], true, "{with_failure}");
        assert_eq!(
            with_failure["outcome"],
            json!({
                "state": "failed",
                "kind": "limitation",
                "message": "no active GLM Coding Plan",
                "retry_at": 1_200,
                "recovery": "retry_or_wait"
            }),
            "{with_failure}"
        );
        assert_eq!(
            with_failure["usage"]["notice"], expected_notice,
            "{with_failure}"
        );
    }
}

#[test]
fn zai_limitation_failures_stay_failed_and_blank_or_invalid_notices_are_omitted() {
    use jackin_usage::accounts::{FailureKind, RefreshFailure};
    use jackin_usage::dashboard::DashboardSettings;
    use jackin_usage::export::details_account;

    let zai = notice_test_account(UsageProvider::Zai, "default");
    let zai_failure = RefreshFailure {
        kind: FailureKind::Limitation,
        message: "no active GLM Coding Plan".to_owned(),
        retry_at: 1_200,
        failures: 1,
        failed_at: Some(600),
    };
    let zai_details = serde_json::to_value(details_account(
        (zai, None, None),
        0,
        &DashboardSettings::default(),
        Some(&zai_failure),
        jackin_core::Timestamp(620),
    ))
    .unwrap_or_default();
    assert_eq!(
        zai_details["outcome"],
        json!({
            "state": "failed",
            "kind": "limitation",
            "message": "no active GLM Coding Plan",
            "retry_at": 1_200,
            "recovery": "retry_or_wait"
        })
    );

    let grok = notice_test_account(UsageProvider::Grok, "default");
    for invalid in [
        json!({ "resources": {} }),
        json!({ "resources": {}, "notice": "" }),
        json!({ "resources": {}, "notice": "   \t  " }),
        json!({ "resources": {}, "notice": null }),
        json!({ "resources": {}, "notice": 42 }),
    ] {
        let public = snapshot_account(&grok, Some(500), Some(&invalid), 620);
        assert!(
            public["usage"].get("notice").is_none(),
            "{invalid}: {public}"
        );
        assert_eq!(
            public["outcome"],
            json!({"state": "ok"}),
            "{invalid}: {public}"
        );

        let details = serde_json::to_value(details_account(
            (grok.clone(), Some(500), Some(invalid.clone())),
            0,
            &DashboardSettings::default(),
            None,
            jackin_core::Timestamp(620),
        ))
        .unwrap_or_default();
        assert!(
            details["usage"].get("notice").is_none(),
            "{invalid}: {details}"
        );
        let lines: Vec<String> =
            serde_json::from_value(details["details"].clone()).unwrap_or_default();
        assert!(
            lines.iter().any(|line| line == "No limits reported."),
            "{invalid}: {lines:?}"
        );
    }
}

#[test]
fn boundless_balance_remains_a_standard_balance_resource() {
    let account = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::Boundless,
        email: None,
        email_source: None,
        label: "Team".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };
    let snapshot = json!({
        "region":"us",
        "resources":{"balance":{"kind":"balance","unit":"usd","currency":"USD","exponent":2,"available":1234,"label":"Balance"}}
    });
    let public = snapshot_account(&account, Some(20), Some(&snapshot), 620);
    assert_eq!(public["usage"]["resources"]["balance"]["kind"], "balance");
    assert_eq!(public["usage"]["resources"]["balance"]["available"], 1234);
    assert_eq!(public["usage"]["resources"]["balance"]["label"], "Balance");
    assert!(public["usage"].get("credit_balances").is_none(), "{public}");
    assert!(public["usage"].get("expired_credits").is_none(), "{public}");
}

#[test]
fn public_usage_and_details_sanitize_resource_labels() {
    use jackin_usage::dashboard::DashboardSettings;
    use jackin_usage::export::details_account;

    let account = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::Boundless,
        email: None,
        email_source: None,
        label: "Team".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };
    let hostile = format!("{}tail", "\u{1b}[31m5h\nrefill".repeat(40));
    let snapshot = json!({
        "label": "Top\u{1b}[2J\nLabel",
        "resources": {
            "window": {
                "kind": "consumption",
                "unit": "percent",
                "limit": 100.0,
                "used": 10.0,
                "remaining": 90.0,
                "label": hostile
            }
        }
    });
    let expected_label = format!(
        "{}\\u{{1b}}[31m5h\\nre",
        "\\u{1b}[31m5h\\nrefill".repeat(12)
    );
    let public = snapshot_account(&account, Some(20), Some(&snapshot), 620);
    assert!(public["usage"].get("label").is_none(), "{public}");
    let public_label = public["usage"]["resources"]["window"]["label"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(public_label, expected_label.as_str());
    assert_eq!(public_label.len(), 256);
    assert!(!public_label.contains(['\u{1b}', '\n']));
    let details = serde_json::to_value(details_account(
        (account, Some(20), Some(snapshot)),
        0,
        &DashboardSettings::default(),
        None,
        jackin_core::Timestamp(620),
    ))
    .unwrap_or_default();
    let details_label = details["usage"]["resources"]["window"]["label"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(details_label, expected_label.as_str());
    let root_label = details["usage"]["label"].as_str().unwrap_or_default();
    assert_eq!(root_label, "Top\\u{1b}[2J\\nLabel");
    assert_eq!(root_label.len(), 19);
    assert!(!root_label.contains(['\u{1b}', '\n']));
}
