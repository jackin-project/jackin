// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage::presentation::{AllUsageRow, AllUsageTable};

use super::Result;

fn row(provider: &str, account: &str, reading: &str, value: &str) -> AllUsageRow {
    AllUsageRow {
        provider: provider.to_owned(),
        account_label: account.to_owned(),
        reading: reading.to_owned(),
        value: value.to_owned(),
    }
}

#[test]
fn all_usage_table_groups_by_provider_and_aligns_columns() -> Result<()> {
    let table = AllUsageTable::new([
        row("Claude", "work@example.com", "Weekly", "9% used"),
        row("Claude", "work2@example.com", "Fable weekly", "0% used"),
        row("Grok", "Grok Account", "Weekly", "55% used"),
    ]);
    assert_eq!(table.groups.len(), 2);
    assert_eq!(table.groups[0].provider, "Claude");
    assert_eq!(table.groups[0].rows.len(), 2);
    let lines = table.render(120);
    let weekly = lines
        .iter()
        .find(|line| line.contains("Weekly"))
        .ok_or("weekly line")?;
    let fable = lines
        .iter()
        .find(|line| line.contains("Fable weekly"))
        .ok_or("fable line")?;
    assert_eq!(weekly.find("9% used"), fable.find("0% used"), "{lines:?}");
    assert!(lines.iter().any(|line| line == "Claude"), "{lines:?}");
    assert!(lines.iter().any(|line| line == "Grok"), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("Account") && line.contains("Reading")),
        "{lines:?}"
    );
    Ok(())
}

#[test]
fn all_usage_table_wraps_long_accounts_without_ellipsis() -> Result<()> {
    let table = AllUsageTable::new([row(
        "Claude",
        "a-very-long-account-label@example.com",
        "Weekly",
        "9% used",
    )]);
    let lines = table.render(40);
    assert!(lines.iter().all(|line| !line.contains('…')), "{lines:?}");
    assert!(
        lines
            .iter()
            .all(|line| jackin_usage::presentation::display_width(line) <= 40),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("9% used")),
        "{lines:?}"
    );
    Ok(())
}
