// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jackin_usage::export::EXPORT_SCHEMA;

use crate::app::App;
use crate::cli::UsageAppInstallArgs;
use crate::error::CommandError;

use super::launch::{open_bundle, running};
use super::{
    BUNDLE_ID, BUNDLE_NAME, Bundle, EXECUTABLE, blocking, stderr_text, target_dir, tool,
};

const STAGING_PREFIX: &str = ".Jackin Usage.installing-";
const PREVIOUS_NAME: &str = ".Jackin Usage.previous";
const EXIT_POLLS: u32 = 50;
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(100);

enum Source {
    Bundle(PathBuf),
    Zip(PathBuf),
}

impl Source {
    fn classify(from: &Path) -> Result<Source, CommandError> {
        let extension = from.extension().and_then(OsStr::to_str);
        match extension {
            Some("app") if from.is_dir() => Ok(Source::Bundle(from.to_owned())),
            Some("zip") if from.is_file() => Ok(Source::Zip(from.to_owned())),
            _ => Err(CommandError::Argument(format!(
                "--from {} is not an .app directory or a .zip file",
                from.display()
            ))),
        }
    }
}

struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

struct Staged {
    _staging: Staging,
    bundle: PathBuf,
    info: Bundle,
}

fn fs_error(action: &str, path: &Path, e: &std::io::Error) -> CommandError {
    CommandError::Environment(format!("cannot {action} {}: {e}", path.display()))
}

fn settle(dir: &Path) -> Result<(), CommandError> {
    fs::create_dir_all(dir).map_err(|e| fs_error("create", dir, &e))?;
    let target = dir.join(BUNDLE_NAME);
    let previous = dir.join(PREVIOUS_NAME);
    if previous.exists() {
        if target.exists() {
            fs::remove_dir_all(&previous).map_err(|e| fs_error("remove", &previous, &e))?;
        } else {
            fs::rename(&previous, &target).map_err(|e| fs_error("restore", &previous, &e))?;
        }
    }
    let entries = fs::read_dir(dir).map_err(|e| fs_error("read", dir, &e))?;
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(STAGING_PREFIX) {
            let stale = entry.path();
            fs::remove_dir_all(&stale).map_err(|e| fs_error("remove", &stale, &e))?;
        }
    }
    Ok(())
}

fn extract(source: &Source, staging: &Path) -> Result<PathBuf, CommandError> {
    let (extracted, bundle) = match source {
        Source::Bundle(from) => (
            tool(
                "/usr/bin/ditto",
                &[from.as_os_str(), staging.join(BUNDLE_NAME).as_os_str()],
            )?,
            Some(staging.join(BUNDLE_NAME)),
        ),
        Source::Zip(from) => (
            tool(
                "/usr/bin/ditto",
                &[
                    OsStr::new("-x"),
                    OsStr::new("-k"),
                    from.as_os_str(),
                    staging.as_os_str(),
                ],
            )?,
            None,
        ),
    };
    if !extracted.status.success() {
        return Err(CommandError::Argument(format!(
            "cannot unpack --from: {}",
            stderr_text(&extracted)
        )));
    }
    if let Some(bundle) = bundle {
        return Ok(bundle);
    }
    let mut apps: Vec<PathBuf> = fs::read_dir(staging)
        .map_err(|e| fs_error("read", staging, &e))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "app") && path.is_dir())
        .collect();
    match (apps.pop(), apps.is_empty()) {
        (Some(app), true) => Ok(app),
        (found, _) => Err(CommandError::Argument(format!(
            "the zip must hold exactly one .app, found {}",
            apps.len() + usize::from(found.is_some())
        ))),
    }
}

fn validate(bundle: &Path) -> Result<Bundle, CommandError> {
    let refuse = |why: String| CommandError::Argument(format!("not a Jackin Usage app: {why}"));
    let info = Bundle::read(bundle).map_err(refuse)?;
    if info.identifier != BUNDLE_ID {
        return Err(refuse(format!(
            "CFBundleIdentifier is {}, expected {BUNDLE_ID}",
            info.identifier
        )));
    }
    if info.executable != EXECUTABLE {
        return Err(refuse(format!(
            "CFBundleExecutable is {}, expected {EXECUTABLE}",
            info.executable
        )));
    }
    if info.schema != EXPORT_SCHEMA {
        return Err(CommandError::Environment(format!(
            "the app expects schema {}, this jackin emits {EXPORT_SCHEMA}",
            info.schema
        )));
    }
    let signature = tool(
        "/usr/bin/codesign",
        &[
            OsStr::new("--verify"),
            OsStr::new("--strict"),
            bundle.as_os_str(),
        ],
    )?;
    if !signature.status.success() {
        return Err(refuse(format!(
            "the code signature is invalid: {}",
            stderr_text(&signature)
        )));
    }
    Ok(info)
}

