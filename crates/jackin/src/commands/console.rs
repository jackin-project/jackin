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

fn spawn_hangup_watch<F>(probe: F, cancel: CancellationToken) -> AbortOnDrop
where
    F: Fn() -> bool + Clone + Send + 'static,
{
    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(HANGUP_POLL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = interval.tick() => {}
            }
            let check = probe.clone();
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                result = tokio::task::spawn_blocking(check) => match result {
                    Ok(true) => {
                        cancel.cancel();
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => break,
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Condvar, Mutex};

    use tokio::sync::Notify;

    use super::*;

    struct UnblockOnDrop(Arc<(Mutex<bool>, Condvar)>);

    impl Drop for UnblockOnDrop {
        fn drop(&mut self) {
            if let Ok(mut released) = self.0.0.lock() {
                *released = true;
                self.0.1.notify_all();
            }
        }
    }

    #[tokio::test]
    async fn blocked_hangup_probe_does_not_stall_runtime_or_cancel() {
        let cancel = CancellationToken::new();
        let entered = Arc::new(Notify::new());
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let _unblock = UnblockOnDrop(Arc::clone(&gate));

        let entered_probe = Arc::clone(&entered);
        let gate_probe = Arc::clone(&gate);
        let mut watch = spawn_hangup_watch(
            move || {
                entered_probe.notify_one();
                if let Ok(guard) = gate_probe.0.lock()
                    && let Ok((guard, _)) =
                        gate_probe
                            .1
                            .wait_timeout_while(guard, Duration::from_secs(5), |released| {
                                !*released
                            })
                {
                    drop(guard);
                }
                false
            },
            cancel.clone(),
        );

        let result = tokio::time::timeout(Duration::from_secs(2), async {
            entered.notified().await;
            let ticker = tokio::spawn(async {
                tokio::task::yield_now().await;
                true
            });
            assert_eq!(ticker.await.ok(), Some(true));
            cancel.cancel();
            (&mut watch.0).await
        })
        .await;
        assert!(result.is_ok(), "watch stalled the current-thread runtime");
        if let Ok(join) = result {
            assert!(join.is_ok(), "watch task failed: {join:?}");
        }
    }

    #[tokio::test]
    async fn hangup_probe_cancels_when_probe_returns_true() {
        let cancel = CancellationToken::new();
        let mut watch = spawn_hangup_watch(|| true, cancel.clone());
        let outcome = tokio::time::timeout(Duration::from_secs(2), async {
            cancel.cancelled().await;
            (&mut watch.0).await
        })
        .await;
        assert!(outcome.is_ok(), "watch did not cancel on closed probe");
        if let Ok(join) = outcome {
            assert!(join.is_ok(), "watch task failed: {join:?}");
        }
    }
}
