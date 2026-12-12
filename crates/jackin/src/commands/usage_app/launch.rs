// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::app::App;
use crate::error::CommandError;

use super::{BUNDLE_NAME, Bundle, target_dir};

fn prepare_open(dir: &Path) -> Result<PathBuf, CommandError> {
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
    Ok(bundle)
}

pub(super) async fn open(app: &mut App) -> Result<(), CommandError> {
    let dir = target_dir(app, None)?;
    let bundle = tokio::task::spawn_blocking(move || prepare_open(&dir))
        .await
        .map_err(|e| CommandError::Session(e.to_string()))??;
    app.deps
        .app_launcher
        .open(&bundle)
        .await
        .map_err(CommandError::Environment)
}
