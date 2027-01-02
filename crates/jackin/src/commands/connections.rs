// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod details;
mod hint_time;
mod hints;
mod local;
mod ls;
mod overview;
mod providers;
mod refresh_live;

pub(super) use hints::run as hints;
pub(super) use overview::overview;
pub(super) use providers::show as providers;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::io::{IsTerminal, Stdin};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jackin_core::{Clock, HostPath, OrganizationName, Secret, TerminalText, plain};
use jackin_usage::accounts::hubs::Hub;
use jackin_usage::accounts::{AccountRegistry, ConnectedAccount, UsageProvider};
use jackin_usage::browser_bridge::{install_native_messaging_hosts, run_browser_bridge_host};
use jackin_usage::dashboard::DashboardMemory;
use jackin_usage::onboarding::{
    LoginError, LoginPrompt, OwnedLogin, RefreshPath, RefreshTrigger, browser_refresh_paths,
    open_browser,
};
use jackin_usage::state::AcquisitionMode;
use jackin_usage::view::{self, Ctx, ViewFilter};
use jackin_usage::{LastOutcome, SkipReason};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::app::App;
use crate::cli::{
    BrowserBridgeArgs, BrowserBridgeCommand, UsageAccountCommand, UsageCommand, UsageFilter,
};
use crate::error::CommandError;
use crate::output::Io;
use crate::terminal::{Terminal, TerminalInput};

use self::refresh_live::{LiveRefresh, Status};

pub(super) fn database(app: &App) -> Result<PathBuf, CommandError> {
    Ok(app
        .store
        .path()
        .as_path()
        .parent()
        .ok_or_else(|| CommandError::Environment("usage database needs a config directory".into()))?
        .join(jackin_usage::accounts::DATABASE_PATH))
}

pub(super) fn failure(e: impl std::fmt::Display) -> CommandError {
    CommandError::Session(e.to_string())
}

fn cancelled() -> CommandError {
    CommandError::Cancelled("usage operation cancelled".into())
}

pub(super) async fn organization_filter(
    app: &App,
    org: Option<&OrganizationName>,
) -> Result<ViewFilter, CommandError> {
    let Some(name) = org else {
        return Ok(ViewFilter::default());
    };
    let config = app.store.load().await?;
    let organizations = config.organizations();
    let scope = organizations.scope(name).ok_or_else(|| {
        let known: Vec<String> = organizations.names().map(ToString::to_string).collect();
        if known.is_empty() {
            CommandError::Argument(format!(
                "unknown organization {name}; none exists, create one with jackin org create"
            ))
        } else {
            CommandError::Argument(format!(
                "unknown organization {name}; known organizations: {}",
                known.join(", ")
            ))
        }
    })?;
    Ok(ViewFilter {
        organization: Some(scope),
        ..ViewFilter::default()
    })
}

pub(super) async fn view_filter(
    app: &App,
    filter: &UsageFilter,
) -> Result<ViewFilter, CommandError> {
    let provider = filter
        .provider
        .as_deref()
        .map(providers::connector)
        .transpose()?;
    Ok(ViewFilter {
        provider,
        account: filter.account,
        ..organization_filter(app, filter.org.as_ref()).await?
    })
}

async fn hinted(app: &mut App, filter: ViewFilter) -> ViewFilter {
    match app.store.load().await {
        Ok(config) => ViewFilter {
            hints: config.hints().clone(),
            ..filter
        },
        Err(error) => {
            overview::note(app, &format!("reset hints are not applied: {error}"), &[]);
            filter
        }
    }
}

struct NonblockingStdin {
    input: Stdin,
    restore: Option<OFlags>,
}

impl NonblockingStdin {
    fn open() -> std::io::Result<Self> {
        let input = std::io::stdin();
        let flags = fcntl_getfl(&input)?;
        let restore = if flags.contains(OFlags::NONBLOCK) {
            None
        } else {
            fcntl_setfl(&input, flags | OFlags::NONBLOCK)?;
            Some(flags)
        };
        Ok(Self { input, restore })
    }
}

impl Drop for NonblockingStdin {
    fn drop(&mut self) {
        if let Some(flags) = self.restore {
            let _restored = fcntl_setfl(&self.input, flags);
        }
    }
}

async fn read_usage_stdin(
    cancel: &CancellationToken,
    too_large: &str,
) -> Result<zeroize::Zeroizing<Vec<u8>>, CommandError> {
    const LIMIT: usize = 1024 * 1024;
    let stdin = NonblockingStdin::open().map_err(failure)?;
    let mut input = zeroize::Zeroizing::new(Vec::new());
    let mut buffer = zeroize::Zeroizing::new([0_u8; 8192]);
    loop {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let remaining = (LIMIT + 1 - input.len()).min(buffer.len());
        match rustix::io::read(&stdin.input, &mut buffer[..remaining]) {
            Ok(0) => return Ok(input),
            Ok(n) => {
                input.extend_from_slice(&buffer[..n]);
                if input.len() > LIMIT {
                    return Err(CommandError::Argument(too_large.to_owned()));
                }
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(rustix::io::Errno::AGAIN) => tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancelled()),
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            },
            Err(error) => return Err(failure(error)),
        }
    }
}

fn input_secret(bytes: &[u8], optional: bool) -> Result<Secret, CommandError> {
    let value = std::str::from_utf8(bytes)
        .map_err(|_| CommandError::Argument("invalid key encoding".into()))?
        .trim();
    if value.is_empty() && !optional {
        return Err(CommandError::Argument("enter a value".into()));
    }
    Ok(Secret::new(value.to_owned()))
}

async fn hidden_input(app: &mut App, prompt: &str, optional: bool) -> Result<Secret, CommandError> {
    let terminal = app.terminal.as_mut().ok_or(CommandError::NoTerminal)?;
    let _restore = terminal.enter_raw().map_err(CommandError::Terminal)?;
    app.io.ask(prompt);
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    loop {
        let input = tokio::select! {
            biased;
            () = app.cancel.cancelled() => return Err(cancelled()),
            input = terminal.next_input() => input,
        };
        match input {
            TerminalInput::Bytes(chunk) => {
                for byte in zeroize::Zeroizing::new(chunk).iter().copied() {
                    match byte {
                        3 | 4 | 27 => return Err(cancelled()),
                        b'\n' | b'\r' => {
                            app.io.ask("\r\n");
                            return input_secret(&bytes, optional);
                        }
                        8 | 127 => {
                            bytes.pop();
                        }
                        32..=126 if bytes.len() < 16384 => bytes.push(byte),
                        _ => return Err(CommandError::Argument("invalid key input".into())),
                    }
                }
            }
            TerminalInput::Resized(_) => {}
            TerminalInput::Closed => return Err(cancelled()),
        }
    }
}

