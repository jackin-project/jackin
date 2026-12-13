// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_testkit::{MemoryVault, SeedRow, seed_usage_rows};
use jackin_usage::accounts::{AccountPreferences, AccountRegistry, DATABASE_PATH, UsageProvider};
use jackin_usage::view::render::plain;
use jackin_usage::view::text::width;
use jackin_usage::view::{AccountQuota, Ctx, Depth, UsageView, ViewFilter, build, card};
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;
use uuid::Uuid;

use super::Result;

const NOW: Timestamp = Timestamp(1_795_534_620);

fn crafted_view(
    provider: UsageProvider,
    snapshot: serde_json::Value,
    hidden: &[&str],
) -> Result<(UsageView, Uuid)> {
    let dir = TempDir::new()?;
    let path = dir.path().join(DATABASE_PATH);
    let seeded = seed_usage_rows(
        &path,
        vec![SeedRow {
            provider,
            label: "Account",
            identity: None,
            fetched_at: NOW.0 - 60,
            snapshot,
            failure: None,
        }],
    )?;
    let id = seeded[0].id;
    let registry = AccountRegistry::with_vault(&path, Arc::new(MemoryVault::default()))?;
    registry.set_preferences(
        id,
        &AccountPreferences {
            hidden: hidden.iter().map(|key| (*key).to_owned()).collect(),
            ..AccountPreferences::default()
        },
    )?;
    drop(registry);
    let registry = AccountRegistry::open_read_only_with_vault(&path, MemoryVault::shared())?
        .ok_or_else(|| "the usage registry is missing".to_owned())?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    Ok((view, id))
}

fn find_account(view: &UsageView, id: Uuid) -> Result<AccountQuota> {
    view.account(id)
        .map(|(_, a)| a.clone())
        .ok_or_else(|| "the crafted account is missing".to_owned().into())
}

fn quota_plain(snapshot: serde_json::Value) -> Result<String> {
    let (view, id) = crafted_view(UsageProvider::Antigravity, snapshot, &[])?;
    let account = find_account(&view, id)?;
    let ctx = Ctx::new(80);
    let lines = card(&account, &view, &ctx, Depth::Full);
    Ok(plain(&lines))
}

#[test]
fn cjk_label_with_large_quota_renders_compact_number_and_aligned_columns() -> Result<()> {
    let snapshot = json!({
        "plan": "Test Plan",
        "resources": {
            "my-quota": {
                "kind": "quota",
                "unit": "count",
                "label": "日本語クォータ",
                "remaining": 2100000.0,
                "window_seconds": 604800
            }
        }
    });
    let plain_text = quota_plain(snapshot)?;
    let cjk_line = plain_text
        .lines()
        .find(|l| l.contains("日本語クォータ"))
        .ok_or_else(|| "CJK label line not found".to_owned())?;
    assert!(
        cjk_line.contains("2.1M left"),
        "CJK line should contain compact number: {cjk_line}"
    );

    let ascii_snapshot = json!({
        "plan": "Test Plan",
        "resources": {
            "my-quota": {
                "kind": "quota",
                "unit": "count",
                "label": "ascii_quota",
                "remaining": 2100000.0,
                "window_seconds": 604800
            }
        }
    });
    let ascii_plain = quota_plain(ascii_snapshot)?;
    let ascii_line = ascii_plain
        .lines()
        .find(|l| l.contains("ascii_quota"))
        .ok_or_else(|| "ASCII label line not found".to_owned())?;

    let cjk_value_start = cjk_line
        .find("2.1M left")
        .ok_or_else(|| "compact number not found in the CJK line".to_owned())?;
    let ascii_value_start = ascii_line
        .find("2.1M left")
        .ok_or_else(|| "compact number not found in the ASCII line".to_owned())?;

    let cjk_prefix_width = width(&cjk_line[..cjk_value_start]);
    let ascii_prefix_width = width(&ascii_line[..ascii_value_start]);
    assert_eq!(
        cjk_prefix_width, ascii_prefix_width,
        "Value column must start at same display column: CJK={cjk_prefix_width}, ASCII={ascii_prefix_width}"
    );

    Ok(())
}