fn stage(source: &Source, dir: &Path) -> Result<Staged, CommandError> {
    settle(dir)?;
    let target = dir.join(BUNDLE_NAME);
    if target.exists() {
        Bundle::ours(&target).map_err(|e| {
            CommandError::Environment(format!(
                "{} exists and is not Jackin Usage: {e}",
                target.display()
            ))
        })?;
    }
    let path = dir.join(format!("{STAGING_PREFIX}{}", std::process::id()));
    fs::create_dir(&path).map_err(|e| fs_error("create", &path, &e))?;
    let staging = Staging(path);
    let bundle = extract(source, &staging.0)?;
    let info = validate(&bundle)?;
    let cleared = tool(
        "/usr/bin/xattr",
        &[
            OsStr::new("-dr"),
            OsStr::new("com.apple.quarantine"),
            bundle.as_os_str(),
        ],
    )?;
    if !cleared.status.success() {
        return Err(CommandError::Environment(format!(
            "cannot clear the quarantine mark: {}",
            stderr_text(&cleared)
        )));
    }
    Ok(Staged {
        _staging: staging,
        bundle,
        info,
    })
}

fn identical(staged: &Path, installed: &Path) -> Result<bool, CommandError> {
    if !installed.exists() {
        return Ok(false);
    }
    Ok(tool(
        "/usr/bin/diff",
        &[
            OsStr::new("-rq"),
            staged.as_os_str(),
            installed.as_os_str(),
        ],
    )?
    .status
    .success())
}

fn swap(dir: &Path, staged: &Path) -> Result<(), CommandError> {
    let target = dir.join(BUNDLE_NAME);
    let previous = dir.join(PREVIOUS_NAME);
    let had_old = target.exists();
    if had_old {
        fs::rename(&target, &previous).map_err(|e| fs_error("move aside", &target, &e))?;
    }
    if let Err(e) = fs::rename(staged, &target) {
        if had_old {
            drop(fs::rename(&previous, &target));
        }
        return Err(fs_error("install", &target, &e));
    }
    if had_old {
        fs::remove_dir_all(&previous).map_err(|e| fs_error("remove", &previous, &e))?;
    }
    Ok(())
}

async fn stop_running() -> Result<(), CommandError> {
    blocking(|| {
        tool(
            "/usr/bin/pkill",
            &[OsStr::new("-TERM"), OsStr::new("-x"), OsStr::new(EXECUTABLE)],
        )
        .map(drop)
    })
    .await?;
    for _ in 0..EXIT_POLLS {
        if !blocking(running).await? {
            break;
        }
        tokio::time::sleep(EXIT_POLL_INTERVAL).await;
    }
    Ok(())
}

pub(super) async fn run(app: &mut App, args: UsageAppInstallArgs) -> Result<(), CommandError> {
    let from = jackin_core::HostPath::resolve(&args.from, &app.cwd)?
        .as_path()
        .to_owned();
    let dir = target_dir(app, args.dir)?;
    let target = dir.join(BUNDLE_NAME);
    let (staged, unchanged) = {
        let dir = dir.clone();
        let target = target.clone();
        blocking(move || {
            let staged = stage(&Source::classify(&from)?, &dir)?;
            let unchanged = identical(&staged.bundle, &target)?;
            Ok((staged, unchanged))
        })
        .await?
    };
    if unchanged {
        app.io.note(&format!(
            "Jackin Usage {} is already installed in {}",
            staged.info.version,
            dir.display()
        ));
    } else {
        if blocking(running).await? {
            if args.restart {
                stop_running().await?;
            } else {
                app.io.note(
                    "Jackin Usage is running and keeps its previous version until it restarts; use --restart to restart it",
                );
            }
        }
        let bundle = staged.bundle.clone();
        let dir = dir.clone();
        blocking(move || swap(&dir, &bundle)).await?;
        app.io.note(&format!(
            "Installed Jackin Usage {} in {}",
            staged.info.version,
            target.display()
        ));
    }
    drop(staged);
    blocking(move || open_bundle(&target)).await
}

pub(super) async fn uninstall(app: &mut App, dir: Option<PathBuf>) -> Result<(), CommandError> {
    let dir = target_dir(app, dir)?;
    let target = dir.join(BUNDLE_NAME);
    let removed = {
        let target = target.clone();
        blocking(move || {
            if !target.exists() {
                return Ok(false);
            }
            Bundle::ours(&target).map_err(|e| {
                CommandError::Environment(format!(
                    "{} is not Jackin Usage and is left in place: {e}",
                    target.display()
                ))
            })?;
            fs::remove_dir_all(&target).map_err(|e| fs_error("remove", &target, &e))?;
            Ok(true)
        })
        .await?
    };
    app.io.note(&if removed {
        format!("Removed {}", target.display())
    } else {
        format!("Jackin Usage is not installed in {}", dir.display())
    });
    Ok(())
}