pub(super) async fn account(
    app: &mut App,
    command: UsageAccountCommand,
) -> Result<(), CommandError> {
    if let UsageAccountCommand::Ls(args) = &command {
        return ls::show(app, args).await;
    }
    if let UsageAccountCommand::Connect {
        provider,
        region,
        auth,
        status_line,
        admin_key,
    } = command
    {
        let provider = providers::connector(&provider)?;
        if status_line && provider != UsageProvider::Antigravity {
            return Err(CommandError::Argument(
                "--status-line applies only to antigravity".into(),
            ));
        }
        if status_line && auth.is_some() {
            return Err(CommandError::Argument(
                "--status-line cannot be combined with --auth".into(),
            ));
        }
        if admin_key
            && !matches!(
                provider,
                UsageProvider::AnthropicPlatform | UsageProvider::OpenAiPlatform
            )
        {
            return Err(CommandError::Argument(
                "--admin-key applies only to anthropic-platform and openai-platform".into(),
            ));
        }
        let key = if admin_key {
            Some(read_admin_key(app, provider).await?)
        } else {
            None
        };
        let id = connect(app, provider, auth, region.as_deref(), None, status_line).await?;
        if let Some(key) = key {
            service(app)?
                .with_registry(move |mut db| {
                    db.set_admin_key(&jackin_core::CriticalWrite::begin(), id, &key)
                })
                .await
                .map_err(failure)?;
        }
        return Ok(());
    }
    let mut db = service(app)?.with_registry(Ok).await.map_err(failure)?;
    match command {
        UsageAccountCommand::Ls(_) | UsageAccountCommand::Connect { .. } => Ok(()),
        UsageAccountCommand::ClearAdminKey { id } => {
            if !db.list().map_err(failure)?.iter().any(|row| row.id == id) {
                return Err(CommandError::Argument("unknown usage account".into()));
            }
            db.clear_admin_key(id).map_err(failure)
        }
        UsageAccountCommand::SetAdminKey { id } => {
            let account = db
                .list()
                .map_err(failure)?
                .into_iter()
                .find(|row| row.id == id)
                .ok_or_else(|| CommandError::Argument("unknown usage account".into()))?;
            let key = read_admin_key(app, account.provider).await?;
            service(app)?
                .with_registry(move |mut db| {
                    db.set_admin_key(&jackin_core::CriticalWrite::begin(), id, &key)
                })
                .await
                .map_err(failure)
        }
        UsageAccountCommand::Hub(command) => hub(app, &mut db, command).await,
        UsageAccountCommand::ReplaceKey { id, region } => {
            if !db
                .uses_api_key(id)
                .map_err(|e| CommandError::Argument(e.to_string()))?
            {
                return Err(CommandError::Argument(
                    "this account uses provider sign-in; use reconnect".into(),
                ));
            }
            reconnect(app, &db, id, region.as_deref(), None).await
        }
        UsageAccountCommand::Reconnect { id, region, auth } => {
            reconnect(app, &db, id, region.as_deref(), auth).await
        }

        UsageAccountCommand::SetEmail { id, email } => {
            let parsed = jackin_usage::accounts::Email::parse(&email).ok_or_else(|| {
                CommandError::Argument(
                    jackin_usage::accounts::ConnectionError::InvalidEmail.to_string(),
                )
            })?;
            service(app)?
                .with_registry(move |mut db| db.set_user_email(id, &parsed))
                .await
                .map_err(failure)
        }
        UsageAccountCommand::Rename { id, label } => service(app)?
            .with_registry(move |db| db.rename(id, &label))
            .await
            .map_err(failure),
        UsageAccountCommand::Rm { id } => service(app)?
            .with_registry(move |mut db| db.remove(id))
            .await
            .map_err(failure),
    }
}

async fn reconnect(
    app: &mut App,
    db: &AccountRegistry,
    id: Uuid,
    region: Option<&str>,
    auth: Option<jackin_usage::onboarding::UsageAuth>,
) -> Result<(), CommandError> {
    let current = db
        .list()
        .map_err(failure)?
        .into_iter()
        .find(|row| row.id == id)
        .ok_or_else(|| CommandError::Argument("unknown usage account".into()))?;
    connect(app, current.provider, auth, region, Some(id), false)
        .await
        .map(|_| ())
}

fn service(app: &App) -> Result<OwnedLogin, CommandError> {
    Ok(service_with_database(app, database(app)?))
}

fn service_with_database(app: &App, database: PathBuf) -> OwnedLogin {
    OwnedLogin::new(
        database,
        app.deps.usage_endpoints.clone(),
        Arc::clone(&app.deps.host.clock),
        Arc::clone(&app.deps.usage_vault),
    )
    .with_runner(Arc::clone(&app.deps.host.runner))
    .with_minimax_host_from_home(app.deps.host.home.as_path())
}

async fn read_admin_key(app: &mut App, provider: UsageProvider) -> Result<Secret, CommandError> {
    if !matches!(
        provider,
        UsageProvider::AnthropicPlatform | UsageProvider::OpenAiPlatform
    ) {
        return Err(CommandError::Argument(
            "Admin API keys apply only to anthropic-platform and openai-platform".into(),
        ));
    }
    let raw = if app.terminal.is_some() {
        hidden_input(app, "Admin API key (hidden, Esc cancels): ", false).await?
    } else if !std::io::stdin().is_terminal() {
        let input = read_usage_stdin(&app.cancel, "Admin API key exceeds 1 MiB").await?;
        input_secret(&input, false)?
    } else {
        return Err(CommandError::NoTerminal);
    };
    jackin_usage::admin_api::validate_admin_key(provider, &raw).map_err(|_| {
        CommandError::Argument("invalid Admin API key prefix for this provider".into())
    })
}

