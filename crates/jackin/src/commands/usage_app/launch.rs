// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::app::App;
use crate::error::CommandError;

use super::{BUNDLE_NAME, Bundle, blocking, stderr_text, target_dir, tool};

pub(super) async fn open(app: &mut App) -> Result<(), CommandError> {
    let dir = target_dir(app, None)?;
    blocking(move || {
        let bundle = dir.join(BUNDLE_NAME);
        if !bundle.exists() {
            return Err(CommandError::Environment(format!(
                "Jackin Usage is not installed in {}; run jackin usage app install --from <PATH>",
                dir.display()
            )));
        }
        Bundle::ours(&bundle).map_err(|e| {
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
    let output = tool("/usr/bin/open", &[bundle.as_os_str()])?;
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
    Ok(tool(
        "/usr/bin/pgrep",
        &[OsStr::new("-x"), OsStr::new(super::EXECUTABLE)],
    )?
    .status
    .success())
}
