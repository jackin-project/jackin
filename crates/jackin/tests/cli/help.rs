// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::CommandFactory;
use jackin::{Cli, ExitClass};
use jackin_testkit::{TestResult, World, git_command, guard};
use tempfile::TempDir;

use super::support::{Failure, Harness};

const COMMANDS: &[&str] = &[
    "gateway",
    "gateway add",
    "gateway ls",
    "gateway rm",
    "build",
    "load",
    "attach",
    "agent",
    "agent restart",
    "integrate",
    "shell",
    "export",
    "stop",
    "start",
    "purge",
    "doctor",
    "ls",
    "usage",
    "usage antigravity-statusline",
    "usage app",
    "usage app install",
    "usage app open",
    "usage app status",
    "usage app uninstall",
    "usage browser-bridge",
    "usage browser-bridge install",
    "usage capture",
    "usage details",
    "usage hint",
    "usage hint add",
    "usage hint ls",
    "usage hint rm",
    "usage host",
    "usage local",
    "usage login",
    "usage plan",
    "usage share",
    "usage proxy",
    "usage providers",
    "usage redeem",
    "usage refresh",
    "usage snapshot",
    "inspect",
    "account",
    "account add",
    "account ls",
    "account rm",
    "account default",
    "account bind",
    "account usage",
    "account usage ls",
    "account usage connect",
    "account usage reconnect",
    "account usage replace-key",
    "account usage rename",
    "account usage set-admin-key",
    "account usage clear-admin-key",
    "account usage set-email",
    "account usage rm",
    "account usage hub",
    "account usage hub ls",
    "account usage hub connect",
    "account usage hub sync",
    "account usage hub replace-key",
    "account usage hub rm",
    "role",
    "role add",
    "role ls",
    "role rm",
    "role check",
    "workspace",
    "workspace add",
    "workspace ls",
    "workspace rm",
    "org",
    "org assign",
    "org create",
    "org ls",
    "org rename",
    "org rm",
    "org unassign",
];

fn walk(command: &clap::Command, path: &str, seen: &mut Vec<String>) -> Result<(), Failure> {
    for arg in command.get_arguments() {
        let name = arg.get_id().as_str();
        if matches!(name, "help" | "version") {
            continue;
        }
        let help = arg.get_help().map_or_default(ToString::to_string);
        if help.trim().is_empty() {
            return Err(format!("argument {name} of {path:?} has no help").into());
        }
    }
    for sub in command.get_subcommands() {
        if sub.get_name() == "help" {
            continue;
        }
        let full = if path.is_empty() {
            sub.get_name().to_owned()
        } else {
            format!("{path} {}", sub.get_name())
        };
        let about = sub.get_about().map_or_default(ToString::to_string);
        if about.trim().is_empty() {
            return Err(format!("command {full:?} has no about").into());
        }
        seen.push(full.clone());
        walk(sub, &full, seen)?;
    }
    Ok(())
}

#[test]
fn every_command_and_argument_has_attribute_help_and_the_command_set_is_the_documented_one()
-> Result<(), Failure> {
    let command = Cli::command();
    let about = command.get_about().map_or_default(ToString::to_string);
    assert!(!about.trim().is_empty());
    let mut seen = Vec::new();
    walk(&command, "", &mut seen)?;
    seen.sort();
    let mut wanted: Vec<String> = COMMANDS.iter().map(|name| (*name).to_owned()).collect();
    wanted.sort();
    assert_eq!(seen, wanted);
    Ok(())
}

#[test]
fn the_clap_definition_is_consistent() {
    Cli::command().debug_assert();
}

