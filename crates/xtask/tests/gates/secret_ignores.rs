// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_xtask::{Check, SecretIgnoresCheck, Violation};

use crate::workspace::{TestResult, Workspace, green};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn run(workspace: &Workspace) -> Result<Vec<Violation>, Box<dyn std::error::Error>> {
    Ok(SecretIgnoresCheck.run(&workspace.repo()?))
}

fn found(violations: &[Violation]) -> Vec<(String, u32)> {
    violations
        .iter()
        .map(|violation| {
            (
                violation
                    .path
                    .as_deref()
                    .map_or_default(|path| path.to_string_lossy().into_owned()),
                violation.line.unwrap_or_default(),
            )
        })
        .collect()
}

#[test]
fn missing_ignore_files_pass() -> TestResult {
    assert!(run(&green()?)?.is_empty());
    Ok(())
}

#[test]
fn commit_keyed_entries_pass() -> TestResult {
    let workspace = green()?;
    let text = format!(
        "# a reviewed finding\n\n{COMMIT}:src/a.ts:github-pat:1\n  # indented comment\n{COMMIT}:b.rs:jwt:7\n"
    );
    workspace.write(".gitleaksignore", &text)?;
    workspace.write(".betterleaksignore", &text)?;
    assert!(run(&workspace)?.is_empty());
    Ok(())
}

#[test]
fn path_only_gitleaksignore_entry_fails() -> TestResult {
    let workspace = green()?;
    workspace.write(
        ".gitleaksignore",
        &format!("# header\n{COMMIT}:src/a.ts:github-pat:1\nsrc/a.ts:github-pat:1\n"),
    )?;
    assert_eq!(
        found(&run(&workspace)?),
        [(".gitleaksignore".to_owned(), 3)]
    );
    Ok(())
}

#[test]
fn path_only_betterleaksignore_entry_fails() -> TestResult {
    let workspace = green()?;
    workspace.write(
        ".betterleaksignore",
        "crates/a/src/lib.rs:generic-password:79\n",
    )?;
    assert_eq!(
        found(&run(&workspace)?),
        [(".betterleaksignore".to_owned(), 1)]
    );
    Ok(())
}

#[test]
fn both_files_report_every_path_only_entry_in_order() -> TestResult {
    let workspace = green()?;
    workspace.write(".gitleaksignore", "a.ts:github-pat:1\nb.ts:github-pat:2\n")?;
    workspace.write(".betterleaksignore", "\nc.ts:jwt:3\n")?;
    assert_eq!(
        found(&run(&workspace)?),
        [
            (".betterleaksignore".to_owned(), 2),
            (".gitleaksignore".to_owned(), 1),
            (".gitleaksignore".to_owned(), 2),
        ]
    );
    Ok(())
}

#[test]
fn a_commit_id_that_is_not_forty_lowercase_hex_digits_fails() -> TestResult {
    let workspace = green()?;
    let upper = COMMIT.to_uppercase();
    let short = &COMMIT[..39];
    let long = format!("{COMMIT}0");
    let lines = [
        format!("{upper}:a.ts:github-pat:1"),
        format!("{short}:a.ts:github-pat:1"),
        format!("{long}:a.ts:github-pat:1"),
        format!("{COMMIT} a.ts:github-pat:1"),
        COMMIT.to_owned(),
        format!("  src/a.ts:github-pat:1  {COMMIT}:"),
    ];
    workspace.write(".gitleaksignore", &lines.join("\n"))?;
    let lines_found: Vec<u32> = found(&run(&workspace)?)
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    assert_eq!(lines_found, [1, 2, 3, 4, 5, 6]);
    Ok(())
}

#[test]
fn a_violation_never_repeats_the_entry() -> TestResult {
    let workspace = green()?;
    workspace.write(".gitleaksignore", "do-not-echo-this-entry:rule:1\n")?;
    let violations = run(&workspace)?;
    assert_eq!(violations.len(), 1);
    assert!(!violations[0].message.contains("do-not-echo"));
    Ok(())
}
