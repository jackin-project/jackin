// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use jackin_core::plain;
use jackin_usage::export::EXPORT_SCHEMA;
use rustix::fs::{self as unix_fs, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use tokio_util::sync::CancellationToken;

use crate::app::App;
use crate::cli::UsageAppInstallArgs;
use crate::error::CommandError;
use crate::paths::absolutize;

use super::{
    BUNDLE_NAME, Bundle, EXECUTABLE, Located, ensure_non_symlink_dir, entry_exists, fs_error,
    locate, run_tool, stderr_text, target_dir,
};

const STAGING_PREFIX: &str = ".Jackin Usage.installing-";
const PREVIOUS_NAME: &str = ".Jackin Usage.previous";
const LOCK_NAME: &str = ".Jackin Usage.install.lock";
const EXIT_POLLS: u32 = 50;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);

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

struct SyncStaging(Option<PathBuf>);

impl SyncStaging {
    fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }

    fn disarm(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for SyncStaging {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            drop(fs::remove_dir_all(dir));
        }
    }
}

struct InstallLock {
    path: PathBuf,
    file: File,
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        if let (Ok(fd_meta), Ok(path_meta)) =
            (self.file.metadata(), fs::symlink_metadata(&self.path))
            && (fd_meta.dev(), fd_meta.ino()) == (path_meta.dev(), path_meta.ino())
        {
            drop(fs::remove_file(&self.path));
        }
    }
}

struct InstallResources {
    lock: Option<InstallLock>,
    staging: Option<PathBuf>,
}

impl Drop for InstallResources {
    fn drop(&mut self) {
        cleanup_session(self.staging.take(), self.lock.take());
    }
}

struct InstallSession(Option<InstallResources>);

impl InstallSession {
    fn new(lock: InstallLock) -> Self {
        Self(Some(InstallResources {
            lock: Some(lock),
            staging: None,
        }))
    }

    fn take_resources(&mut self) -> Result<InstallResources, CommandError> {
        self.0
            .take()
            .ok_or_else(|| CommandError::Session("install lock missing".into()))
    }

    fn restore(&mut self, resources: InstallResources) {
        self.0 = Some(resources);
    }

    async fn finish(mut self) {
        let Some(resources) = self.0.take() else {
            return;
        };
        drop(tokio::task::spawn_blocking(move || drop(resources)).await);
    }
}

impl Drop for InstallSession {
    fn drop(&mut self) {
        let Some(resources) = self.0.take() else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            drop(handle.spawn_blocking(move || drop(resources)));
        } else {
            drop(resources);
        }
    }
}

fn cleanup_session(staging: Option<PathBuf>, lock: Option<InstallLock>) {
    if let Some(dir) = staging {
        drop(fs::remove_dir_all(dir));
    }
    drop(lock);
}