#[test]
fn browser_bridge_parses_browser_callers_and_install_options() -> Result<(), Failure> {
    let database = "/tmp/Jackin Usage/accounts.sqlite3";
    let chromium_id = "abcdefghijklmnopabcdefghijklmnop";
    let chromium_caller = format!("chrome-extension://{chromium_id}/");
    for caller_args in [
        &[chromium_caller.as_str(), "--parent-window=0"][..],
        &[
            "/tmp/Browser Hosts/com.tailrocks.jackin.json",
            "jackin-usage@tailrocks.com",
        ][..],
    ] {
        let mut args = vec!["jackin", "usage", "browser-bridge", "--database", database];
        args.extend(caller_args);
        let matches = Cli::command().try_get_matches_from(args)?;
        let bridge = matches
            .subcommand_matches("usage")
            .and_then(|usage| usage.subcommand_matches("browser-bridge"))
            .ok_or("missing browser-bridge command")?;
        assert!(bridge.subcommand().is_none());
        assert_eq!(
            bridge.get_one::<PathBuf>("database"),
            Some(&PathBuf::from(database))
        );
        let parsed_args = bridge
            .get_many::<String>("_caller_args")
            .ok_or("missing browser arguments")?
            .map(String::as_str)
            .collect::<Vec<_>>();
        assert_eq!(parsed_args, caller_args);
    }

    let other_id = "ppaabbccddeeffgghhiijjkkllmmnnoo";
    let matches = Cli::command().try_get_matches_from([
        "jackin",
        "usage",
        "browser-bridge",
        "install",
        "--database",
        database,
        "--extension-id",
        chromium_id,
        "--extension-id",
        other_id,
    ])?;
    let install = matches
        .subcommand_matches("usage")
        .and_then(|usage| usage.subcommand_matches("browser-bridge"))
        .and_then(|bridge| bridge.subcommand_matches("install"))
        .ok_or("missing install command")?;
    assert_eq!(
        install.get_one::<PathBuf>("database"),
        Some(&PathBuf::from(database))
    );
    let ids = install
        .get_many::<String>("extension_ids")
        .ok_or("missing extension IDs")?
        .map(String::as_str)
        .collect::<Vec<_>>();
    assert_eq!(ids, [chromium_id, other_id]);
    Ok(())
}

#[tokio::test]
async fn browser_bridge_help_and_install_errors_are_actionable() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        let root = world.home().as_path();
        let crate_dir = root.join("crates/jackin");
        std::fs::create_dir_all(&crate_dir)?;
        std::fs::write(crate_dir.join("Cargo.toml"), "")?;
        let extensions = root.join("extensions");
        std::fs::create_dir(&extensions)?;

        let help = harness.run(&["--help"]).await?;
        assert_eq!(help.exit, ExitClass::Ok);
        assert!(help.stdout.contains("usage"), "{}", help.stdout);

        let help = harness.run(&["usage", "browser-bridge", "--help"]).await?;
        assert_eq!(help.exit, ExitClass::Ok);
        assert!(help.stdout.contains("install"), "{}", help.stdout);
        assert!(!help.stdout.to_ascii_lowercase().contains("caller_args"));
        assert!(help.stderr.is_empty(), "{}", help.stderr);

        let help = harness
            .run(&["usage", "browser-bridge", "install", "--help"])
            .await?;
        assert_eq!(help.exit, ExitClass::Ok);
        assert!(
            help.stdout.contains("--extension-id <ID>"),
            "{}",
            help.stdout
        );

        let missing = harness.run(&["usage", "browser-bridge", "install"]).await?;
        assert_eq!(missing.exit, ExitClass::Usage);
        assert!(missing.stdout.is_empty());
        assert!(missing.stderr.contains("Load the unpacked extension"));
        assert!(missing.stderr.contains("--extension-id <id>"));
        assert!(
            missing
                .stderr
                .contains(extensions.to_string_lossy().as_ref())
        );

        let dist = extensions.join("jackin-usage/dist");
        std::fs::create_dir_all(&dist)?;
        let missing_with_dist = harness.run(&["usage", "browser-bridge", "install"]).await?;
        assert_eq!(missing_with_dist.exit, ExitClass::Usage);
        assert!(
            missing_with_dist
                .stderr
                .contains(dist.to_string_lossy().as_ref())
        );

        let capture = harness.run(&["usage", "capture", "--help"]).await?;
        assert_eq!(capture.exit, ExitClass::Ok);
        assert!(
            capture.stdout.contains("Jackin browser extension bridge"),
            "{}",
            capture.stdout
        );
        assert!(
            capture.stdout.contains("JSON on stdin"),
            "{}",
            capture.stdout
        );

        let invalid_id = "invalid-extension-id";
        let invalid = harness
            .run(&[
                "usage",
                "browser-bridge",
                "install",
                "--extension-id",
                invalid_id,
            ])
            .await?;
        assert_eq!(invalid.exit, ExitClass::Usage);
        assert!(invalid.stdout.is_empty());
        assert!(invalid.stderr.contains("32 lowercase letters"));
        assert!(!invalid.stderr.contains(invalid_id));
        Ok(())
    })
    .await
}

