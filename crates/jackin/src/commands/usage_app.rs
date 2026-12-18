// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod install;
mod launch;
mod status;

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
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

fn user_applications(app: &App) -> PathBuf {
    app.deps.host.home.as_path().join("Applications")
}

fn target_dir(app: &App, dir: Option<PathBuf>) -> Result<PathBuf, CommandError> {
    match dir {
        Some(dir) => {
            if dir.as_os_str().is_empty() {
                return Err(CommandError::Argument("--dir must not be empty".into()));
            }
            Ok(absolutize(&dir, &app.cwd)?.as_path().to_owned())
        }
        None => Ok(user_applications(app)),
    }
}

struct Search {
    user: PathBuf,
    system: PathBuf,
}

impl Search {
    fn names(&self) -> String {
        format!("{} or {}", self.user.display(), self.system.display())
    }
}

enum Located {
    Absent(Search),
    Present(PathBuf),
    Both(Search),
}

impl Located {
    fn dir(&self) -> &Path {
        match self {
            Located::Absent(search) | Located::Both(search) => &search.user,
            Located::Present(dir) => dir,
        }
    }

    fn bundle(&self) -> PathBuf {
        self.dir().join(BUNDLE_NAME)
    }
}

fn locate_in(search: Search) -> Result<Located, CommandError> {
    let in_user = entry_exists(&search.user.join(BUNDLE_NAME))?;
    let in_system = search.system != search.user && entry_exists(&search.system.join(BUNDLE_NAME))?;
    Ok(match (in_user, in_system) {
        (true, true) => Located::Both(search),
        (true, false) => Located::Present(search.user),
        (false, true) => Located::Present(search.system),
        (false, false) => Located::Absent(search),
    })
}

async fn locate(app: &App) -> Result<Located, CommandError> {
    let search = Search {
        user: user_applications(app),
        system: app.deps.app_launcher.system_applications(),
    };
    tokio::task::spawn_blocking(move || locate_in(search))
        .await
        .map_err(|e| CommandError::Session(e.to_string()))?
}

fn fs_error(action: &str, path: &Path, e: &std::io::Error) -> CommandError {
    CommandError::Environment(format!("cannot {action} {}: {e}", path.display()))
}

fn entry_exists(path: &Path) -> Result<bool, CommandError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(fs_error("inspect", path, &e)),
    }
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

fn ensure_non_symlink_dir(path: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} is not {label}", path.display()));
    }
    Ok(())
}

fn ensure_bundle_plist(bundle: &Path) -> Result<PathBuf, String> {
    ensure_non_symlink_dir(bundle, "an app bundle directory")?;
    let contents = bundle.join("Contents");
    ensure_non_symlink_dir(&contents, "a directory")?;
    let plist = contents.join("Info.plist");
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
