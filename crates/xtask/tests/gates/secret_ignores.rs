// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::path::Path;
use std::process::Stdio;

use jackin_xtask::{Check, SecretIgnoresCheck, Violation};

use crate::workspace::{TestResult, Workspace, green};

const ABSENT: &str = "0123456789abcdef0123456789abcdef01234567";

const BASE_CONFIG: &str = "[extend]\nuseDefault = true\n\n[[allowlists]]\ndescription = \"fixtures\"\ntargetRules = [\"jwt\"]\nregexes = ['''^fixture$''']\npaths = ['''^tests/''']\n";

fn git(workspace: &Workspace, args: &[&str]) -> Result<String, Box<dyn Error>> {
    git_in(workspace.root(), args)
}

fn git_in(root: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = jackin_testkit::git_command()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(root)
        .spawn()?
        .wait_with_output()?;
    if !output.status.success() {
        return Err(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn commit(workspace: &Workspace, message: &str) -> Result<String, Box<dyn Error>> {
    git(workspace, &["add", "--all"])?;
    git(workspace, &["commit", "-q", "--allow-empty", "-m", message])?;
    git(workspace, &["rev-parse", "HEAD"])
}

fn committed() -> Result<(Workspace, String), Box<dyn Error>> {
    let workspace = green()?;
    let id = commit(&workspace, "base")?;
    Ok((workspace, id))
}

fn run(workspace: &Workspace, base: &str) -> Result<Vec<Violation>, Box<dyn Error>> {
    Ok(SecretIgnoresCheck::against(base).run(&workspace.repo()?))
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

fn lines_found(violations: &[Violation]) -> Vec<u32> {
    found(violations)
        .into_iter()
        .map(|(_, line)| line)
        .collect()
}

#[test]
fn missing_policy_files_pass() -> TestResult {
    assert!(run(&green()?, "HEAD")?.is_empty());
    Ok(())
}

#[test]
fn entries_naming_an_ancestor_of_the_base_pass() -> TestResult {
    let (workspace, id) = committed()?;
    let text = format!(
        "# a reviewed finding\n\n{id}:src/a.ts:github-pat:1\n  # indented comment\n{id}:b.rs:jwt:7\n"
    );
    workspace.write(".gitleaksignore", &text)?;
    workspace.write(".betterleaksignore", &text)?;
    assert!(run(&workspace, "HEAD")?.is_empty());
    Ok(())
}

#[test]
fn an_entry_naming_a_commit_after_the_base_fails() -> TestResult {
    let (workspace, base) = committed()?;
    workspace.write("src/lib.txt", "branch work\n")?;
    let branch = commit(&workspace, "branch work")?;
    workspace.write(
        ".gitleaksignore",
        &format!("{base}:a.ts:github-pat:1\n{branch}:a.ts:github-pat:1\n"),
    )?;
    assert_eq!(lines_found(&run(&workspace, &base)?), [2]);
    assert!(run(&workspace, "HEAD")?.is_empty());
    Ok(())
}

#[test]
fn an_entry_naming_a_commit_the_repository_lacks_fails() -> TestResult {
    let (workspace, _) = committed()?;
    workspace.write(".betterleaksignore", &format!("{ABSENT}:a.ts:jwt:3\n"))?;
    assert_eq!(
        found(&run(&workspace, "HEAD")?),
        [(".betterleaksignore".to_owned(), 1)]
    );
    Ok(())
}

#[test]
fn path_only_entries_fail_in_both_files_in_order() -> TestResult {
    let (workspace, id) = committed()?;
    workspace.write(
        ".gitleaksignore",
        &format!("# header\n{id}:src/a.ts:github-pat:1\nsrc/a.ts:github-pat:1\n"),
    )?;
    workspace.write(".betterleaksignore", "\nc.ts:jwt:3\n")?;
    assert_eq!(
        found(&run(&workspace, "HEAD")?),
        [
            (".betterleaksignore".to_owned(), 2),
            (".gitleaksignore".to_owned(), 3),
        ]
    );
    Ok(())
}

#[test]
fn only_the_exact_entry_shape_passes() -> TestResult {
    let (workspace, id) = committed()?;
    let upper = id.to_uppercase();
    let short = &id[..39];
    let lines = [
        format!("{id}:a.ts:github-pat:1"),
        format!("{upper}:a.ts:github-pat:1"),
        format!("{short}:a.ts:github-pat:1"),
        format!("{id}0:a.ts:github-pat:1"),
        format!("{id} a.ts:github-pat:1"),
        id.clone(),
        format!("{id}:"),
        format!("{id}:*:*:*"),
        format!("{id}:a.ts:github-pat:1 # note"),
        format!("{id}:a.ts:github-pat:0"),
        format!("{id}:a.ts:github-pat:01"),
        format!("{id}:a.ts:github-pat:-1"),
        format!("{id}::github-pat:1"),
        format!("{id}:a.ts::1"),
        format!("{id}:a.ts:GitHub-Pat:1"),
        format!("{id}:a.ts:github_pat:1"),
        format!("{id}:a b.ts:github-pat:1"),
        format!("{id}:a.ts:github-pat:1:extra"),
        format!("  {id}:a.ts:github-pat:1"),
        format!("{id}:a.ts:github-pat:1  "),
        "a.ts:github-pat:1".to_owned(),
    ];
    workspace.write(".gitleaksignore", &lines.join("\n"))?;
    let expected: Vec<u32> = (2..=u32::try_from(lines.len())?).collect();
    assert_eq!(lines_found(&run(&workspace, "HEAD")?), expected);
    Ok(())
}

#[test]
fn a_violation_never_repeats_the_entry() -> TestResult {
    let (workspace, id) = committed()?;
    workspace.write(
        ".gitleaksignore",
        &format!(
            "do-not-echo-this-entry:rule:1\n{ABSENT}:do-not-echo.rs:jwt:1\n{id}:x.rs:jwt:01\n"
        ),
    )?;
    let violations = run(&workspace, "HEAD")?;
    assert_eq!(violations.len(), 3);
    for violation in &violations {
        assert!(!violation.message.contains("do-not-echo"));
        assert!(!violation.message.contains(ABSENT));
    }
    Ok(())
}

#[test]
fn an_unresolvable_base_fails() -> TestResult {
    let (workspace, id) = committed()?;
    workspace.write(".gitleaksignore", &format!("{id}:a.ts:jwt:1\n"))?;
    let violations = run(&workspace, "refs/remotes/origin/does-not-exist")?;
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].path, None);
    Ok(())
}

#[test]
fn a_shallow_checkout_fails_instead_of_guessing() -> TestResult {
    let (workspace, _) = committed()?;
    workspace.write("src/lib.txt", "second\n")?;
    let second = commit(&workspace, "second")?;
    let parent = tempfile::tempdir()?;
    let clone = parent.path().join("clone");
    let source = format!("file://{}", workspace.root().display());
    git_in(
        parent.path(),
        &["clone", "-q", "--depth", "1", &source, "clone"],
    )?;
    let shallow = Workspace::adopt(parent, clone);
    shallow.write(".gitleaksignore", &format!("{second}:a.ts:jwt:1\n"))?;
    let violations = run(&shallow, "HEAD")?;
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].path, None);
    Ok(())
}

