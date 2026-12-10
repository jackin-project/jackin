// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod install;
mod launch;
mod status;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use jackin_core::HostPath;

use crate::app::App;
use crate::cli::{UsageAppArgs, UsageAppCommand};
use crate::error::CommandError;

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
        Some(dir) => Ok(HostPath::resolve(&dir, &app.cwd)?.as_path().to_owned()),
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

fn tool(program: &str, args: &[&OsStr]) -> Result<Output, CommandError> {
    let failed = |e: std::io::Error| CommandError::Environment(format!("cannot run {program}: {e}"));
    Command::new(program)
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
    identifier: String,
    executable: String,
    version: String,
    schema: u32,
}

impl Bundle {
    fn read(bundle: &Path) -> Result<Bundle, String> {
        let plist = bundle.join("Contents/Info.plist");
        let key = |key: &str| -> Result<String, String> {
            let output = tool(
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
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
            } else {
                Err(format!("{} has no {key}", plist.display()))
            }
        };
        let raw_schema = key(SCHEMA_KEY)?;
        Ok(Bundle {
            identifier: key("CFBundleIdentifier")?,
            executable: key("CFBundleExecutable")?,
            version: key("CFBundleShortVersionString")?,
            schema: raw_schema
                .parse()
                .map_err(|_| format!("{SCHEMA_KEY} {raw_schema:?} is not a schema number"))?,
        })
    }

    fn ours(bundle: &Path) -> Result<Bundle, String> {
        let found = Bundle::read(bundle)?;
        if found.identifier == BUNDLE_ID {
            Ok(found)
        } else {
            Err(format!(
                "identifier {} is not {BUNDLE_ID}",
                found.identifier
            ))
        }
    }
}
