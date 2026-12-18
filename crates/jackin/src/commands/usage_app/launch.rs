// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use crate::app::App;
use crate::error::CommandError;

use super::{Bundle, Located, locate};

pub(super) async fn open(app: &mut App) -> Result<(), CommandError> {
    let located = locate(app).await?;
    if let Located::Absent(search) = &located {
        return Err(CommandError::Environment(format!(
            "Jackin Usage is not installed in {}; run jackin usage app install --from <PATH>",
            search.names()
        )));
    }
    let bundle = located.bundle();
    let checked = bundle.clone();
    tokio::task::spawn_blocking(move || {
        Bundle::read_ours(&checked).map_err(|e| {
            CommandError::Environment(format!("{} is not Jackin Usage: {e}", checked.display()))
        })
    })
    .await
    .map_err(|e| CommandError::Session(e.to_string()))??;
    app.deps
        .app_launcher
        .open(&bundle)
        .await
        .map_err(CommandError::Environment)
}