#[test]
fn the_dir_ignore_takes_only_path_rule_line_entries() -> TestResult {
    let (workspace, id) = committed()?;
    let lines = [
        "rewrite/a.tsv:generic-api-key:413".to_owned(),
        format!("{id}:rewrite/a.tsv:generic-api-key:413"),
        "rewrite/a.tsv:generic-api-key".to_owned(),
        "rewrite/a.tsv:generic-api-key:0".to_owned(),
        "rewrite/a.tsv:Generic:7".to_owned(),
        "rewrite/a.tsv:generic-api-key:7 # note".to_owned(),
        " rewrite/a.tsv:generic-api-key:7".to_owned(),
        "rewrite/a b.tsv:generic-api-key:7".to_owned(),
        ":generic-api-key:7".to_owned(),
    ];
    workspace.write(
        ".gitleaks-dir-ignore",
        &format!("# header\n\n{}\n", lines.join("\n")),
    )?;
    let expected: Vec<u32> = (4..=u32::try_from(lines.len() + 2)?).collect();
    assert_eq!(lines_found(&run(&workspace, "HEAD")?), expected);
    Ok(())
}

#[test]
fn a_gitleaks_config_that_only_removes_allowlists_passes() -> TestResult {
    let (workspace, _) = committed()?;
    workspace.write(".gitleaks.toml", BASE_CONFIG)?;
    let base = commit(&workspace, "config")?;
    assert!(run(&workspace, &base)?.is_empty());
    workspace.write(".gitleaks.toml", "[extend]\nuseDefault = true\n")?;
    assert!(run(&workspace, &base)?.is_empty());
    Ok(())
}

