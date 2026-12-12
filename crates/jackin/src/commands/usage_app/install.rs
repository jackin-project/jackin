// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use jackin_usage::export::EXPORT_SCHEMA;
use tokio_util::sync::CancellationToken;

use crate::app::App;
use crate::cli::UsageAppInstallArgs;
use crate::error::CommandError;
use crate::paths::absolutize;

use super::launch::{open_bundle, running};
use super::{BUNDLE_NAME, Bundle, EXECUTABLE, blocking, run_tool, stderr_text, target_dir};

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

fn entry_exists(path: &Path) -> Result<bool, CommandError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(fs_error("inspect", path, &e)),
    }
}

fn remove_entry(path: &Path) -> Result<(), CommandError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(fs_error("inspect", path, &e)),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        fs::remove_file(path).map_err(|e| fs_error("remove", path, &e))
    } else {
        fs::remove_dir_all(path).map_err(|e| fs_error("remove", path, &e))
    }
}

fn settle(dir: &Path) -> Result<(), CommandError> {
    fs::create_dir_all(dir).map_err(|e| fs_error("create", dir, &e))?;
    let target = dir.join(BUNDLE_NAME);
    let previous = dir.join(PREVIOUS_NAME);
    if entry_exists(&previous)? {
        if entry_exists(&target)? {
            remove_entry(&previous)?;
        } else {
            fs::rename(&previous, &target).map_err(|e| fs_error("restore", &previous, &e))?;
        }
    }
    let entries = fs::read_dir(dir).map_err(|e| fs_error("read", dir, &e))?;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
        {
            remove_entry(&entry.path())?;
        }
    }
    Ok(())
}