struct PreparedInstall {
    staging_dir: PathBuf,
    bundle: PathBuf,
    version: String,
    unchanged: bool,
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

fn try_acquire_lock(dir: &Path) -> Result<Option<InstallLock>, CommandError> {
    fs::create_dir_all(dir).map_err(|e| fs_error("create", dir, &e))?;
    let lock_path = dir.join(LOCK_NAME);
    loop {
        let fd = unix_fs::open(
            &lock_path,
            OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|e| {
            let io_err = std::io::Error::from(e);
            CommandError::Environment(format!("cannot lock {}: {io_err}", lock_path.display()))
        })?;
        let file = File::from(fd);
        let meta = file
            .metadata()
            .map_err(|e| fs_error("inspect", &lock_path, &e))?;
        if !meta.is_file() || meta.nlink() > 1 {
            return Err(CommandError::Environment(format!(
                "{} must be a regular single-link lock file",
                lock_path.display()
            )));
        }
        if meta.nlink() == 0 {
            continue;
        }
        match rustix::io::retry_on_intr(|| {
            unix_fs::flock(&file, FlockOperation::NonBlockingLockExclusive)
        }) {
            Ok(()) => {}
            Err(Errno::WOULDBLOCK) => return Ok(None),
            Err(e) => {
                let io_err = std::io::Error::from(e);
                return Err(CommandError::Environment(format!(
                    "cannot lock {}: {io_err}",
                    lock_path.display()
                )));
            }
        }
        let path_meta = match fs::symlink_metadata(&lock_path) {
            Ok(path_meta) => path_meta,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(fs_error("inspect", &lock_path, &e)),
        };
        if (path_meta.dev(), path_meta.ino()) == (meta.dev(), meta.ino()) {
            return Ok(Some(InstallLock {
                path: lock_path,
                file,
            }));
        }
    }
}

fn check_cancelled(cancel: &CancellationToken, message: &str) -> Result<(), CommandError> {
    if cancel.is_cancelled() {
        return Err(CommandError::Cancelled(message.into()));
    }
    Ok(())
}

async fn acquire_install_lock(
    dir: &Path,
    cancel: &CancellationToken,
) -> Result<InstallLock, CommandError> {
    loop {
        check_cancelled(cancel, "cancelled while waiting for install lock")?;
        let lock_dir = dir.to_owned();
        if let Some(lock) = tokio::task::spawn_blocking(move || try_acquire_lock(&lock_dir))
            .await
            .map_err(|e| CommandError::Session(e.to_string()))??
        {
            if let Err(cancelled) =
                check_cancelled(cancel, "cancelled while waiting for install lock")
            {
                drop(tokio::task::spawn_blocking(move || drop(lock)).await);
                return Err(cancelled);
            }
            return Ok(lock);
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(CommandError::Cancelled(
                    "cancelled while waiting for install lock".into(),
                ));
            }
            () = tokio::time::sleep(LOCK_POLL_INTERVAL) => {}
        }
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
    let macos_dir = bundle.join("Contents/MacOS");
    ensure_non_symlink_dir(&macos_dir, "a directory").map_err(refuse)?;
    let executable = macos_dir.join(EXECUTABLE);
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

fn prepare_install(
    source: &Source,
    dir: &Path,
    target: &Path,
) -> Result<PreparedInstall, CommandError> {
    settle(dir)?;
    if entry_exists(target)? {
        Bundle::verify_ownership(target).map_err(|e| {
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
    let mut staging = SyncStaging(Some(path));
    let staging_path = staging
        .path()
        .ok_or_else(|| CommandError::Session("staging directory missing".into()))?
        .to_owned();
    let bundle = extract(source, &staging_path)?;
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
    let unchanged = identical(&bundle, target)?;
    let staging_dir = staging
        .disarm()
        .ok_or_else(|| CommandError::Session("staging directory missing".into()))?;
    Ok(PreparedInstall {
        staging_dir,
        bundle,
        version: info.version,
        unchanged,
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

async fn stop_running(app: &App) -> Result<(), CommandError> {
    check_cancelled(&app.cancel, "cancelled while stopping Jackin Usage")?;
    app.deps
        .app_launcher
        .send_term()
        .await
        .map_err(CommandError::Environment)?;
    check_cancelled(&app.cancel, "cancelled while stopping Jackin Usage")?;
    let poll = app.deps.app_launcher.poll_interval();
    for _ in 0..EXIT_POLLS {
        let running = app
            .deps
            .app_launcher
            .is_running()
            .await
            .map_err(CommandError::Environment)?;
        check_cancelled(&app.cancel, "cancelled while stopping Jackin Usage")?;
        if !running {
            return Ok(());
        }
        tokio::select! {
            biased;
            () = app.cancel.cancelled() => {
                return Err(CommandError::Cancelled(
                    "cancelled while stopping Jackin Usage".into(),
                ));
            }
            () = tokio::time::sleep(poll) => {}
        }
    }
    Err(CommandError::Environment(
        "Jackin Usage did not stop after SIGTERM; quit it and retry".into(),
    ))
}

async fn run_locked(
    app: &mut App,
    session: &mut InstallSession,
    source: Source,
    dir: &Path,
    target: &Path,
    restart: bool,
) -> Result<(), CommandError> {
    check_cancelled(&app.cancel, "cancelled before preparing Jackin Usage")?;
    let stage_dir = dir.to_owned();
    let stage_target = target.to_owned();
    let mut resources = session.take_resources()?;
    let (resources, prepared) = tokio::task::spawn_blocking(move || {
        let outcome = prepare_install(&source, &stage_dir, &stage_target);
        if let Ok(prepared) = &outcome {
            resources.staging = Some(prepared.staging_dir.clone());
        }
        (resources, outcome)
    })
    .await
    .map_err(|e| CommandError::Session(e.to_string()))?;
    session.restore(resources);
    let prepared = prepared?;
    check_cancelled(&app.cancel, "cancelled while preparing Jackin Usage")?;
    let running = app
        .deps
        .app_launcher
        .is_running()
        .await
        .map_err(CommandError::Environment)?;
    check_cancelled(&app.cancel, "cancelled before updating Jackin Usage")?;
    if prepared.unchanged {
        app.io.note(&format!(
            "Jackin Usage {} is already installed in {}",
            plain(&prepared.version),
            plain(dir.display())
        ));
        if restart && running {
            stop_running(app).await?;
        }
        return Ok(());
    }
    if running {
        if restart {
            stop_running(app).await?;
        } else {
            app.io.note(
                "Jackin Usage is running and keeps its previous version until it restarts; use --restart to restart it",
            );
        }
    }
    check_cancelled(&app.cancel, "cancelled before updating Jackin Usage")?;
    let bundle = prepared.bundle;
    let swap_dir = dir.to_owned();
    let resources = session.take_resources()?;
    let (resources, swapped) = tokio::task::spawn_blocking(move || {
        let outcome = swap(&swap_dir, &bundle);
        (resources, outcome)
    })
    .await
    .map_err(|e| CommandError::Session(e.to_string()))?;
    session.restore(resources);
    swapped?;
    app.io.note(&format!(
        "Installed Jackin Usage {} in {}",
        plain(&prepared.version),
        plain(target.display())
    ));
    Ok(())
}

pub(super) async fn run(app: &mut App, args: UsageAppInstallArgs) -> Result<(), CommandError> {
    if args.from.as_os_str().is_empty() {
        return Err(CommandError::Argument("--from must not be empty".into()));
    }
    check_cancelled(&app.cancel, "cancelled before installing Jackin Usage")?;
    let from = absolutize(&args.from, &app.cwd)?.as_path().to_owned();
    let dir = target_dir(app, args.dir)?;
    let target = dir.join(BUNDLE_NAME);
    let source = tokio::task::spawn_blocking(move || Source::classify(&from))
        .await
        .map_err(|e| CommandError::Session(e.to_string()))??;
    let lock = acquire_install_lock(&dir, &app.cancel).await?;
    let mut session = InstallSession::new(lock);
    let outcome = run_locked(app, &mut session, source, &dir, &target, args.restart).await;
    session.finish().await;
    outcome?;
    check_cancelled(&app.cancel, "cancelled before opening Jackin Usage")?;
    app.deps
        .app_launcher
        .open(&target)
        .await
        .map_err(CommandError::Environment)
}

fn remove_installed(dir: &Path, target: &Path) -> Result<bool, CommandError> {
    settle(dir)?;
    if !entry_exists(target)? {
        return Ok(false);
    }
    Bundle::verify_ownership(target).map_err(|e| {
        CommandError::Environment(format!(
            "{} is not Jackin Usage and is left in place: {e}",
            target.display()
        ))
    })?;
    remove_entry(target)?;
    Ok(true)
}

pub(super) async fn uninstall(app: &mut App, dir: Option<PathBuf>) -> Result<(), CommandError> {
    check_cancelled(&app.cancel, "cancelled before uninstalling Jackin Usage")?;
    let (dir, searched) = match dir {
        Some(dir) => {
            let dir = target_dir(app, Some(dir))?;
            let searched = dir.display().to_string();
            (dir, searched)
        }
        None => match locate(app).await? {
            Located::Both(search) => {
                return Err(CommandError::Argument(format!(
                    "Jackin Usage is installed in {}; pass --dir to choose which one to remove",
                    search.names()
                )));
            }
            Located::Absent(search) => {
                let searched = search.names();
                (search.user, searched)
            }
            Located::Present(dir) => {
                let searched = dir.display().to_string();
                (dir, searched)
            }
        },
    };
    let check_dir = dir.clone();
    let dir_exists = tokio::task::spawn_blocking(move || entry_exists(&check_dir))
        .await
        .map_err(|e| CommandError::Session(e.to_string()))??;
    let target = dir.join(BUNDLE_NAME);
    let removed = if dir_exists {
        let lock = acquire_install_lock(&dir, &app.cancel).await?;
        let mut session = InstallSession::new(lock);
        if let Err(cancelled) =
            check_cancelled(&app.cancel, "cancelled before uninstalling Jackin Usage")
        {
            session.finish().await;
            return Err(cancelled);
        }
        let remove_dir = dir.clone();
        let remove_target = target.clone();
        let resources = session.take_resources()?;
        let result = tokio::task::spawn_blocking(move || {
            let outcome = remove_installed(&remove_dir, &remove_target);
            (resources, outcome)
        })
        .await;
        match result {
            Ok((resources, outcome)) => {
                session.restore(resources);
                session.finish().await;
                outcome?
            }
            Err(error) => {
                session.finish().await;
                return Err(CommandError::Session(error.to_string()));
            }
        }
    } else {
        false
    };
    app.io.note(&if removed {
        format!("Removed {}", plain(target.display()))
    } else {
        format!("Jackin Usage is not installed in {}", plain(&searched))
    });
    Ok(())
}
