// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use jackin_core::HostPath;
use jackin_tui::{
    ConsoleDeps, ConsoleExit, GatewaySessions, HostClipboard, SessionSet, SystemWall, system_theme,
};
use jackin_usage::{HostUsage, UsageDeps};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::usage::STATE_DIR;
use crate::app::App;
use crate::error::CommandError;
use crate::system::{console_limits, engine_socket, home};
use crate::terminal::Terminal;

const HANGUP_POLL: Duration = Duration::from_millis(250);

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn spawn_hangup_watch(probe: fn() -> bool, cancel: CancellationToken) -> AbortOnDrop {
    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(HANGUP_POLL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = interval.tick() => {
                    if probe() {
                        cancel.cancel();
                        break;
                    }
                }
            }
        }
    });
    AbortOnDrop(handle)
}

pub(crate) async fn run(app: &mut App) -> Result<(), CommandError> {
    let _hangup_watch = app
        .terminal
        .as_deref()
        .and_then(Terminal::hangup_probe)
        .map(|probe| spawn_hangup_watch(probe, app.cancel.clone()));
    let config = app.store.load().await?;
    let limits = console_limits();
    let connect = Arc::new(GatewaySessions::new(
        Arc::clone(&app.deps.connect),
        app.session_maker(),
    ));
    let sessions = SessionSet::connect(
        &config,
        app.gateway.clone(),
        connect.as_ref(),
        limits.connect_deadline,
        &app.cancel,
    )
    .await?;
    let usage = HostUsage::new(UsageDeps {
        clock: Arc::clone(&app.deps.host.clock),
        fs: Arc::clone(&app.deps.host.fs),
        runner: Arc::clone(&app.deps.host.runner),
        env: app.env.clone(),
        endpoints: app.deps.usage_endpoints.clone(),
        home: home(&app.env)?,
        state_dir: HostPath::resolve(Path::new(STATE_DIR), &app.cache_dir)?,
    });
    let deps = ConsoleDeps {
        config: app.store.clone(),
        desk: app.desk(),
        usage: Arc::new(usage),
        vault: Arc::clone(&app.deps.usage_vault),
        sessions,
        connect,
        roles: Arc::new(app.catalog()),
        host: app.deps.host.clone(),
        wall: Arc::new(SystemWall::new(Arc::clone(&app.deps.host.clock))),
        env: app.env.clone(),
        cwd: app.cwd.clone(),
        home: home(&app.env)?,
        engine_socket: engine_socket(&app.env)?,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        theme: system_theme(),
        handle: tokio::runtime::Handle::current(),
        limits,
        clipboard: Arc::new(HostClipboard::detect(&app.env)),
        cancel: app.cancel.clone(),
    };
    let ConsoleExit::Quit = app.deps.console.run(deps).await?;
    Ok(())
}