fn extract(source: &Source, staging: &Path) -> Result<PathBuf, CommandError> {
    let (extracted, bundle) = match source {
        Source::Bundle(from) => (
            run_tool(
                Command::new("/usr/bin/ditto"),
                "/usr/bin/ditto",
                &[from.as_os_str(), staging.join(BUNDLE_NAME).as_os_str()],
            )?,
            Some(staging.join(BUNDLE_NAME)),
        ),
        Source::Zip(from) => (
            run_tool(
                Command::new("/usr/bin/ditto"),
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
        .filter(|path| path.extension().and_then(OsStr::to_str) == Some("app"))
        .collect();
    match (apps.pop(), apps.is_empty()) {
        (Some(app), true) => {
            let meta = fs::symlink_metadata(&app).map_err(|e| fs_error("inspect", &app, &e))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(CommandError::Argument(
                    "not a Jackin Usage app: bundle is not a directory".into(),
                ));
            }
            Ok(app)
        }
        (found, _) => Err(CommandError::Argument(format!(
            "the zip must hold exactly one .app, found {}",
            apps.len() + usize::from(found.is_some())
        ))),
    }
}

fn validate(bundle: &Path) -> Result<Bundle, CommandError> {
    let refuse = |why: String| CommandError::Argument(format!("not a Jackin Usage app: {why}"));
    let info = Bundle::read_ours(bundle).map_err(refuse)?;
    if info.schema != EXPORT_SCHEMA {
        return Err(CommandError::Environment(format!(
            "the app expects schema {}, this jackin emits {EXPORT_SCHEMA}",
            info.schema
        )));
    }
    let executable = bundle.join("Contents/MacOS").join(EXECUTABLE);
    let exe_meta = fs::symlink_metadata(&executable)
        .map_err(|e| refuse(format!("missing executable {}: {e}", executable.display())))?;
    if exe_meta.file_type().is_symlink()
        || !exe_meta.is_file()
        || (exe_meta.permissions().mode() & 0o111) == 0
    {
        return Err(refuse(format!(
            "{} is not an executable file",
            executable.display()
        )));
    }
    let signature = run_tool(
        Command::new("/usr/bin/codesign"),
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
    if entry_exists(&target)? {
        Bundle::verify_ownership(&target).map_err(|e| {
            CommandError::Environment(format!(
                "{} exists and is not Jackin Usage: {e}",
                target.display()
            ))
        })?;
    }
    let path = dir.join(format!("{STAGING_PREFIX}{}", std::process::id()));
    DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(|e| fs_error("create", &path, &e))?;
    let staging = Staging(path);
    let bundle = extract(source, &staging.0)?;
    let info = validate(&bundle)?;
    let cleared = run_tool(
        Command::new("/usr/bin/xattr"),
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
    let meta = match fs::symlink_metadata(installed) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(fs_error("inspect", installed, &e)),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(false);
    }
    let diff = run_tool(
        Command::new("/usr/bin/diff"),
        "/usr/bin/diff",
        &[OsStr::new("-rq"), staged.as_os_str(), installed.as_os_str()],
    )?;
    if !diff.status.success() {
        return Ok(false);
    }
    let sig = run_tool(
        Command::new("/usr/bin/codesign"),
        "/usr/bin/codesign",
        &[
            OsStr::new("--verify"),
            OsStr::new("--strict"),
            installed.as_os_str(),
        ],
    )?;
    if !sig.status.success() {
        return Ok(false);
    }
    let quarantine = run_tool(
        Command::new("/usr/bin/xattr"),
        "/usr/bin/xattr",
        &[
            OsStr::new("-pr"),
            OsStr::new("com.apple.quarantine"),
            installed.as_os_str(),
        ],
    )?;
    Ok(quarantine.stdout.is_empty())
}

fn swap(dir: &Path, staged: &Path) -> Result<(), CommandError> {
    let target = dir.join(BUNDLE_NAME);
    let previous = dir.join(PREVIOUS_NAME);
    let had_old = entry_exists(&target)?;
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

async fn stop_running(cancel: &CancellationToken) -> Result<(), CommandError> {
    blocking(|| {
        let output = run_tool(
            Command::new("/usr/bin/pkill"),
            "/usr/bin/pkill",
            &[
                OsStr::new("-TERM"),
                OsStr::new("-x"),
                OsStr::new(EXECUTABLE),
            ],
        )?;
        match output.status.code() {
            Some(0 | 1) => Ok(()),
            _ => Err(CommandError::Environment(format!(
                "cannot stop Jackin Usage: {}",
                stderr_text(&output)
            ))),
        }
    })
    .await?;
    for _ in 0..EXIT_POLLS {
        if !blocking(running).await? {
            return Ok(());
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CommandError::Cancelled("cancelled while stopping Jackin Usage".into())),
            () = tokio::time::sleep(EXIT_POLL_INTERVAL) => {}
        }
    }
    Err(CommandError::Environment(
        "Jackin Usage did not stop after SIGTERM; quit it and retry".into(),
    ))
}

pub(super) async fn run(app: &mut App, args: UsageAppInstallArgs) -> Result<(), CommandError> {
    if args.from.as_os_str().is_empty() {
        return Err(CommandError::Argument("--from must not be empty".into()));
    }
    let from = absolutize(&args.from, &app.cwd)?.as_path().to_owned();
    let dir = target_dir(app, args.dir)?;
    let target = dir.join(BUNDLE_NAME);
    let (staged, unchanged) = {
        let dir = dir.clone();
        let target = target.clone();
        blocking(move || {
            let source = Source::classify(&from)?;
            let staged = stage(&source, &dir)?;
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
        if args.restart && blocking(running).await? {
            stop_running(&app.cancel).await?;
        }
    } else {
        if blocking(running).await? {
            if args.restart {
                stop_running(&app.cancel).await?;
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
            if !entry_exists(&target)? {
                return Ok(false);
            }
            Bundle::verify_ownership(&target).map_err(|e| {
                CommandError::Environment(format!(
                    "{} is not Jackin Usage and is left in place: {e}",
                    target.display()
                ))
            })?;
            remove_entry(&target)?;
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
