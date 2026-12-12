// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod install;
mod launch;
mod status;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::app::App;
use crate::cli::{UsageAppArgs, UsageAppCommand};
use crate::error::CommandError;
use crate::paths::absolutize;

const BUNDLE_NAME: &str = "Jackin Usage.app";
const BUNDLE_ID: &str = "com.jackin-project.usage";
const EXECUTABLE: &str = "JackinUsage";
const SCHEMA_KEY: &str = "JackinUsageSchema";

pub(super) async fn run(app: &mut App, args: UsageAppArgs) -> Result<(), CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(CommandError::Environment(
            "Jackin Usage is a macOS app".into(),
        ));
    }
    match args.command {
        None | Some(UsageAppCommand::Open) => launch::open(app).await,
        Some(UsageAppCommand::Install(args)) => install::run(app, args).await,
        Some(UsageAppCommand::Status { json }) => status::run(app, json).await,
        Some(UsageAppCommand::Uninstall { dir }) => install::uninstall(app, dir).await,
    }
}

fn target_dir(app: &App, dir: Option<PathBuf>) -> Result<PathBuf, CommandError> {
    match dir {
        Some(dir) => {
            if dir.as_os_str().is_empty() {
                return Err(CommandError::Argument("--dir must not be empty".into()));
            }
            Ok(absolutize(&dir, &app.cwd)?.as_path().to_owned())
        }
        None => Ok(app.deps.host.home.as_path().join("Applications")),
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, CommandError> + Send + 'static,
) -> Result<T, CommandError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| CommandError::Session(e.to_string()))?
}

fn run_tool(mut command: Command, program: &str, args: &[&OsStr]) -> Result<Output, CommandError> {
    let failed =
        |e: std::io::Error| CommandError::Environment(format!("cannot run {program}: {e}"));
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?
        .wait_with_output()
        .map_err(failed)
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_owned()
}

struct Bundle {
    version: String,
    schema: u32,
}

fn ensure_bundle_plist(bundle: &Path) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(bundle).map_err(|e| format!("{}: {e}", bundle.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "{} is not an app bundle directory",
            bundle.display()
        ));
    }
    let plist = bundle.join("Contents/Info.plist");
    let plist_meta =
        fs::symlink_metadata(&plist).map_err(|e| format!("{}: {e}", plist.display()))?;
    if plist_meta.file_type().is_symlink() || !plist_meta.is_file() {
        return Err(format!("{} is not a regular file", plist.display()));
    }
    Ok(plist)
}

fn plutil_key(plist: &Path, key: &str) -> Result<String, String> {
    let output = run_tool(
        Command::new("/usr/bin/plutil"),
        "/usr/bin/plutil",
        &[
            OsStr::new("-extract"),
            OsStr::new(key),
            OsStr::new("raw"),
            OsStr::new("-o"),
            OsStr::new("-"),
            plist.as_os_str(),
        ],
    )
    .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("{} has no {key}", plist.display()));
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if value.is_empty() {
        return Err(format!("{} has empty {key}", plist.display()));
    }
    Ok(value)
}

impl Bundle {
    fn verify_ownership(bundle: &Path) -> Result<(), String> {
        let plist = ensure_bundle_plist(bundle)?;
        let identifier = plutil_key(&plist, "CFBundleIdentifier")?;
        if identifier == BUNDLE_ID {
            Ok(())
        } else {
            Err(format!(
                "CFBundleIdentifier is {identifier}, expected {BUNDLE_ID}"
            ))
        }
    }

    fn read_ours(bundle: &Path) -> Result<Bundle, String> {
        let plist = ensure_bundle_plist(bundle)?;
        let identifier = plutil_key(&plist, "CFBundleIdentifier")?;
        if identifier != BUNDLE_ID {
            return Err(format!(
                "CFBundleIdentifier is {identifier}, expected {BUNDLE_ID}"
            ));
        }
        let executable = plutil_key(&plist, "CFBundleExecutable")?;
        if executable != EXECUTABLE {
            return Err(format!(
                "CFBundleExecutable is {executable}, expected {EXECUTABLE}"
            ));
        }
        let version = plutil_key(&plist, "CFBundleShortVersionString")?;
        let raw_schema = plutil_key(&plist, SCHEMA_KEY)?;
        let schema = raw_schema
            .parse()
            .map_err(|_| format!("{SCHEMA_KEY} {raw_schema:?} is not a schema number"))?;
        Ok(Bundle { version, schema })
    }
}
