// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use jackin_core::SecretBytes;
use jackin_testkit::{MemoryVault, TestResult, guard_within};
use jackin_usage::accounts::{AccountRegistry, CandidateIdentity, DATABASE_PATH, UsageProvider};
use serde_json::json;
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn piped_stdin_capture_imports_json_and_allows_non_tty_browser_flags() -> TestResult {
    guard_within(LIMIT, async {
        let home = TempDir::new()?;
        let xdg = TempDir::new()?;
        let db_path = xdg.path().join("jackin").join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
        let openai_id =
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "OpenAI", "org-piped")?;
        let gcp_id = db.add_browser_snapshot_account(
            UsageProvider::GoogleCloudBilling,
            "GCP",
            "012345-ABCDEF-678901",
        )?;
        let claude_id = db.add(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Claude,
            "Claude",
            &CandidateIdentity::OAuth(Some("11111111-1111-4111-8111-111111111111".into())),
            &SecretBytes::new(b"{}".to_vec()),
        )?;
        drop(db);

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs()
            .cast_signed();

        let openai_payload = serde_json::to_vec(&json!({
            "source": "browser-snapshot",
            "identity": "org-piped",
            "captured_at": now - 5,
            "balance": {"available_minor": 12300, "currency": "USD"}
        }))?;
        let openai_out = crate::jackin_with_stdin(
            home.path(),
            xdg.path(),
            &["usage", "capture", &openai_id.to_string()],
            &openai_payload,
        )
        .await?;
        assert_eq!(
            openai_out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&openai_out.stderr)
        );
        assert!(String::from_utf8_lossy(&openai_out.stdout).contains("snapshot imported"));

        let gcp_payload = serde_json::to_vec(&json!({
            "source": "browser-snapshot",
            "identity": "012345-ABCDEF-678901",
            "captured_at": now - 5,
            "balance": {"available_minor": 45600, "currency": "USD"}
        }))?;
        let gcp_out = crate::jackin_with_stdin(
            home.path(),
            xdg.path(),
            &["usage", "capture", &gcp_id.to_string()],
            &gcp_payload,
        )
        .await?;
        assert_eq!(
            gcp_out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&gcp_out.stderr)
        );
        assert!(String::from_utf8_lossy(&gcp_out.stdout).contains("snapshot imported"));

        let claude_payload = serde_json::to_vec(&json!({
            "source": "browser-snapshot",
            "identity": "22222222-2222-4222-8222-222222222222",
            "captured_at": now - 5,
            "balance": {"available_minor": 78900, "currency": "USD"}
        }))?;
        let claude_out = crate::jackin_with_stdin(
            home.path(),
            xdg.path(),
            &["usage", "capture", &claude_id.to_string()],
            &claude_payload,
        )
        .await?;
        assert_eq!(
            claude_out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&claude_out.stderr)
        );
        assert!(String::from_utf8_lossy(&claude_out.stdout).contains("snapshot imported"));

        let headless_out = crate::jackin_with_stdin(
            home.path(),
            xdg.path(),
            &["usage", "capture", &openai_id.to_string(), "--headless"],
            &[],
        )
        .await?;
        let headless_err = String::from_utf8_lossy(&headless_out.stderr);
        assert_eq!(headless_out.status.code(), Some(1), "{headless_err}");
        assert!(!headless_err.contains("piped stdin"), "{headless_err}");
        assert!(
            headless_err.contains("sign in") || headless_err.contains("browser"),
            "{headless_err}"
        );

        let attach_out = crate::jackin_with_stdin(
            home.path(),
            xdg.path(),
            &["usage", "capture", &openai_id.to_string(), "--attach"],
            &[],
        )
        .await?;
        let attach_err = String::from_utf8_lossy(&attach_out.stderr);
        assert_eq!(attach_out.status.code(), Some(1), "{attach_err}");
        assert!(!attach_err.contains("piped stdin"), "{attach_err}");
        assert!(
            attach_err.contains("remote debugging") || attach_err.contains("DevToolsActivePort"),
            "{attach_err}"
        );
        Ok(())
    })
    .await
}
