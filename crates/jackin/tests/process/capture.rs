// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;
use std::{io::Write, process::Stdio};

use jackin_core::SecretBytes;
use jackin_testkit::{MemoryVault, TestResult, guard_within};
use jackin_usage::accounts::{AccountRegistry, CandidateIdentity, DATABASE_PATH, UsageProvider};
use serde_json::json;
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn piped_stdin_capture_cancels_before_the_writer_closes() -> TestResult {
    guard_within(LIMIT, async {
        let home = TempDir::new()?;
        let xdg = TempDir::new()?;
        let db_path = xdg.path().join("jackin").join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "OpenAI",
            "org-piped",
        )?;
        drop(db);

        let (reader, mut writer) = std::io::pipe()?;
        let observer = reader.try_clone()?;
        writer.write_all(b"{")?;
        let child = tokio::process::Command::new("/usr/bin/env")
            .arg(env!("CARGO_BIN_EXE_jackin"))
            .args(["usage", "capture", &id.to_string()])
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", xdg.path())
            .current_dir(home.path())
            .stdin(Stdio::from(reader))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        while rustix::io::ioctl_fionread(&observer)? != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let pid =
            rustix::process::Pid::from_raw(child.id().ok_or("missing process id")?.try_into()?)
                .ok_or("invalid process id")?;
        rustix::process::kill_process(pid, rustix::process::Signal::INT)?;
        let output = tokio::time::timeout(Duration::from_secs(3), child.wait_with_output())
            .await
            .map_err(|_| "capture did not cancel while stdin was open")??;
        drop(writer);

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(130), "{stderr}");
        assert!(stderr.contains("usage operation cancelled"), "{stderr}");
        let db = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
        assert!(db.snapshots()?[0].2.is_none());
        assert!(db.failure(id)?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn piped_stdin_capture_imports_json_and_guides_claude_payload_imports() -> TestResult {
    guard_within(LIMIT, async {
        let home = TempDir::new()?;
        let xdg = TempDir::new()?;
        let db_path = xdg.path().join("jackin").join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
        let openai_id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "OpenAI",
            "org-piped",
        )?;
        let gcp_id = db.add_browser_snapshot_account(
            UsageProvider::GoogleCloudBilling,
            None,
            "GCP",
            "012345-ABCDEF-678901",
        )?;
        let claude_id = db.add(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Claude,
            None,
            "Claude",
            &CandidateIdentity::OAuth(Some("11111111-1111-4111-8111-111111111111".into())),
            &SecretBytes::new(b"{}".to_vec()),
        )?;
        drop(db);

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs()
            .cast_signed();

        let imports = [
            (openai_id, "org-piped", "platformCredits", 12300.0),
            (gcp_id, "012345-ABCDEF-678901", "cloudCredits", 45600.0),
            (
                claude_id,
                "22222222-2222-4222-8222-222222222222",
                "prepaidCredits/22222222-2222-4222-8222-222222222222",
                78900.0,
            ),
        ];
        for (id, identity, _, amount) in imports {
            let input = serde_json::to_vec(&json!({
                "source": "browser-snapshot",
                "identity": identity,
                "captured_at": now - 5,
                "balance": {"available_minor": amount, "currency": "USD"}
            }))?;
            let imported = crate::jackin_with_stdin(
                home.path(),
                xdg.path(),
                &["usage", "capture", &id.to_string()],
                &input,
            )
            .await?;
            assert_eq!(
                imported.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&imported.stderr)
            );
            assert!(String::from_utf8_lossy(&imported.stdout).contains("snapshot imported"));
        }

        let db = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
        let snapshots = db.snapshots()?;
        for (id, _, resource, amount) in imports {
            let payload = snapshots
                .iter()
                .find(|(row, _, _)| row.id == id)
                .and_then(|(_, _, payload)| payload.as_ref())
                .ok_or("missing imported snapshot")?;
            assert_eq!(payload["resources"][resource]["available"], amount);
        }
        for input in [b"".as_slice(), b" \t\r\n\x0c".as_slice()] {
            let disconnected = crate::jackin_with_stdin(
                home.path(),
                xdg.path(),
                &["usage", "capture", &openai_id.to_string()],
                input,
            )
            .await?;
            assert!(
                db.failure(openai_id)?.is_none(),
                "empty input recorded a failure"
            );
            let error = String::from_utf8_lossy(&disconnected.stderr);
            assert_eq!(disconnected.status.code(), Some(1), "{error}");
            assert!(
                error.contains("browser extension bridge is not connected"),
                "{error}"
            );

            let claude_empty = crate::jackin_with_stdin(
                home.path(),
                xdg.path(),
                &["usage", "capture", &claude_id.to_string()],
                input,
            )
            .await?;
            assert!(
                db.failure(claude_id)?.is_none(),
                "empty input recorded a failure"
            );
            let error = String::from_utf8_lossy(&claude_empty.stderr);
            assert_eq!(claude_empty.status.code(), Some(2), "{error}");
            assert!(
                error.contains(
                    "pipe a browser-capture payload JSON on stdin for Claude prepaid credits"
                ),
                "{error}"
            );
        }
        let after = db.snapshots()?;
        assert_eq!(after.len(), snapshots.len());
        for ((before_row, before_at, before_payload), (after_row, after_at, after_payload)) in
            snapshots.into_iter().zip(after)
        {
            assert_eq!(
                (after_row.id, after_at, after_payload),
                (before_row.id, before_at, before_payload)
            );
        }
        Ok(())
    })
    .await
}
