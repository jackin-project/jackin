// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod restored_extraction_regressions {
    use std::error::Error;

    use jackin_usage::browser_capture::extract::{
        AuthGate, CapturedResponse, ExtractOutcome, PageSnapshot, detect_auth_or_challenge,
        extract_google_cloud_billing, extract_openai_platform,
    };
    use serde_json::{Value, json};

    type Result<T> = std::result::Result<T, Box<dyn Error>>;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    #[test]
    fn pure_extractors_handle_openai_positive_and_negative_cases() -> Result<()> {
        let openai_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\n$150.25\nExpires May 15, 2027".to_owned(),
        };
        let credit_resp = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: Some("org-alpha".to_owned()),
            body: json!({
                "total_available": 150.25,
                "grants": {
                    "data": [
                        {"grant_amount": 100.0, "used_amount": 100.0, "expires_at": NOW + 5 * DAY},
                        {"grant_amount": 200.0, "used_amount": 49.75, "expires_at": NOW + 40 * DAY},
                        {"grant_amount": 50.0, "used_amount": 0.0, "expires_at": NOW + 20 * DAY}
                    ]
                }
            })
            .to_string(),
        };
        let sharing_resp = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/data_sharing/status".to_owned(),
            status: 200,
            request_org_header: Some("org-alpha".to_owned()),
            body: json!({"state": "eligible", "detail": "Share prompts for free tokens"})
                .to_string(),
        };
        let ExtractOutcome::Ready(bytes) = extract_openai_platform(
            "org-alpha",
            &openai_page,
            &[credit_resp.clone(), sharing_resp],
            &["org-alpha".to_owned()],
            NOW,
        ) else {
            return Err("expected ready OpenAI JSON extraction".into());
        };
        let parsed: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(parsed["balance"]["available_minor"], 15025.0);
        assert_eq!(parsed["balance"]["currency"], "USD");
        assert_eq!(parsed["balance"]["expires_at"], NOW + 20 * DAY);
        assert_eq!(parsed["offer"]["kind"], "data-sharing");
        assert_eq!(parsed["offer"]["state"], "eligible");

        let dom_only_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "org-alpha\nCredit balance\n$42.50\nExpires May 15, 2027".to_owned(),
        };
        let ExtractOutcome::Ready(dom_bytes) =
            extract_openai_platform("org-alpha", &dom_only_page, &[], &[], NOW)
        else {
            return Err("expected OpenAI DOM fallback".into());
        };
        let dom_parsed: Value = serde_json::from_slice(&dom_bytes)?;
        assert_eq!(dom_parsed["balance"]["available_minor"], 4250.0);
        assert!(dom_parsed["balance"]["expires_at"].as_i64().is_some());

        let card_expiry_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "org-alpha\nCredit balance\n$42.50\nPayment method\nCard expires on 2028-05-01"
                .to_owned(),
        };
        let ExtractOutcome::Ready(card_bytes) =
            extract_openai_platform("org-alpha", &card_expiry_page, &[], &[], NOW)
        else {
            return Err("expected OpenAI DOM fallback without card expiry".into());
        };
        let card_parsed: Value = serde_json::from_slice(&card_bytes)?;
        assert_eq!(card_parsed["balance"]["available_minor"], 4250.0);
        assert!(card_parsed["balance"]["expires_at"].is_null());

        let headline_only_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/credit-grants"
                .to_owned(),
            title: "Credit grants".to_owned(),
            text: "org-alpha\nCredit balance\n$42.50".to_owned(),
        };
        let ExtractOutcome::Ready(headline_bytes) =
            extract_openai_platform("org-alpha", &headline_only_page, &[], &[], NOW)
        else {
            return Err("expected headline-only OpenAI DOM balance".into());
        };
        let headline: Value = serde_json::from_slice(&headline_bytes)?;
        assert_eq!(headline["grants_verified"], false);
        let grants_page = PageSnapshot {
            text: "org-alpha\nCredit balance\n$42.50\nGrant expires May 15, 2027".to_owned(),
            ..headline_only_page.clone()
        };
        let ExtractOutcome::Ready(grants_bytes) =
            extract_openai_platform("org-alpha", &grants_page, &[], &[], NOW)
        else {
            return Err("expected OpenAI DOM grant expiry row".into());
        };
        let grants: Value = serde_json::from_slice(&grants_bytes)?;
        assert_eq!(grants["grants_verified"], true);

        assert!(matches!(
            extract_openai_platform("org-alpha", &openai_page, &[], &[], NOW),
            ExtractOutcome::Pending
        ));
        let mut credit_resp_beta = credit_resp;
        credit_resp_beta.request_org_header = Some("org-beta".to_owned());
        assert!(matches!(
            extract_openai_platform(
                "org-alpha",
                &openai_page,
                &[credit_resp_beta],
                &["org-beta".to_owned()],
                NOW,
            ),
            ExtractOutcome::IdentityMismatch { .. }
        ));

        Ok(())
    }

    #[test]
    fn openai_data_sharing_api_preserves_offer_value_and_unit() -> Result<()> {
        let page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\n$20.00".to_owned(),
        };
        let grants = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: Some("org-alpha".to_owned()),
            body: json!({"total_available": 20.0}).to_string(),
        };
        let offer = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/data_sharing/status".to_owned(),
            status: 200,
            request_org_header: Some("org-alpha".to_owned()),
            body: json!({"state": "eligible", "value": 1_000_000, "unit": "tokens"}).to_string(),
        };
        let ExtractOutcome::Ready(bytes) = extract_openai_platform(
            "org-alpha",
            &page,
            &[grants, offer],
            &["org-alpha".to_owned()],
            NOW,
        ) else {
            return Err("expected OpenAI data-sharing extraction".into());
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(value["offer"]["value"], 1_000_000.0);
        assert_eq!(value["offer"]["unit"], "tokens");
        Ok(())
    }
    #[test]
    fn pure_gcp_extractor_and_auth_gate_cases() -> Result<()> {
        let gcp_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Free Trial credit remaining\nS$400.50\n30 days remaining".to_owned(),
        };
        let gcp_xssi = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: format!(
                ")]}}'\n{}",
                json!({
                    "currencyCode": "JPY",
                    "remainingAmount": 45000.0,
                    "expiresAt": NOW + 60 * DAY,
                    "trialActive": false
                })
            ),
        };
        let ExtractOutcome::Ready(gcp_json_bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_page, &[gcp_xssi], NOW)
        else {
            return Err("expected GCP XSSI JSON extraction".into());
        };
        let gcp_json: Value = serde_json::from_slice(&gcp_json_bytes)?;
        assert_eq!(gcp_json["balance"]["currency"], "JPY");
        assert_eq!(gcp_json["balance"]["available_minor"], 45000.0);
        assert_eq!(gcp_json["trial_active"], false);
        assert!(gcp_json.get("offer").is_none());

        let ExtractOutcome::Ready(gcp_dom_bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_page, &[], NOW)
        else {
            return Err("expected GCP DOM fallback".into());
        };
        let gcp_dom: Value = serde_json::from_slice(&gcp_dom_bytes)?;
        assert_eq!(gcp_dom["balance"]["currency"], "SGD");
        assert_eq!(gcp_dom["balance"]["available_minor"], 40050.0);
        assert_eq!(gcp_dom["balance"]["expires_at"], NOW + 30 * DAY);
        assert_eq!(gcp_dom["trial_active"], true);
        assert_eq!(gcp_dom["offer"]["kind"], "free-trial-upgrade");

        let gcp_card_expiry_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\nUS$42.00\nPayment method\nCard expires on 2028-05-01".to_owned(),
        };
        let ExtractOutcome::Ready(gcp_card_bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_card_expiry_page, &[], NOW)
        else {
            return Err("expected GCP DOM fallback without card expiry".into());
        };
        let gcp_card: Value = serde_json::from_slice(&gcp_card_bytes)?;
        assert_eq!(gcp_card["balance"]["available_minor"], 4200.0);
        assert!(gcp_card["balance"]["expires_at"].is_null());

        let bare_dollar_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Cloud credit balance\n$300.00 remaining".to_owned(),
        };
        assert!(matches!(
            extract_google_cloud_billing("012345-ABCDEF-678901", &bare_dollar_page, &[], NOW),
            ExtractOutcome::ParseError(_)
        ));

        let wrong_id_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/999999-OTHER-000000".to_owned(),
            title: "Billing".to_owned(),
            text: "Cloud credit balance US$100.00".to_owned(),
        };
        assert!(matches!(
            extract_google_cloud_billing("012345-ABCDEF-678901", &wrong_id_page, &[], NOW),
            ExtractOutcome::IdentityMismatch { .. }
        ));

        let picker_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing".to_owned(),
            title: "Billing".to_owned(),
            text: "Select a billing account".to_owned(),
        };
        assert!(matches!(
            extract_google_cloud_billing("012345-ABCDEF-678901", &picker_page, &[], NOW),
            ExtractOutcome::AuthRequired(_)
        ));

        assert!(matches!(
            detect_auth_or_challenge(&PageSnapshot {
                url: "https://platform.openai.com/".to_owned(),
                title: "Just a moment...".to_owned(),
                text: "cf-turnstile".to_owned(),
            }),
            AuthGate::Challenge(_)
        ));
        assert!(matches!(
            detect_auth_or_challenge(&PageSnapshot {
                url: "https://accounts.google.com/ServiceLogin".to_owned(),
                title: "Sign in".to_owned(),
                text: String::new(),
            }),
            AuthGate::LoginRequired(_)
        ));
        assert!(matches!(
            detect_auth_or_challenge(&PageSnapshot {
                url: "https://auth.openai.com/u/login".to_owned(),
                title: "Log in".to_owned(),
                text: String::new(),
            }),
            AuthGate::LoginRequired(_)
        ));
        Ok(())
    }
    #[test]
    fn pure_space_grouped_and_line_boundary_amount_cases() -> Result<()> {
        for (snippet, expected_currency, expected_minor) in [
            ("Credit balance\nEUR 1\u{202F}234,56\n", "EUR", 123_456.0),
            ("Credit balance\nEUR 1\u{00A0}234,56\n", "EUR", 123_456.0),
            ("Credit balance\nUSD 1 234.56\n", "USD", 123_456.0),
            ("Credit balance\nUSD 1 234\n", "USD", 123_400.0),
            ("Credit balance\n1\u{202F}234,56 EUR\n", "EUR", 123_456.0),
            (
                "Free Trial credit remaining\nS$400\n120 days remaining",
                "SGD",
                40_000.0,
            ),
            (
                "Credit balance\nUSD 300\n365 days remaining",
                "USD",
                30_000.0,
            ),
            (
                "Credit balance\nUSD 1 234\n365 days remaining",
                "USD",
                123_400.0,
            ),
            (
                "Free Trial credit remaining\nS$400\n30 days remaining",
                "SGD",
                40_000.0,
            ),
            ("Credit balance\nUSD 100\n2027-05-01", "USD", 10_000.0),
            ("Credit balance\nUSD 100 2027", "USD", 10_000.0),
            (
                "Credit balance\nUSD 300 365 days remaining",
                "USD",
                30_000.0,
            ),
            (
                "Credit balance\nExpires May 15, 2027\n300 EUR",
                "EUR",
                30_000.0,
            ),
            (
                "Credit balance\nExpires 2027-05-15\n500 EUR",
                "EUR",
                50_000.0,
            ),
            (
                "Credit balance\nExpires 15 Dec 2027\n100 USD",
                "USD",
                10_000.0,
            ),
            ("Total - Credit balance\nUS$42.00", "USD", 4_200.0),
            ("Credit balance\n$42.00 USD\n", "USD", 4_200.0),
            ("Total - Credit balance\nUS$42.00 USD", "USD", 4_200.0),
        ] {
            let grouped_page = PageSnapshot {
                url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
                title: "Billing".to_owned(),
                text: snippet.to_owned(),
            };
            let ExtractOutcome::Ready(grouped_bytes) =
                extract_google_cloud_billing("012345-ABCDEF-678901", &grouped_page, &[], NOW)
            else {
                return Err(format!("expected grouped amount extraction for {snippet:?}").into());
            };
            let grouped: Value = serde_json::from_slice(&grouped_bytes)?;
            assert_eq!(grouped["balance"]["currency"], expected_currency);
            assert_eq!(grouped["balance"]["available_minor"], expected_minor);
        }

        let openai_int_days_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Organization org-days\nCredit balance\n$100\n30 days remaining".to_owned(),
        };
        let ExtractOutcome::Ready(openai_int_days_bytes) =
            extract_openai_platform("org-days", &openai_int_days_page, &[], &[], NOW)
        else {
            return Err("expected OpenAI integer balance with days remaining".into());
        };
        let openai_int_days: Value = serde_json::from_slice(&openai_int_days_bytes)?;
        assert_eq!(openai_int_days["balance"]["available_minor"], 10_000.0);

        for malformed in [
            "Credit balance\nEUR 1 23\n",
            "Credit balance\nEUR 1\u{202F}23\n",
            "Credit balance\nUSD 0 500\n",
            "Credit balance\nUSD 1 234.567\n",
            "Credit balance\n1 23 EUR\n",
            "Credit balance\n100.50 2027 EUR\n",
            "Credit balance\n-US$42.00\n",
            "Credit balance\n\u{2212}US$42.00\n",
            "Credit balance\n-42.00 USD\n",
            "Credit balance\n-$42.00\n",
            "Credit balance\nUS$-42.00\n",
            "Credit balance\n(US$42.00)\n",
            "Credit balance\n(42.00 USD)\n",
            "Credit balance\n-$42.00 USD\n",
            "Credit balance\n-US$42.00 USD\n",
            "Credit balance\n($42.00 USD)\n",
            "Credit balance\n(US$42.00 USD)\n",
            "Credit balance\n-€42.00 EUR\n",
            "Credit balance\n(€42.00 EUR)\n",
        ] {
            let bad_page = PageSnapshot {
                url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
                title: "Billing".to_owned(),
                text: malformed.to_owned(),
            };
            assert!(
                matches!(
                    extract_google_cloud_billing("012345-ABCDEF-678901", &bad_page, &[], NOW),
                    ExtractOutcome::Pending | ExtractOutcome::ParseError(_)
                ),
                "malformed amount should not be truncated: {malformed:?}"
            );
        }

        for neg_openai in [
            "Organization org-neg\nCredit balance\n-$42.00\n",
            "Organization org-neg\nCredit balance\n($42.00)\n",
            "Organization org-neg\nCredit balance\n$-42.00\n",
        ] {
            let page = PageSnapshot {
                url: "https://platform.openai.com/settings/organization/billing/overview"
                    .to_owned(),
                title: "Billing".to_owned(),
                text: neg_openai.to_owned(),
            };
            assert!(
                matches!(
                    extract_openai_platform("org-neg", &page, &[], &[], NOW),
                    ExtractOutcome::Pending | ExtractOutcome::ParseError(_)
                ),
                "negative OpenAI balance must be rejected: {neg_openai:?}"
            );
        }
        Ok(())
    }
    #[test]
    fn security_regressions_host_spoof_cross_org_currency_and_expiry_scan() -> Result<()> {
        let openai_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Loading".to_owned(),
        };
        let evil_resp = CapturedResponse {
            url: "https://api.openai.com.evil.example/v1/dashboard/billing/credit_grants"
                .to_owned(),
            status: 200,
            request_org_header: Some("org-alpha".to_owned()),
            body: json!({"total_available": 999.0}).to_string(),
        };
        assert_eq!(
            extract_openai_platform(
                "org-alpha",
                &openai_page,
                &[evil_resp],
                &["org-alpha".to_owned()],
                NOW,
            ),
            ExtractOutcome::Pending
        );

        let wrong_org_resp = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: Some("org-wrong".to_owned()),
            body: json!({"total_available": 10.0}).to_string(),
        };
        assert_eq!(
            extract_openai_platform(
                "org-right",
                &openai_page,
                &[wrong_org_resp],
                &["org-wrong".to_owned(), "org-right".to_owned()],
                NOW,
            ),
            ExtractOutcome::IdentityMismatch {
                observed: "org-wrong".to_owned()
            }
        );

        let switcher_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Switch org: org-alpha org-beta\nCredit balance\n$50.00".to_owned(),
        };
        assert!(matches!(
            extract_openai_platform("org-alpha", &switcher_page, &[], &[], NOW),
            ExtractOutcome::IdentityMismatch { .. }
        ));

        let openai_loading_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "org-alpha\nCredit balance\nLoading...\nCost this month\nUS$42.00".to_owned(),
        };
        assert_eq!(
            extract_openai_platform("org-alpha", &openai_loading_page, &[], &[], NOW),
            ExtractOutcome::Pending
        );

        let cad_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Trial expires soon\nCloud credit balance CA$100.00\nExpires May 15, 2027"
                .to_owned(),
        };
        let ExtractOutcome::Ready(cad_bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &cad_page, &[], NOW)
        else {
            return Err("expected CA$ extraction".into());
        };
        let cad: Value = serde_json::from_slice(&cad_bytes)?;
        assert_eq!(cad["balance"]["currency"], "CAD");
        assert_eq!(cad["balance"]["available_minor"], 10000.0);
        assert!(cad["balance"]["expires_at"].as_i64().is_some());

        let aus_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Cloud credit balance AUS$250.00".to_owned(),
        };
        let ExtractOutcome::Ready(aus_bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &aus_page, &[], NOW)
        else {
            return Err("expected AUS$ extraction".into());
        };
        let aus: Value = serde_json::from_slice(&aus_bytes)?;
        assert_eq!(aus["balance"]["currency"], "AUD");
        assert_eq!(aus["balance"]["available_minor"], 25000.0);

        let gcp_valid = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"currencyCode": "USD", "units": "123", "nanos": 500_000_000}).to_string(),
        };
        let gcp_trailing_meta = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/alerts"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"alerts": []}).to_string(),
        };
        let ExtractOutcome::Ready(meta_bytes) = extract_google_cloud_billing(
            "012345-ABCDEF-678901",
            &cad_page,
            &[gcp_valid, gcp_trailing_meta],
            NOW,
        ) else {
            return Err("expected trailing metadata response to be skipped".into());
        };
        let meta: Value = serde_json::from_slice(&meta_bytes)?;
        assert_eq!(meta["balance"]["currency"], "USD");
        assert_eq!(meta["balance"]["available_minor"], 12350.0);

        Ok(())
    }
    #[test]
    fn gcp_network_binding_localized_decimals_and_balance_window_scoping() -> Result<()> {
        let empty_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\nLoading...\n\nBilling details\nCost this month\nUS$42.00"
                .to_owned(),
        };
        let other_account_resp = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/999999-OTHER1-000000/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"currencyCode": "USD", "remainingAmount": 500.0}).to_string(),
        };
        assert_eq!(
            extract_google_cloud_billing(
                "012345-ABCDEF-678901",
                &empty_page,
                &[other_account_resp],
                NOW,
            ),
            ExtractOutcome::Pending
        );

        let cases = [
            ("Credit balance\nEUR 300,00", "EUR", 30000.0),
            ("Credit balance\nEUR 1.234,56", "EUR", 123456.0),
            ("Credit balance\nUS$1,234.56", "USD", 123456.0),
        ];
        for (text, expected_currency, expected_minor) in cases {
            let page = PageSnapshot {
                url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
                title: "Billing".to_owned(),
                text: text.to_owned(),
            };
            let ExtractOutcome::Ready(bytes) =
                extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[], NOW)
            else {
                return Err(format!("expected Ready for {text}").into());
            };
            let parsed: Value = serde_json::from_slice(&bytes)?;
            assert_eq!(parsed["balance"]["currency"], expected_currency, "{text}");
            assert_eq!(
                parsed["balance"]["available_minor"], expected_minor,
                "{text}"
            );
        }

        let malformed_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\nUS$1,234,56".to_owned(),
        };
        assert_eq!(
            extract_google_cloud_billing("012345-ABCDEF-678901", &malformed_page, &[], NOW),
            ExtractOutcome::Pending
        );

        let leading_zero_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\nEUR 0,500".to_owned(),
        };
        assert_eq!(
            extract_google_cloud_billing("012345-ABCDEF-678901", &leading_zero_page, &[], NOW),
            ExtractOutcome::Pending
        );

        let multi_dot_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\nEUR 1.000.000".to_owned(),
        };
        let ExtractOutcome::Ready(multi_dot_bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &multi_dot_page, &[], NOW)
        else {
            return Err("expected Ready for EUR 1.000.000".into());
        };
        let multi_dot: Value = serde_json::from_slice(&multi_dot_bytes)?;
        assert_eq!(multi_dot["balance"]["currency"], "EUR");
        assert_eq!(multi_dot["balance"]["available_minor"], 100_000_000.0);

        let nav_before_card_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Overview\nCredits\nPayment overview\nAccount management\nCredit card ending 1234\n\nCredit balance\nUS$300.00".to_owned(),
    };
        let ExtractOutcome::Ready(nav_bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &nav_before_card_page, &[], NOW)
        else {
            return Err("expected Ready when Credits nav precedes Credit balance card".into());
        };
        let nav: Value = serde_json::from_slice(&nav_bytes)?;
        assert_eq!(nav["balance"]["currency"], "USD");
        assert_eq!(nav["balance"]["available_minor"], 30000.0);
        Ok(())
    }
    #[test]
    fn openai_multi_org_non_default_and_billing_organization_endpoints() -> Result<()> {
        let page_without_org_in_text = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\n$88.50\nAuto-recharge is off".to_owned(),
        };
        let orgs_resp = CapturedResponse {
            url: "https://api.openai.com/v1/organizations".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "data": [
                    {"id": "org-personal", "is_default": true},
                    {"id": "org-work", "is_default": false}
                ]
            })
            .to_string(),
        };
        let me_resp = CapturedResponse {
            url: "https://api.openai.com/v1/me".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "default_org": "org-personal",
                "orgs": {
                    "data": [
                        {"id": "org-personal", "is_default": true},
                        {"id": "org-work", "is_default": false}
                    ]
                }
            })
            .to_string(),
        };
        let org_detail_resp = CapturedResponse {
            url: "https://api.openai.com/v1/organization".to_owned(),
            status: 200,
            request_org_header: Some("org-work".to_owned()),
            body: json!({"id": "org-work", "object": "organization"}).to_string(),
        };
        let billing_resp = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_summary".to_owned(),
            status: 200,
            request_org_header: Some("org-work".to_owned()),
            body: json!({"total_available": 88.50}).to_string(),
        };

        let ExtractOutcome::Ready(bytes) = extract_openai_platform(
            "org-work",
            &page_without_org_in_text,
            &[
                orgs_resp.clone(),
                me_resp.clone(),
                org_detail_resp,
                billing_resp,
            ],
            &["org-work".to_owned()],
            NOW,
        ) else {
            return Err(
                "expected Ready for non-default member org without org id in innerText".into(),
            );
        };
        let parsed: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(parsed["identity"], "org-work");
        assert_eq!(parsed["balance"]["available_minor"], 8850.0);

        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &page_without_org_in_text,
                &[orgs_resp.clone(), me_resp.clone()],
                &[],
                NOW,
            ),
            ExtractOutcome::Pending
        ));

        let conflicting_defaults = CapturedResponse {
            url: "https://api.openai.com/v1/organizations".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "data": [
                    {"id": "org-personal", "is_default": true},
                    {"id": "org-work", "is_default": true}
                ]
            })
            .to_string(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &page_without_org_in_text,
                &[conflicting_defaults],
                &[],
                NOW,
            ),
            ExtractOutcome::Pending
        ));

        let headerless_billing = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"total_available": 10.0}).to_string(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &page_without_org_in_text,
                &[orgs_resp.clone(), me_resp.clone(), headerless_billing],
                &[],
                NOW,
            ),
            ExtractOutcome::Pending
        ));

        let dom_default_org_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "org-personal\nCredit balance\n$10.00".to_owned(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &dom_default_org_page,
                &[orgs_resp.clone(), me_resp.clone()],
                &[],
                NOW,
            ),
            ExtractOutcome::IdentityMismatch { observed } if observed == "org-personal"
        ));

        let dom_work_org_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "org-work\nCredit balance\n$88.50".to_owned(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &dom_work_org_page,
                &[orgs_resp, me_resp],
                &[],
                NOW,
            ),
            ExtractOutcome::Ready(_)
        ));
        Ok(())
    }
    #[test]
    fn openai_multi_org_single_member_outsider_and_wrong_header_checks() -> Result<()> {
        let page_without_org_in_text = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\n$88.50\nAuto-recharge is off".to_owned(),
        };
        let orgs_resp = CapturedResponse {
            url: "https://api.openai.com/v1/organizations".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "data": [
                    {"id": "org-personal", "is_default": true},
                    {"id": "org-work", "is_default": false}
                ]
            })
            .to_string(),
        };
        let me_resp = CapturedResponse {
            url: "https://api.openai.com/v1/me".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "default_org": "org-personal",
                "orgs": {
                    "data": [
                        {"id": "org-personal", "is_default": true},
                        {"id": "org-work", "is_default": false}
                    ]
                }
            })
            .to_string(),
        };
        let dom_work_org_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "org-work\nCredit balance\n$88.50".to_owned(),
        };

        let single_org_resp = CapturedResponse {
            url: "https://api.openai.com/v1/organizations".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"data": [{"id": "org-only", "is_default": true}]}).to_string(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-only",
                &page_without_org_in_text,
                &[single_org_resp],
                &[],
                NOW,
            ),
            ExtractOutcome::Ready(_)
        ));

        let single_org_path_resp = CapturedResponse {
            url: "https://api.openai.com/v1/organizations/org-work".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"id": "org-work", "object": "organization"}).to_string(),
        };
        let headerless_billing = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"total_available": 50.0}).to_string(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &page_without_org_in_text,
                &[
                    orgs_resp.clone(),
                    single_org_path_resp.clone(),
                    headerless_billing.clone(),
                ],
                &[],
                NOW,
            ),
            ExtractOutcome::Ready(_)
        ));
        assert!(matches!(
            extract_openai_platform(
                "org-personal",
                &page_without_org_in_text,
                &[orgs_resp.clone(), single_org_path_resp, headerless_billing],
                &[],
                NOW,
            ),
            ExtractOutcome::Pending
        ));

        assert!(matches!(
            extract_openai_platform(
                "org-personal",
                &dom_work_org_page,
                &[orgs_resp.clone(), me_resp],
                &[],
                NOW,
            ),
            ExtractOutcome::IdentityMismatch { observed } if observed == "org-work"
        ));

        assert!(matches!(
            extract_openai_platform(
                "org-outsider",
                &page_without_org_in_text,
                std::slice::from_ref(&orgs_resp),
                &[],
                NOW,
            ),
            ExtractOutcome::IdentityMismatch { .. }
        ));

        let wrong_billing_header = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: Some("org-personal".to_owned()),
            body: json!({"total_available": 10.0}).to_string(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &page_without_org_in_text,
                &[orgs_resp, wrong_billing_header],
                &[],
                NOW,
            ),
            ExtractOutcome::IdentityMismatch { observed } if observed == "org-personal"
        ));
        Ok(())
    }
    #[test]
    fn openai_partial_me_default_org_allows_explicit_active_org_match() -> Result<()> {
        let page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\n$42.00".to_owned(),
        };
        let partial_me = CapturedResponse {
            url: "https://api.openai.com/v1/me".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"default_org": "org-personal"}).to_string(),
        };
        let scoped_grants = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: Some("org-work".to_owned()),
            body: json!({"total_available": 42.0}).to_string(),
        };
        let ExtractOutcome::Ready(bytes) = extract_openai_platform(
            "org-work",
            &page,
            &[partial_me.clone(), scoped_grants],
            &["org-work".to_owned()],
            NOW,
        ) else {
            return Err(
                "expected Ready when OpenAI-Organization explicitly matches org-work".into(),
            );
        };
        let parsed: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(parsed["identity"], "org-work");
        assert_eq!(parsed["balance"]["available_minor"], 4200.0);

        let headerless_grants = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"total_available": 42.0}).to_string(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &page,
                &[partial_me, headerless_grants],
                &[],
                NOW,
            ),
            ExtractOutcome::IdentityMismatch { observed } if observed == "org-personal"
        ));
        Ok(())
    }
    #[tokio::test]
    async fn gcp_nested_proto_money_arrays_and_picker_redirect_gate() -> Result<()> {
        let gcp_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Loading...".to_owned(),
        };
        let nested_money_resp = CapturedResponse {
        url: "https://cloudbilling.clients6.google.com/v1/billingAccounts/012345-ABCDEF-678901/credits"
            .to_owned(),
        status: 200,
        request_org_header: None,
        body: format!(
            ")]}}'\n{}",
            json!({
                "billingAccountName": "billingAccounts/012345-ABCDEF-678901",
                "summary": {
                    "usedAmount": {"currencyCode": "USD", "units": "99", "nanos": 0},
                    "remainingAmount": {"currencyCode": "USD", "units": "300", "nanos": 500_000_000}
                },
                "freeTrial": {
                    "isFreeTrial": true,
                    "expirationTime": "2027-06-01T00:00:00Z"
                }
            })
        ),
    };
        let ExtractOutcome::Ready(bytes) = extract_google_cloud_billing(
            "012345-ABCDEF-678901",
            &gcp_page,
            &[nested_money_resp],
            NOW,
        ) else {
            return Err("expected nested proto Money GCP extraction".into());
        };
        let parsed: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(parsed["balance"]["available_minor"], 30050.0);
        assert_eq!(parsed["balance"]["currency"], "USD");
        assert_eq!(parsed["trial_active"], true);
        assert!(parsed["balance"]["expires_at"].as_i64().is_some());

        let array_money_resp = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "credits": [
                {"remainingBalance": {"currencyCode": "EUR", "units": "100", "nanos": 250_000_000}},
                {"remainingBalance": {"currencyCode": "EUR", "units": "50", "nanos": 750_000_000}}
            ]
        })
        .to_string(),
    };
        let ExtractOutcome::Ready(arr_bytes) = extract_google_cloud_billing(
            "012345-ABCDEF-678901",
            &gcp_page,
            &[array_money_resp],
            NOW,
        ) else {
            return Err("expected array nested proto Money GCP extraction".into());
        };
        let arr_parsed: Value = serde_json::from_slice(&arr_bytes)?;
        assert_eq!(arr_parsed["balance"]["available_minor"], 15100.0);
        assert_eq!(arr_parsed["balance"]["currency"], "EUR");
        let picker_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing".to_owned(),
            title: "Billing".to_owned(),
            text: "Select a billing account".to_owned(),
        };
        assert!(matches!(
            extract_google_cloud_billing("012345-ABCDEF-678901", &picker_page, &[], NOW),
            ExtractOutcome::AuthRequired(_)
        ));
        Ok(())
    }

    #[test]
    fn gcp_expiry_accepts_float_rfc3339_integer_and_proto_date_values() -> Result<()> {
        let page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Loading".to_owned(),
        };
        for (expiry, expected) in [
            (json!(1_900_000_000.75), 1_900_000_000),
            (json!("2030-03-17T17:46:40Z"), 1_900_000_000),
            (json!(1_900_000_000_i64), 1_900_000_000),
            (json!({"year": 2030, "month": 3, "day": 17}), 1_899_936_000),
        ] {
            let response = CapturedResponse {
                url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                    .to_owned(),
                status: 200,
                request_org_header: None,
                body: json!({
                    "remainingAmount": {
                        "currencyCode": "USD",
                        "units": "123",
                        "nanos": 500_000_000
                    },
                    "expirationTime": expiry
                })
                .to_string(),
            };
            let ExtractOutcome::Ready(bytes) =
                extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[response], NOW)
            else {
                return Err("expected GCP timestamp response to be ready".into());
            };
            let value: Value = serde_json::from_slice(&bytes)?;
            assert_eq!(value["balance"]["expires_at"], expected);
        }
        let expired = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "remainingAmount": {
                    "currencyCode": "USD",
                    "units": "123",
                    "nanos": 500_000_000
                },
                "expirationTime": 1_700_000_000
            })
            .to_string(),
        };
        let ExtractOutcome::Ready(bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[expired], NOW)
        else {
            return Err("expected expired GCP grant balance to remain ready".into());
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        assert!(value["balance"]["expires_at"].is_null());
        assert_eq!(value["grants_verified"], false);
        Ok(())
    }

    #[test]
    fn gcp_uses_newest_balance_and_trial_metadata_across_responses() -> Result<()> {
        let page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Loading".to_owned(),
        };
        let older = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "remainingAmount": {"currencyCode": "USD", "units": 100},
                "expirationTime": NOW + 1000,
                "trialActive": true
            })
            .to_string(),
        };
        let newer = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "remainingAmount": {"currencyCode": "USD", "units": 80},
                "expirationTime": NOW + 2000,
                "trialActive": false
            })
            .to_string(),
        };
        let ExtractOutcome::Ready(bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[older, newer], NOW)
        else {
            return Err("expected GCP network extraction".into());
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(value["balance"]["available_minor"], 8000.0);
        assert_eq!(value["balance"]["expires_at"], NOW + 1000);
        assert_eq!(value["trial_active"], false);
        Ok(())
    }

    #[test]
    fn gcp_dom_balance_keeps_network_expiry_trial_and_credit_label() -> Result<()> {
        let page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Free Trial credit remaining\nUS$80.00".to_owned(),
        };
        let metadata = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "trialActive": true,
                "expirationTime": 1_900_000_000,
                "description": "Welcome credit"
            })
            .to_string(),
        };
        let ExtractOutcome::Ready(bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[metadata], NOW)
        else {
            return Err("expected GCP DOM balance with network metadata".into());
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(value["balance"]["available_minor"], 8000.0);
        assert_eq!(value["balance"]["expires_at"], 1_900_000_000);
        assert_eq!(value["balance"]["label"], "Welcome credit");
        assert_eq!(value["trial_active"], true);
        assert_eq!(value["grants_verified"], true);
        Ok(())
    }
}