async fn connect(
    app: &mut App,
    provider: UsageProvider,
    auth: Option<jackin_usage::onboarding::UsageAuth>,
    region: Option<&str>,
    replace: Option<Uuid>,
    status_line: bool,
) -> Result<Uuid, CommandError> {
    if app.terminal.is_none() {
        return Err(CommandError::NoTerminal);
    }
    let service = service(app)?;
    let cancel = app.cancel.child_token();
    let (send, mut prompts) = mpsc::channel(4);
    let drive = async {
        while let Some(prompt) = prompts.recv().await {
            handle_prompt(app, prompt).await?;
        }
        std::future::pending::<Result<(), CommandError>>().await
    };
    let id = tokio::select! {
        biased;
        result=async { if status_line { service.connect_antigravity_statusline(replace,send,&cancel).await } else { service.connect_with_auth(provider,auth,region,replace,send,&cancel).await } }=>result.map_err(|e|if matches!(e,LoginError::Cancelled){cancelled()}else{failure(e)})?,
        result=drive=>{cancel.cancel();return match result { Err(err) => Err(err), Ok(()) => Err(cancelled()) };}
    };
    app.io.line(&id.to_string())?;
    Ok(id)
}

async fn handle_prompt(app: &mut App, prompt: LoginPrompt) -> Result<(), CommandError> {
    match prompt {
        LoginPrompt::Key { url, reply } => {
            app.io.note(&format!("Create a key at {url}"));
            let key = hidden_input(app, "API key (hidden, Esc cancels): ", false).await?;
            reply.send(key).map_err(|_| cancelled())?;
        }
        LoginPrompt::Browser { url, paste } => {
            app.io
                .note(&format!("Authorize this account in your browser: {url}"));
            let code = loop {
                let code = hidden_input(
                    app,
                    "Waiting for the browser. Paste a signed response only if needed (Esc cancels): ",
                    true,
                )
                .await?;
                if !code.expose().is_empty() {
                    break code;
                }
            };
            paste.send(code).map_err(|_| cancelled())?;
        }
        LoginPrompt::Device { url, code } => {
            app.io.note(&format!("Enter {} at {url}", code.expose()));
            app.io
                .ask("Press Enter to open the browser. Waiting for authorization… ");
            let terminal = app.terminal.as_mut().ok_or(CommandError::NoTerminal)?;
            let _restore = terminal.enter_raw().map_err(CommandError::Terminal)?;
            loop {
                match terminal.next_input().await {
                    TerminalInput::Bytes(bytes)
                        if bytes.iter().any(|b| matches!(b, 3 | 4 | 27)) =>
                    {
                        return Err(cancelled());
                    }
                    TerminalInput::Bytes(bytes) if bytes.iter().any(|b| matches!(b, 10 | 13)) => {
                        if let Err(error) = open_browser(&url).await {
                            app.io.note(&error.to_string());
                        }
                    }
                    TerminalInput::Closed => return Err(cancelled()),
                    _ => {}
                }
            }
        }
        LoginPrompt::Field {
            label,
            optional,
            masked,
            reply,
        } => {
            let value = if masked {
                hidden_input(app, &format!("{label} (hidden): "), optional).await?
            } else {
                app.io.ask(&format!("{label}: "));
                let value = app
                    .terminal
                    .as_mut()
                    .ok_or(CommandError::NoTerminal)?
                    .read_line()
                    .await
                    .map_err(CommandError::Terminal)?
                    .ok_or_else(cancelled)?;
                Secret::new(value.trim().to_owned())
            };
            reply.send(value).map_err(|_| cancelled())?;
        }
        LoginPrompt::AntigravityStatusLine { command } => {
            app.io.note("If your Antigravity CLI status line already runs jackin usage antigravity-statusline with the same usage database, no setup is needed. Keep using Antigravity and the first report connects the account.");
            app.io.note("Otherwise, in another terminal, run this command and sign in to Antigravity with the selected Google account:");
            app.io.note(&command);
            app.io
                .note("Waiting for the first quota report. Press Esc to cancel.");
            let terminal = app.terminal.as_mut().ok_or(CommandError::NoTerminal)?;
            let _restore = terminal.enter_raw().map_err(CommandError::Terminal)?;
            loop {
                match terminal.next_input().await {
                    TerminalInput::Closed => return Err(cancelled()),
                    TerminalInput::Bytes(bytes)
                        if bytes.iter().any(|b| matches!(b, 3 | 4 | 27)) =>
                    {
                        return Err(cancelled());
                    }
                    _ => {}
                }
            }
        }
        LoginPrompt::BrowserUnavailable => {
            app.io.note("Open the displayed URL to continue.");
        }
    }
    Ok(())
}

pub(super) async fn usage(app: &mut App, command: UsageCommand) -> Result<(), CommandError> {
    if let UsageCommand::Proxy { off } = command {
        let proxy = if off {
            None
        } else {
            Some(
                hidden_input(
                    app,
                    "Usage proxy URL including optional credentials (hidden): ",
                    false,
                )
                .await?,
            )
        };
        return service(app)?
            .configure_proxy(proxy.as_ref())
            .await
            .map_err(failure);
    }
    if let UsageCommand::Share { org } = &command {
        let filter = organization_filter(app, org.as_ref()).await?;
        let Some(db) = AccountRegistry::open_read_only_with_vault(
            &database(app)?,
            Arc::clone(&app.deps.usage_vault),
        )
        .map_err(failure)?
        else {
            return Err(CommandError::NoUsageSnapshot);
        };
        if filter.narrows() && !db.list().map_err(failure)?.iter().any(|a| filter.admits(a)) {
            return Err(CommandError::Argument("no matching usage account".into()));
        }
        let dashboard = jackin_usage::dashboard::Dashboard::load_scoped(
            &db,
            &mut DashboardMemory::default(),
            app.deps.host.clock.now().0,
            &filter,
        )
        .map_err(failure)?;
        return app.io.json(&dashboard.redacted_export());
    }

    if let UsageCommand::Redeem { account, reset } = command {
        return redeem(app, account, reset.get() - 1).await;
    }
    match command {
        UsageCommand::AntigravityStatusline {
            database: destination,
        } => {
            if std::io::stdin().is_terminal() {
                return Err(CommandError::Argument(
                    "Pipe an Antigravity status-line payload on stdin. Direct quota sign-in is jackin account usage connect antigravity.".into(),
                ));
            }
            let input =
                read_usage_stdin(&app.cancel, "Antigravity status line exceeds 1 MiB").await?;
            let destination = destination.map_or_else(|| database(app), Ok)?;
            let stored = jackin_usage::onboarding::receive_antigravity_statusline(
                &destination,
                &input,
                app.deps.host.clock.now().0,
                Arc::clone(&app.deps.usage_vault),
            )
            .map_err(failure)?;
            app.io.line(if stored {
                "Jackin · quota received"
            } else {
                "Jackin · waiting for a connected Google account"
            })
        }
        UsageCommand::App(args) => super::usage_app::run(app, args).await,
        UsageCommand::BrowserBridge(args) => browser_bridge(app, args).await,
        UsageCommand::Login { account } => login_profile(app, account).await,
        UsageCommand::Capture { account } => capture(app, account).await,
        UsageCommand::Refresh {
            filter,
            json,
            scheduled,
        } => refresh(app, filter, json, scheduled).await,
        UsageCommand::Snapshot { filter, json } => {
            let filter = view_filter(app, &filter).await?;
            let filter = hinted(app, filter).await;
            overview::snapshot(app, &filter, json).await
        }
        UsageCommand::Plan { filter, json } => {
            let filter = view_filter(app, &filter).await?;
            let filter = hinted(app, filter).await;
            overview::plan(app, &filter, json)
        }
        UsageCommand::Details { filter, json } => {
            let filter = view_filter(app, &filter).await?;
            let filter = hinted(app, filter).await;
            details::show(app, &filter, json).await
        }
        UsageCommand::Local(args) => local::run(app, &args).await,
        UsageCommand::Providers { .. }
        | UsageCommand::Host(_)
        | UsageCommand::Share { .. }
        | UsageCommand::Hint(_)
        | UsageCommand::Proxy { .. } => Err(CommandError::Argument("choose a usage filter".into())),
        UsageCommand::Redeem { .. } => Err(CommandError::Argument("invalid reset action".into())),
    }
}

