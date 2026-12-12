// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::app::App;
use crate::error::CommandError;

use super::{BUNDLE_NAME, Bundle, EXECUTABLE, blocking, run_tool, stderr_text, target_dir};

pub(super) async fn open(app: &mut App) -> Result<(), CommandError> {
    let dir = target_dir(app, None)?;
    blocking(move || {
        let bundle = dir.join(BUNDLE_NAME);
        match fs::symlink_metadata(&bundle) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(CommandError::Environment(format!(
                    "Jackin Usage is not installed in {}; run jackin usage app install --from <PATH>",
                    dir.display()
                )));
            }
            Err(e) => {
                return Err(CommandError::Environment(format!(
                    "cannot inspect {}: {e}",
                    bundle.display()
                )));
            }
        }
        Bundle::read_ours(&bundle).map_err(|e| {
            CommandError::Environment(format!("{} is not Jackin Usage: {e}", bundle.display()))
        })?;
        open_bundle(&bundle)
    })
    .await
}

pub(super) fn open_bundle(bundle: &Path) -> Result<(), CommandError> {
    let bundle: PathBuf = std::path::absolute(bundle).map_err(|e| {
        CommandError::Environment(format!("cannot resolve {}: {e}", bundle.display()))
    })?;
    let output = run_tool(
        Command::new("/usr/bin/open"),
        "/usr/bin/open",
        &[bundle.as_os_str()],
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(CommandError::Environment(format!(
            "cannot open {}: {}",
            bundle.display(),
            stderr_text(&output)
        )))
    }
}

pub(super) fn running() -> Result<bool, CommandError> {
    let output = run_tool(
        Command::new("/usr/bin/pgrep"),
        "/usr/bin/pgrep",
        &[OsStr::new("-x"), OsStr::new(EXECUTABLE)],
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(CommandError::Environment(format!(
            "cannot check running Jackin Usage: {}",
            stderr_text(&output)
        ))),
    }
}