#[test]
fn a_gitleaks_allowlist_the_base_lacks_fails() -> TestResult {
    let (workspace, _) = committed()?;
    workspace.write(".gitleaks.toml", BASE_CONFIG)?;
    let base = commit(&workspace, "config")?;
    for extra in [
        "[[allowlists]]\ntargetRules = [\"jwt\"]\npaths = ['''^crates/a\\.rs$''']\n",
        "[[allowlists]]\nregexes = ['''^anything$''']\n",
        "[[allowlists]]\ndescription = \"fixtures\"\ntargetRules = [\"jwt\"]\nregexes = ['''^fixture$''', '''^more$''']\npaths = ['''^tests/''']\n",
    ] {
        workspace.write(".gitleaks.toml", &format!("{BASE_CONFIG}\n{extra}"))?;
        let violations = run(&workspace, &base)?;
        assert_eq!(
            found(&violations),
            [(".gitleaks.toml".to_owned(), 0)],
            "{extra}"
        );
    }
    Ok(())
}

#[test]
fn a_gitleaks_config_added_where_the_base_has_none_fails_when_it_allowlists() -> TestResult {
    let (workspace, base) = committed()?;
    workspace.write(".gitleaks.toml", "[extend]\nuseDefault = true\n")?;
    assert!(run(&workspace, &base)?.is_empty());
    workspace.write(".gitleaks.toml", BASE_CONFIG)?;
    assert_eq!(run(&workspace, &base)?.len(), 1);
    Ok(())
}

#[test]
fn other_gitleaks_config_tables_that_can_silence_a_finding_fail() -> TestResult {
    let (workspace, _) = committed()?;
    workspace.write(".gitleaks.toml", BASE_CONFIG)?;
    let base = commit(&workspace, "config")?;
    for extra in [
        "[allowlist]\npaths = ['''^a$''']\n",
        "[[rules]]\nid = \"x\"\nregex = '''x'''\n",
        "[extend]\nuseDefault = false\n",
    ] {
        let text = if extra.starts_with("[extend]") {
            BASE_CONFIG.replacen("[extend]\nuseDefault = true\n", extra, 1)
        } else {
            format!("{BASE_CONFIG}\n{extra}")
        };
        workspace.write(".gitleaks.toml", &text)?;
        assert_eq!(run(&workspace, &base)?.len(), 1, "{extra}");
    }
    Ok(())
}

#[test]
fn an_unparsable_gitleaks_config_fails() -> TestResult {
    let (workspace, base) = committed()?;
    workspace.write(".gitleaks.toml", "[[allowlists\n")?;
    assert_eq!(run(&workspace, &base)?.len(), 1);
    Ok(())
}

fn set_default_branch(workspace: &Workspace, branch: &str, commit: &str) -> TestResult {
    git(
        workspace,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{branch}"),
            commit,
        ],
    )?;
    git(
        workspace,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            &format!("refs/remotes/origin/{branch}"),
        ],
    )?;
    Ok(())
}

fn run_default(workspace: &Workspace) -> Result<Vec<Violation>, Box<dyn Error>> {
    Ok(SecretIgnoresCheck::default_branch().run(&workspace.repo()?))
}

#[test]
fn an_unpinned_run_measures_against_origin_main_and_rejects_a_branch_commit() -> TestResult {
    let (workspace, base) = committed()?;
    set_default_branch(&workspace, "main", &base)?;
    workspace.write("src/lib.txt", "branch work\n")?;
    let branch = commit(&workspace, "branch work")?;
    workspace.write(
        ".gitleaksignore",
        &format!("{base}:a.ts:github-pat:1\n{branch}:a.ts:github-pat:1\n"),
    )?;
    assert_eq!(lines_found(&run_default(&workspace)?), [2]);
    Ok(())
}

#[test]
fn an_unpinned_run_follows_the_remote_default_branch() -> TestResult {
    let (workspace, base) = committed()?;
    set_default_branch(&workspace, "trunk", &base)?;
    workspace.write("src/lib.txt", "branch work\n")?;
    let branch = commit(&workspace, "branch work")?;
    workspace.write(".gitleaksignore", &format!("{branch}:a.ts:github-pat:1\n"))?;
    assert_eq!(lines_found(&run_default(&workspace)?), [1]);
    Ok(())
}

#[test]
fn an_unpinned_run_without_a_remote_default_branch_fails_instead_of_guessing_origin_main()
-> TestResult {
    let (workspace, id) = committed()?;
    git(&workspace, &["update-ref", "refs/remotes/origin/main", &id])?;
    workspace.write(".gitleaksignore", &format!("{id}:a.ts:github-pat:1\n"))?;
    let violations = run_default(&workspace)?;
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].path, None);
    assert!(
        violations[0]
            .message
            .contains("origin/HEAD is unset, so the default branch is unknown"),
        "{}",
        violations[0].message
    );
    Ok(())
}