async fn browser_bridge(app: &mut App, args: BrowserBridgeArgs) -> Result<(), CommandError> {
    let database = match args.database {
        Some(path) => HostPath::resolve(&path, &app.cwd)?.as_path().to_owned(),
        None => database(app)?,
    };
    match args.command {
        None => run_browser_bridge_host(service_with_database(app, database), app.cancel.clone())
            .await
            .map_err(failure),
        Some(BrowserBridgeCommand::Install { extension_ids }) => {
            if extension_ids.is_empty() {
                let mut message = "Load the unpacked extension in chrome://extensions, then run jackin usage browser-bridge install --extension-id <id>.".to_owned();
                if let Some(path) = app
                    .cwd
                    .as_path()
                    .ancestors()
                    .filter(|directory| directory.join("crates/jackin/Cargo.toml").is_file())
                    .map(|directory| {
                        let dist = directory.join("extensions/jackin-usage/dist");
                        if dist.is_dir() {
                            dist
                        } else {
                            directory.join("extensions")
                        }
                    })
                    .find(|path| path.is_dir())
                {
                    message.push_str(&format!(
                        " The repository extension directory is {}.",
                        plain(path.display())
                    ));
                }
                return Err(CommandError::Argument(message));
            }
            let executable = std::env::current_exe().map_err(failure)?;
            let home = app.deps.host.home.clone();
            let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
            tokio::task::spawn_blocking(move || {
                install_native_messaging_hosts(
                    &database,
                    &executable,
                    home.as_path(),
                    xdg_config_home.as_deref(),
                    &extension_ids,
                )
            })
            .await
            .map_err(failure)?
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::InvalidInput => CommandError::Argument(error.to_string()),
                _ => failure(error),
            })?;
            app.io.line("Browser bridge installed")
        }
    }
}

async fn login_profile(app: &mut App, account: Uuid) -> Result<(), CommandError> {
    let owned = service(app)?;
    let terminal = app.terminal.as_mut().ok_or(CommandError::NoTerminal)?;
    let _restore = terminal.enter_raw().map_err(CommandError::Terminal)?;
    let io = &mut app.io;
    let signed_in = async {
        io.ask("Sign in in the opened browser window, then press Enter (Esc cancels): ");
        loop {
            match terminal.next_input().await {
                TerminalInput::Closed => return false,
                TerminalInput::Bytes(bytes) if bytes.iter().any(|b| matches!(b, 3 | 4 | 27)) => {
                    return false;
                }
                TerminalInput::Bytes(bytes) if bytes.iter().any(|b| matches!(b, 10 | 13)) => {
                    io.ask("\r\n");
                    return true;
                }
                _ => {}
            }
        }
    };
    owned
        .login_browser_account(account, signed_in, &app.cancel)
        .await
        .map_err(|error| {
            if matches!(error, LoginError::Cancelled) {
                cancelled()
            } else {
                failure(error)
            }
        })?;
    app.io.line(&format!(
        "browser profile ready; run jackin usage capture {account}"
    ))
}

async fn capture(app: &mut App, account: Uuid) -> Result<(), CommandError> {
    let has_tty = app.terminal.is_some() || std::io::stdin().is_terminal();
    let owned = service(app)?;
    let row = owned
        .with_registry(move |db| Ok(db.list()?.into_iter().find(|item| item.id == account)))
        .await
        .map_err(failure)?
        .ok_or_else(|| CommandError::Argument("unknown usage account".into()))?;
    if !has_tty {
        let input = read_usage_stdin(&app.cancel, "browser-capture payload exceeds 1 MiB").await?;
        if !input.iter().all(u8::is_ascii_whitespace) {
            owned
                .import_browser_snapshot(account, &input)
                .await
                .map_err(failure)?;
            return app.io.line("snapshot imported");
        }
    }
    if row.provider == UsageProvider::Claude {
        return Err(CommandError::Argument(
            "pipe a browser-capture payload JSON on stdin for Claude prepaid credits".into(),
        ));
    }
    if !matches!(
        row.provider,
        UsageProvider::AnthropicPlatform
            | UsageProvider::OpenAiPlatform
            | UsageProvider::GoogleCloudBilling
    ) {
        return Err(CommandError::Argument(
            "browser capture is only supported for Anthropic API, OpenAI API, Google Cloud, and Claude prepaid credits"
                .into(),
        ));
    }
    if row.acquisition != AcquisitionMode::BrowserCapture {
        return Err(CommandError::Argument(
            "this usage account is not configured for browser capture".into(),
        ));
    }

    let (tx, mut rx) = mpsc::channel(8);
    let cancel = app.cancel.child_token();
    let work = owned.capture_browser_account(account, has_tty.then_some(tx), &cancel);
    tokio::pin!(work);
    let mut notes_open = has_tty;
    let path = loop {
        tokio::select! {
            biased;
            result = &mut work => {
                while let Ok(note) = rx.try_recv() {
                    app.io.note(&note);
                }
                break result.map_err(|error| {
                    if matches!(error, LoginError::Cancelled) {
                        cancelled()
                    } else {
                        failure(error)
                    }
                })?;
            }
            note = rx.recv(), if notes_open => {
                match note {
                    Some(note) => app.io.note(&note),
                    None => notes_open = false,
                }
            }
        }
    };

    app.io.line(match path {
        RefreshPath::AdminApi => {
            "snapshot captured; jackin usage refresh will update spend through the Admin API"
        }
        RefreshPath::Profile => {
            "snapshot captured; jackin usage refresh will recapture this account with its isolated browser profile"
        }
        RefreshPath::Extension => {
            "snapshot captured; jackin usage refresh will update this account while the browser extension is connected"
        }
    })
}

