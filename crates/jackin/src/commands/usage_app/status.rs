// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;

use jackin_usage::export::EXPORT_SCHEMA;
use serde::Serialize;

use crate::app::App;
use crate::error::CommandError;

use super::{BUNDLE_NAME, Bundle, blocking, target_dir};

#[derive(Serialize)]
struct Found {
    version: String,
    schema: u32,
    up_to_date: bool,
}

#[derive(Serialize)]
struct Report {
    installed: bool,
    path: String,
    expected_schema: u32,
    jackin: Option<String>,
    #[serde(flatten)]
    found: Option<Found>,
}

pub(super) async fn run(app: &mut App, json: bool) -> Result<(), CommandError> {
    let bundle: PathBuf = target_dir(app, None)?.join(BUNDLE_NAME);
    let found = {
        let bundle = bundle.clone();
        blocking(move || {
            if !bundle.exists() {
                return Ok(None);
            }
            let info = Bundle::ours(&bundle).map_err(|e| {
                CommandError::Environment(format!(
                    "{} is not Jackin Usage: {e}",
                    bundle.display()
                ))
            })?;
            Ok(Some(Found {
                up_to_date: info.schema == EXPORT_SCHEMA,
                version: info.version,
                schema: info.schema,
            }))
        })
        .await?
    };
    let report = Report {
        installed: found.is_some(),
        path: bundle.display().to_string(),
        expected_schema: EXPORT_SCHEMA,
        jackin: std::env::current_exe()
            .ok()
            .map(|path| path.display().to_string()),
        found,
    };
    if json {
        return app.io.json(&report);
    }
    app.io.line(&format!("path: {}", report.path))?;
    match &report.found {
        None => app.io.line("installed: no")?,
        Some(found) => {
            app.io.line(&format!("version: {}", found.version))?;
            app.io.line(&format!("schema: {}", found.schema))?;
            app.io.line(&if found.up_to_date {
                "state: up to date".to_owned()
            } else {
                format!(
                    "state: app expects schema {}, this jackin emits {EXPORT_SCHEMA}",
                    found.schema
                )
            })?;
        }
    }
    if let Some(jackin) = &report.jackin {
        app.io.line(&format!("jackin: {jackin}"))?;
    }
    Ok(())
}