fn clean_git(cmd: &mut Command) -> &mut Command {
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(name);
        }
    }
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

fn git(dir: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let mut cmd = git_command();
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.spawn()?.wait_with_output()?;
    if !out.status.success() {
        return Err(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn run_build_script_raw(
    bin: &Path,
    manifest_dir: &Path,
    pkg_version: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut cmd = Command::new("env");
    clean_git(&mut cmd)
        .arg("--")
        .arg(bin)
        .env("CARGO_MANIFEST_DIR", manifest_dir)
        .env("CARGO_PKG_VERSION", pkg_version)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.spawn()?.wait_with_output()?;
    if !out.status.success() {
        return Err(format!(
            "build script failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn run_build_script(
    bin: &Path,
    manifest_dir: &Path,
    pkg_version: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let stdout = run_build_script_raw(bin, manifest_dir, pkg_version)?;
    let value = stdout
        .lines()
        .find_map(|line| line.strip_prefix("cargo:rustc-env=JACKIN_VERSION="))
        .ok_or("missing JACKIN_VERSION line")?;
    Ok(value.to_owned())
}

#[tokio::test]
async fn help_and_version_print_to_stdout_and_a_bare_invocation_prints_help_without_a_gateway()
-> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut harness = Harness::new(&world);
        harness.connector = super::support::FixedConnector::empty();
        let help = harness.run(&["--help"]).await?;
        assert_eq!(help.exit, ExitClass::Ok);
        assert!(help.stdout.contains("Usage"), "{}", help.stdout);
        assert!(help.stderr.is_empty(), "{}", help.stderr);

        let version = harness.run(&["--version"]).await?;
        assert_eq!(version.exit, ExitClass::Ok);
        let trimmed = version.stdout.trim_end_matches('\n');
        let pkg = env!("CARGO_PKG_VERSION");
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let head_sha = git(manifest_dir, &["rev-parse", "HEAD"])?;
        let tag_ref = format!("refs/tags/v{pkg}^{{commit}}");
        let is_release = git(manifest_dir, &["rev-parse", "--verify", "-q", &tag_ref])
            .is_ok_and(|tag| tag == head_sha);
        let expected_prefix = if is_release {
            format!("jackin {pkg} (")
        } else {
            format!("jackin {pkg}-dev (")
        };
        assert!(
            trimmed.starts_with(&expected_prefix) && trimmed.ends_with(')'),
            "unexpected version output: {trimmed}"
        );
        let sha = &trimmed[expected_prefix.len()..trimmed.len() - 1];
        assert!(
            sha.len() >= 7
                && sha.chars().all(|c| c.is_ascii_hexdigit())
                && head_sha.starts_with(sha),
            "expected git short sha prefix of {head_sha} in version output, got: {trimmed}"
        );
        assert!(version.stderr.is_empty());

        let bare = harness.run(&[]).await?;
        assert_eq!(bare.exit, ExitClass::Ok);
        assert_eq!(bare.stdout, help.stdout);
        assert!(bare.stderr.is_empty());
        Ok(())
    })
    .await
}

#[test]
fn build_script_formats_dev_release_tag_and_no_git_versions_from_real_git_state()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let bin = temp.path().join("build_script");
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let compile = Command::new("rustc")
        .args(["--edition", "2024"])
        .arg(manifest_dir.join("build.rs"))
        .arg("-o")
        .arg(&bin)
        .env("CARGO_PKG_VERSION", env!("CARGO_PKG_VERSION"))
        .env("CARGO_MANIFEST_DIR", manifest_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?
        .wait_with_output()?;
    assert!(
        compile.status.success(),
        "rustc failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let no_git = temp.path().join("no-git");
    std::fs::create_dir_all(&no_git)?;
    assert_eq!(run_build_script(&bin, &no_git, "0.9.0")?, "0.9.0");

    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo)?;
    git(&repo, &["init"])?;
    git(&repo, &["config", "user.name", "Test"])?;
    git(&repo, &["config", "user.email", "test@example.com"])?;
    std::fs::write(repo.join("README.md"), "init\n")?;
    git(&repo, &["add", "README.md"])?;
    git(&repo, &["commit", "-m", "first"])?;

    let sha1 = git(&repo, &["rev-parse", "HEAD"])?;
    let short1 = &sha1[..8];
    assert_eq!(
        run_build_script(&bin, &repo, "0.9.0")?,
        format!("0.9.0-dev ({short1})")
    );

    git(&repo, &["tag", "v9.9.9"])?;
    assert_eq!(
        run_build_script(&bin, &repo, "0.9.0")?,
        format!("0.9.0-dev ({short1})")
    );

    git(&repo, &["tag", "v0.9.0"])?;
    assert_eq!(
        run_build_script(&bin, &repo, "0.9.0")?,
        format!("0.9.0 ({short1})")
    );

    git(&repo, &["commit", "--allow-empty", "-m", "second"])?;
    let sha2 = git(&repo, &["rev-parse", "HEAD"])?;
    let short2 = &sha2[..8];
    assert_eq!(
        run_build_script(&bin, &repo, "0.9.0")?,
        format!("0.9.0-dev ({short2})")
    );

    git(&repo, &["tag", "-f", "-a", "v0.9.0", "-m", "release"])?;
    assert_eq!(
        run_build_script(&bin, &repo, "0.9.0")?,
        format!("0.9.0 ({short2})")
    );

    git(&repo, &["pack-refs", "--all"])?;
    assert_eq!(
        run_build_script(&bin, &repo, "0.9.0")?,
        format!("0.9.0 ({short2})")
    );

    git(&repo, &["tag", "-f", "v0.9.0"])?;
    git(&repo, &["pack-refs", "--all"])?;
    assert_eq!(
        run_build_script(&bin, &repo, "0.9.0")?,
        format!("0.9.0 ({short2})")
    );

    git(&repo, &["checkout", "-b", "feature/slash-test"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "slash"])?;
    git(&repo, &["pack-refs", "--all"])?;
    let sha3 = git(&repo, &["rev-parse", "HEAD"])?;
    let short3 = &sha3[..8];
    let slash_stdout = run_build_script_raw(&bin, &repo, "0.9.0")?;
    assert!(
        slash_stdout
            .lines()
            .any(|line| line == format!("cargo:rustc-env=JACKIN_VERSION=0.9.0-dev ({short3})")),
        "{slash_stdout}"
    );
    let expected_heads_rerun = format!(
        "cargo:rerun-if-changed={}",
        repo.join(".git/refs/heads").display()
    );
    assert!(
        slash_stdout
            .lines()
            .any(|line| line == expected_heads_rerun),
        "expected {expected_heads_rerun} in:\n{slash_stdout}"
    );
    Ok(())
}