async fn refresh(
    app: &mut App,
    filter: UsageFilter,
    json: bool,
    scheduled: bool,
) -> Result<(), CommandError> {
    let filter = view_filter(app, &filter).await?;
    let filter = hinted(app, filter).await;
    let db = service(app)?.with_registry(Ok).await.map_err(failure)?;
    let (outcome, streamed) = refresh_selected(app, &db, &filter, json, scheduled).await?;
    if json {
        return overview::emit(
            app,
            Some(&db),
            &filter,
            overview::Catalog::Omit,
            Some(&outcome),
        );
    }
    if !streamed {
        overview::refreshed(app, &db, &filter, &outcome)?;
    }
    let accounts = outcome.messages.len();
    match outcome.first_error {
        None => Ok(()),
        Some(_) => Err(failure(failure_summary(accounts, outcome.hubs_failed))),
    }
}

fn failure_summary(accounts: usize, hubs: usize) -> String {
    let mut parts = Vec::new();
    if accounts > 0 {
        parts.push(view::text::plural(accounts, "account"));
    }
    if hubs > 0 {
        parts.push(view::text::plural(hubs, "hub"));
    }
    format!("refresh failed for {}", parts.join(" and "))
}

#[derive(Default)]
pub(super) struct RefreshOutcome {
    pub(super) first_error: Option<CommandError>,
    pub(super) total: usize,
    pub(super) skipped: BTreeMap<Uuid, SkipReason>,
    pub(super) messages: BTreeMap<Uuid, String>,
    recorded: BTreeSet<Uuid>,
    pub(super) hubs_failed: usize,
}

impl RefreshOutcome {
    pub(super) fn message(&self, id: Uuid) -> Option<&str> {
        self.messages.get(&id).map(String::as_str)
    }

    pub(super) fn skipped_reason(&self, id: Uuid) -> Option<SkipReason> {
        self.skipped.get(&id).copied()
    }

    pub(super) fn skipped(&self, id: Uuid) -> bool {
        self.skipped.contains_key(&id)
    }

    pub(super) fn failed(&self, id: Uuid) -> bool {
        self.messages.contains_key(&id)
    }

    fn recorded(&self, id: Uuid) -> bool {
        self.recorded.contains(&id)
    }

    fn record(&mut self, id: Uuid, result: Result<Option<SkipReason>, LoginError>) {
        self.recorded.insert(id);
        match result {
            Ok(Some(reason)) => {
                self.skipped.insert(id, reason);
            }
            Ok(None) => {}
            Err(error) => {
                if let Some(reason) = error.skip_reason() {
                    self.skipped.insert(id, reason);
                } else {
                    self.messages.insert(id, error.to_string());
                    self.first_error.get_or_insert_with(|| failure(error));
                }
            }
        }
    }
}

async fn refresh_selected(
    app: &mut App,
    db: &AccountRegistry,
    filter: &ViewFilter,
    json: bool,
    scheduled: bool,
) -> Result<(RefreshOutcome, bool), CommandError> {
    let manual = !scheduled;
    let trigger = if scheduled {
        RefreshTrigger::Scheduled
    } else {
        RefreshTrigger::Manual
    };
    let now = app.deps.host.clock.now().0;
    let owned = service(app)?;
    let use_live =
        !json && app.io.color() && app.terminal.as_ref().is_some_and(|t| t.live_progress());
    let matching_accounts = || {
        Ok::<Vec<_>, CommandError>(
            db.list()
                .map_err(failure)?
                .into_iter()
                .filter(|account| filter.admits(account))
                .collect(),
        )
    };
    let hubs = if filter.narrows() {
        Vec::new()
    } else {
        db.hubs().map_err(failure)?
    };
    let should_sync_hubs = if hubs.is_empty() {
        false
    } else if manual {
        true
    } else {
        db.claim_hub_sync(now).map_err(failure)?
    };
    let mut run = RefreshRun {
        owned,
        db,
        clock: app.deps.host.clock.as_ref(),
        cancel: &app.cancel,
        output: RefreshOutput::Quiet {
            io: &mut app.io,
            terminal: app.terminal.as_deref_mut(),
            json,
        },
        outcome: RefreshOutcome::default(),
        metadata: BTreeMap::new(),
        provider_width: 12,
        account_width: 0,
    };
    if use_live && should_sync_hubs {
        run.output = run.output.start()?;
    }
    if should_sync_hubs {
        run.sync_hubs(&hubs).await?;
        if manual {
            db.mark_hub_synced(now).map_err(failure)?;
        }
    }
    let accounts = matching_accounts()?;
    let total = accounts.len();
    run.outcome.total = total;
    if use_live {
        if total > 0 {
            run.output = run.output.start()?;
            if let Some(live) = run.output.live() {
                live.begin_accounts(total)?;
                run.index_accounts(&accounts, filter)?;
            }
        } else {
            run.output = run.output.dismiss()?;
        }
    }
    let (browser, polled): (Vec<_>, Vec<_>) = accounts
        .into_iter()
        .partition(|account| account.acquisition == AcquisitionMode::BrowserCapture);
    run.poll_accounts(polled, manual).await?;
    run.capture_accounts(&browser, trigger).await?;
    let streamed = if let Some(live) = run.output.live().filter(|_| total > 0) {
        live.settle(
            filter
                .organization
                .as_ref()
                .map(|scope| scope.name().as_str()),
        )?;
        true
    } else {
        false
    };
    Ok((run.outcome, streamed))
}

enum RefreshOutput<'a> {
    Quiet {
        io: &'a mut Io,
        terminal: Option<&'a mut (dyn Terminal + 'static)>,
        json: bool,
    },
    Live(Box<LiveRefresh<'a>>),
    Dismissed,
}

impl<'a> RefreshOutput<'a> {
    fn start(self) -> Result<Self, CommandError> {
        match self {
            Self::Quiet {
                io,
                terminal: Some(terminal),
                ..
            } => Ok(Self::Live(Box::new(LiveRefresh::new(io, terminal)?))),
            output => Ok(output),
        }
    }

    fn dismiss(self) -> Result<Self, CommandError> {
        match self {
            Self::Live(live) => {
                live.dismiss()?;
                Ok(Self::Dismissed)
            }
            output => Ok(output),
        }
    }

    fn live(&mut self) -> Option<&mut LiveRefresh<'a>> {
        match self {
            Self::Live(live) => Some(live),
            Self::Quiet { .. } | Self::Dismissed => None,
        }
    }

    fn interrupted(&mut self) -> CommandError {
        if let Some(live) = self.live() {
            let _reported = live.cancel();
        }
        cancelled()
    }

    fn hub_finished(&mut self, id: Uuid, error: Option<&LoginError>) -> Result<(), CommandError> {
        if let Some(live) = self.live() {
            return live.finish_hub(id, error.map(ToString::to_string).as_deref());
        }
        let (Self::Quiet { io, terminal, json }, Some(error)) = (self, error) else {
            return Ok(());
        };
        let text = format!("{id}: {error}");
        if *json {
            io.note(&text);
        } else {
            let width = terminal
                .as_ref()
                .map_or(view::render::WIDE, |t| t.size().cols.get());
            overview::wrapped_note(io, &text, &[id.to_string()], Ctx::new(width).columns());
        }
        Ok(())
    }

    async fn tick(&mut self) -> Result<(), CommandError> {
        if let Some(live) = self.live() {
            live.tick().await
        } else {
            std::future::pending().await
        }
    }

    async fn wait<F: Future>(
        &mut self,
        work: F,
        cancel: &CancellationToken,
    ) -> Result<Option<F::Output>, CommandError> {
        let Some(live) = self.live() else {
            return Ok(Some(work.await));
        };
        live.redraw()?;
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(None),
                result = &mut work => return Ok(Some(result)),
                result = self.tick() => result?,
            }
        }
    }
}

struct RefreshAccount {
    provider: UsageProvider,
    acquisition: AcquisitionMode,
    display: Option<(String, String, view::AccountQuota)>,
}

struct RefreshRun<'a> {
    owned: OwnedLogin,
    db: &'a AccountRegistry,
    clock: &'a dyn Clock,
    cancel: &'a CancellationToken,
    output: RefreshOutput<'a>,
    outcome: RefreshOutcome,
    metadata: BTreeMap<Uuid, RefreshAccount>,
    provider_width: usize,
    account_width: usize,
}

impl RefreshRun<'_> {
    fn index_accounts(
        &mut self,
        accounts: &[ConnectedAccount],
        filter: &ViewFilter,
    ) -> Result<(), CommandError> {
        let view = view::build(
            self.db,
            filter,
            self.clock.now(),
            self.clock.utc_offset_secs(),
        )
        .map_err(failure)?;
        let quotas: BTreeMap<_, _> = view
            .accounts()
            .map(|(group, quota)| (quota.id, (group, quota)))
            .collect();
        self.metadata = accounts
            .iter()
            .map(|account| {
                let display = quotas.get(&account.id).map(|&(group, quota)| {
                    (
                        group.name.to_owned(),
                        overview::account_label(group, quota),
                        quota.clone(),
                    )
                });
                (
                    account.id,
                    RefreshAccount {
                        provider: account.provider,
                        acquisition: account.acquisition,
                        display,
                    },
                )
            })
            .collect();
        self.provider_width = self
            .metadata
            .values()
            .map(|acct| view::text::width(&acct.provider_name()))
            .max()
            .unwrap_or(0)
            .max(12);
        self.account_width = self
            .metadata
            .iter()
            .map(|(&id, acct)| view::text::width(&acct.account_label(id)))
            .max()
            .unwrap_or(0)
            .min(28);
        Ok(())
    }

    async fn sync_hubs(&mut self, hubs: &[Hub]) -> Result<(), CommandError> {
        for (index, hub) in hubs.iter().enumerate() {
            if let Some(live) = self.output.live() {
                live.start_hub(index + 1, hubs.len());
            }
            let work = self.owned.sync_hub(hub.id, self.cancel);
            let Some(result) = self.output.wait(work, self.cancel).await? else {
                return Err(self.output.interrupted());
            };
            if result.is_err() && self.cancel.is_cancelled() {
                return Err(self.output.interrupted());
            }
            self.output.hub_finished(hub.id, result.as_ref().err())?;
            if let Err(error) = result {
                self.outcome.hubs_failed += 1;
                self.outcome
                    .first_error
                    .get_or_insert_with(|| failure(error));
            }
        }
        Ok(())
    }

    fn drain_held_claude(
        &mut self,
        claude: &mut VecDeque<ConnectedAccount>,
        hub_accounts: &BTreeSet<Uuid>,
        manual: bool,
        retry_at: i64,
    ) -> Result<(), CommandError> {
        let mut retained = VecDeque::new();
        while let Some(account) = claude.pop_front() {
            if hub_accounts.contains(&account.id) {
                retained.push_back(account);
                continue;
            }
            let outcome = if manual {
                Err(LoginError::Wait(retry_at))
            } else {
                Ok(Some(SkipReason::RateLimitHold { retry_at }))
            };
            self.record_account(account.id, outcome, Duration::ZERO)?;
        }
        *claude = retained;
        Ok(())
    }

    async fn poll_accounts(
        &mut self,
        accounts: Vec<ConnectedAccount>,
        manual: bool,
    ) -> Result<(), CommandError> {
        let hub_accounts = self.db.hub_account_ids().map_err(failure)?;
        let (mut claude, mut non_claude): (VecDeque<_>, VecDeque<_>) = accounts
            .into_iter()
            .partition(|account| account.provider == UsageProvider::Claude);
        let mut tasks = JoinSet::new();
        let mut claude_in_flight = false;
        let mut claude_step = 0_usize;
        let mut claude_cooldown: Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>>> =
            None;

        loop {
            if claude
                .iter()
                .any(|account| !hub_accounts.contains(&account.id))
                && !claude_in_flight
                && claude_cooldown.is_none()
                && let Some(retry_at) = self.owned.claude_host_hold().map_err(failure)?
            {
                self.drain_held_claude(&mut claude, &hub_accounts, manual, retry_at)?;
            }
            while tasks.len() < 4 {
                let spawn_claude =
                    !claude_in_flight && claude_cooldown.is_none() && !claude.is_empty();
                let account = if spawn_claude {
                    claude_in_flight = true;
                    claude.pop_front()
                } else {
                    non_claude.pop_front()
                };
                let Some(account) = account else {
                    break;
                };
                if let Some(live) = self.output.live() {
                    live.start_worker(
                        account.id,
                        self.metadata[&account.id].name(account.id).into_owned(),
                    );
                }
                let service = self.owned.clone();
                let cancel = self.cancel.clone();
                let provider = account.provider;
                tasks.spawn(async move {
                    (
                        account.id,
                        provider,
                        service.refresh_outcome(&account, manual, &cancel).await,
                    )
                });
            }
            if tasks.is_empty() && claude_cooldown.is_none() {
                break;
            }
            if let Some(live) = self.output.live() {
                live.redraw()?;
            }
            let next = loop {
                tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => {
                        tasks.abort_all();
                        return Err(self.output.interrupted());
                    }
                    next = tasks.join_next(), if !tasks.is_empty() => break Some(next),
                    () = async {
                        if let Some(fut) = claude_cooldown.as_mut() {
                            fut.await;
                        }
                    }, if claude_cooldown.is_some() => {
                        claude_cooldown = None;
                        break None;
                    }
                    result = self.output.tick() => result?,
                }
            };
            let Some(Some(result)) = next else {
                continue;
            };
            let (id, provider, result) = result.map_err(|_| failure(LoginError::Worker))?;
            let attempted = !matches!(&result, Ok(Some(_)) | Err(LoginError::Wait(_)));
            let elapsed = self
                .output
                .live()
                .map_or(Duration::ZERO, |live| live.worker_elapsed(id));
            self.record_account(id, result, elapsed)?;
            if provider != UsageProvider::Claude {
                continue;
            }
            claude_in_flight = false;
            if !attempted || claude.is_empty() {
                continue;
            }
            if !hub_accounts.contains(&id)
                && claude
                    .iter()
                    .any(|account| !hub_accounts.contains(&account.id))
                && let Some(retry_at) = self.owned.claude_host_hold().map_err(failure)?
            {
                self.drain_held_claude(&mut claude, &hub_accounts, manual, retry_at)?;
            }
            if !claude.is_empty() {
                let delay =
                    jackin_usage::claude_inter_account_delay(self.clock.now().0, claude_step);
                claude_step += 1;
                claude_cooldown = Some(Box::pin(self.clock.sleep(delay)));
            }
        }
        Ok(())
    }

    async fn capture_accounts(
        &mut self,
        accounts: &[ConnectedAccount],
        trigger: RefreshTrigger,
    ) -> Result<(), CommandError> {
        if self.cancel.is_cancelled() {
            return Err(self.output.interrupted());
        }
        if accounts.is_empty() {
            return Ok(());
        }
        if trigger == RefreshTrigger::Scheduled {
            let results = self
                .owned
                .refresh_browser_accounts(accounts, RefreshTrigger::Scheduled, self.cancel)
                .await;
            for (id, result) in results {
                self.record_account(id, result, Duration::ZERO)?;
            }
            return Ok(());
        }
        let before = browser_snapshot_state(self.db, &browser_ids(accounts)).map_err(failure)?;
        if let Some(live) = self.output.live() {
            let paths =
                browser_refresh_paths(self.db, self.owned.database(), accounts).map_err(failure)?;
            live.start_browser(accounts.len(), &paths.into_values().collect());
        }
        let work =
            self.owned
                .refresh_browser_accounts(accounts, RefreshTrigger::Manual, self.cancel);
        let waited = self.output.wait(work, self.cancel).await?;
        let elapsed = self
            .output
            .live()
            .map_or(Duration::ZERO, |live| live.browser_elapsed());
        if let Some(results) = waited {
            if self.cancel.is_cancelled() {
                for (id, result) in results
                    .into_iter()
                    .filter(|(_, result)| !matches!(result, Err(LoginError::Cancelled)))
                {
                    self.record_account(id, result, elapsed)?;
                }
                self.reconcile_committed_browser_snapshots(accounts, &before, elapsed)
                    .await?;
                return Err(self.output.interrupted());
            }
            if let Some(live) = self.output.live() {
                live.finish_browser();
            }
            for (id, result) in results {
                self.record_account(id, result, elapsed)?;
            }
            for account in accounts {
                if !self.outcome.recorded(account.id) {
                    self.record_account(
                        account.id,
                        Ok(Some(SkipReason::BrowserNotConnected)),
                        elapsed,
                    )?;
                }
            }
            return Ok(());
        }
        self.reconcile_committed_browser_snapshots(accounts, &before, elapsed)
            .await?;
        Err(self.output.interrupted())
    }

    async fn reconcile_committed_browser_snapshots(
        &mut self,
        accounts: &[ConnectedAccount],
        before: &BrowserSnapshots,
        elapsed: Duration,
    ) -> Result<(), CommandError> {
        let ids = browser_ids(accounts);
        let Ok(after) = self
            .owned
            .with_registry(move |db| browser_snapshot_state(&db, &ids))
            .await
        else {
            return Ok(());
        };
        for account in accounts {
            if !self.metadata.contains_key(&account.id) || self.outcome.recorded(account.id) {
                continue;
            }
            if after.get(&account.id) != before.get(&account.id) {
                self.record_account(account.id, Ok(None), elapsed)?;
            }
        }
        Ok(())
    }

    fn record_account(
        &mut self,
        id: Uuid,
        result: Result<Option<SkipReason>, LoginError>,
        elapsed: Duration,
    ) -> Result<(), CommandError> {
        if self.outcome.recorded(id) {
            return Ok(());
        }
        if let RefreshOutput::Quiet { io, json: true, .. } = &mut self.output
            && let Err(error) = &result
        {
            io.note(&format!("{id}: {error}"));
        }
        self.outcome.record(id, result);
        let Some(live) = self.output.live() else {
            return Ok(());
        };
        let account = self
            .metadata
            .get_mut(&id)
            .ok_or_else(|| failure(LoginError::Worker))?;
        let provider_name = account.provider_name().into_owned();
        let account_label = account.account_label(id).into_owned();
        let widths = overview::RefreshColumns {
            provider_width: self.provider_width,
            account_width: self.account_width,
        };
        if let Some(reason) = self.outcome.skipped_reason(id) {
            let text =
                overview::skip_reason_text(reason, self.clock.now(), self.clock.utc_offset_secs());
            let command = (reason == SkipReason::BrowserSignInRequired)
                .then(|| view::text::capture_command(id, view::text::IdForm::Hyphenated));
            live.complete(
                &provider_name,
                &account_label,
                widths,
                elapsed,
                Status::Skipped {
                    reason,
                    text: &text,
                    recovery: command.as_deref().map(|command| (id, command)),
                },
            )
        } else if let Some(error) = self.outcome.message(id) {
            let command = account.recovery(self.db, id)?;
            live.complete(
                &provider_name,
                &account_label,
                widths,
                elapsed,
                Status::Failed {
                    error,
                    recovery: command.as_deref().map(|command| (id, command)),
                },
            )
        } else {
            live.complete(&provider_name, &account_label, widths, elapsed, Status::Ok)
        }
    }
}

impl RefreshAccount {
    fn provider_name(&self) -> Cow<'_, str> {
        if let Some((provider, _, _)) = &self.display {
            return Cow::Borrowed(provider);
        }
        let group = jackin_usage::catalog::providers()
            .find(|product| product.provider == self.provider)
            .map_or_else(|| self.provider.display_name(), |product| product.name);
        Cow::Borrowed(group)
    }

    fn account_label(&self, id: Uuid) -> Cow<'_, str> {
        if let Some((_, label, _)) = &self.display {
            return Cow::Borrowed(label);
        }
        Cow::Owned(format!("#{}", view::short_id(id)))
    }

    fn name(&self, id: Uuid) -> Cow<'_, str> {
        Cow::Owned(format!(
            "{} · {}",
            self.provider_name(),
            self.account_label(id)
        ))
    }

    fn recovery(&mut self, db: &AccountRegistry, id: Uuid) -> Result<Option<String>, CommandError> {
        let Some((_, _, quota)) = &mut self.display else {
            return Ok(None);
        };
        let stored = db.failure(id).map_err(failure)?;
        if stored.is_some()
            || self.acquisition != AcquisitionMode::BrowserCapture
            || !matches!(quota.outcome, LastOutcome::Failed { retry_at: None, .. })
        {
            quota.outcome = LastOutcome::from_stored(stored.as_ref(), None, None);
        }
        Ok(view::text::failure_recovery_command(
            quota,
            view::text::IdForm::Hyphenated,
        ))
    }
}

type BrowserSnapshots = BTreeMap<Uuid, (Option<i64>, Option<String>)>;

fn browser_ids(accounts: &[ConnectedAccount]) -> BTreeSet<Uuid> {
    accounts.iter().map(|account| account.id).collect()
}

fn browser_snapshot_state(
    db: &AccountRegistry,
    ids: &BTreeSet<Uuid>,
) -> Result<BrowserSnapshots, jackin_usage::accounts::ConnectionError> {
    Ok(db
        .snapshots()?
        .into_iter()
        .filter(|(account, _, _)| ids.contains(&account.id))
        .map(|(account, fetched_at, snapshot)| {
            (
                account.id,
                (fetched_at, snapshot.map(|value| value.to_string())),
            )
        })
        .collect())
}

async fn hub(
    app: &mut App,
    db: &mut AccountRegistry,
    command: crate::cli::HubCommand,
) -> Result<(), CommandError> {
    use crate::cli::HubCommand;
    let service = service(app)?;
    match command {
        HubCommand::Ls => app.io.json(&db.hubs().map_err(failure)?),
        HubCommand::Rm { id } => service.remove_hub(id).await.map_err(failure),
        HubCommand::Sync { id } => service.sync_hub(id, &app.cancel).await.map_err(failure),
        HubCommand::Connect { .. } | HubCommand::ReplaceKey { .. } => {
            let (address, id) = match command {
                HubCommand::Connect { address } => (address, None),
                HubCommand::ReplaceKey { id } => {
                    let current = db
                        .hubs()
                        .map_err(failure)?
                        .into_iter()
                        .find(|hub| hub.id == id)
                        .ok_or_else(|| CommandError::Argument("unknown hub".into()))?;
                    (current.address, Some(id))
                }
                _ => {
                    return Err(CommandError::Argument(
                        "choose Connect or Replace Key".into(),
                    ));
                }
            };
            let key =
                hidden_input(app, "Hub management key (hidden, Esc cancels): ", false).await?;
            let id = service
                .connect_hub(&address, &key, id, &app.cancel)
                .await
                .map_err(failure)?;
            app.io.line(&id.to_string())
        }
    }
}

async fn redeem(app: &mut App, id: Uuid, index: usize) -> Result<(), CommandError> {
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?
    .ok_or_else(|| CommandError::Argument("no saved usage accounts".into()))?;
    let (account, _, snapshot) = db
        .snapshots()
        .map_err(failure)?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .ok_or_else(|| CommandError::Argument("unknown usage account".into()))?;
    let snapshot = snapshot.ok_or_else(|| {
        CommandError::Argument("refresh this account to read its reset inventory".into())
    })?;
    let selection = jackin_usage::resets::ResetSelection::from_snapshot(
        id,
        account.provider,
        &snapshot,
        index,
        app.deps.host.clock.now(),
    )
    .map_err(failure)?;
    let terminal = app.terminal.as_mut().ok_or(CommandError::NoTerminal)?;
    app.io.ask(&format!(
        "{} ({}) — {} Type RESET to confirm: ",
        TerminalText::sanitize(account.display_name().as_bytes()),
        id,
        selection.description()
    ));
    let response = tokio::select! {
        biased;
        ()=app.cancel.cancelled()=>return Err(cancelled()),
        line=terminal.read_line()=>line.map_err(CommandError::Terminal)?,
    };
    if response.as_deref().map(str::trim) != Some("RESET") {
        return Err(cancelled());
    }
    let result = service(app)?
        .redeem_reset(selection, &app.cancel)
        .await
        .map_err(failure)?;
    app.io.line(&result.to_string())
}
