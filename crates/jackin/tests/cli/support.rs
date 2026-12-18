// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fmt::Debug;
use std::io::{self, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use jackin::{
    AppEnv, AppLauncher, Deps, ExitClass, GrpcConnector, RawMode, Terminal, TerminalInput,
};
use jackin_core::{
    Clock, Config, ConfigStore, EnvSnapshot, FileSystem, GatewayEntry, GatewayName, HostPath,
    ProcessRunner,
};
use jackin_image::ImageEngine;
use jackin_openshell::{Gateway, GatewayError, TermSize};
use jackin_session::{ConnectError, GatewayConnector, HostPorts};
use jackin_testkit::{ProcessReply, ScriptedProgram, World, default_limits};
use jackin_usage::ProviderEndpoints;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use super::console::ScriptedConsole;

pub(crate) type Failure = Box<dyn std::error::Error>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Shared(Arc<Mutex<Vec<u8>>>);

impl Shared {
    pub(crate) fn text(&self) -> String {
        match self.0.lock() {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(poisoned) => String::from_utf8_lossy(&poisoned.into_inner()).into_owned(),
        }
    }
}

impl Write for Shared {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.0.lock() {
            Ok(mut inner) => inner.extend_from_slice(bytes),
            Err(poisoned) => poisoned.into_inner().extend_from_slice(bytes),
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Ran {
    pub(crate) exit: ExitClass,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl Ran {
    pub(crate) fn value(&self) -> Result<Value, Failure> {
        let body = self
            .stdout
            .strip_suffix('\n')
            .ok_or("stdout has no newline")?;
        Ok(serde_json::from_str(body)?)
    }

    pub(crate) fn json<T: DeserializeOwned>(&self) -> Result<T, Failure> {
        Ok(serde_json::from_value(self.value()?)?)
    }

    pub(crate) fn ok(&self) -> Result<(), Failure> {
        if self.exit == ExitClass::Ok {
            Ok(())
        } else {
            Err(format!("exit {:?}, stderr: {}", self.exit, self.stderr).into())
        }
    }
}

pub(crate) fn failed(ran: &Ran, class: ExitClass, names: &[&str]) -> Result<(), Failure> {
    if ran.exit != class {
        return Err(format!(
            "exit {:?}, wanted {class:?}; stderr: {}",
            ran.exit, ran.stderr
        )
        .into());
    }
    if !ran.stdout.is_empty() {
        return Err(format!("stdout is not empty: {}", ran.stdout).into());
    }
    for name in names {
        if !ran.stderr.contains(name) {
            return Err(format!("stderr lacks {name}: {}", ran.stderr).into());
        }
    }
    Ok(())
}

pub(crate) fn keys(value: &Value) -> Result<Vec<String>, Failure> {
    let mut names: Vec<String> = value
        .as_object()
        .ok_or("not an object")?
        .keys()
        .cloned()
        .collect();
    names.sort();
    Ok(names)
}

pub(crate) fn names(wanted: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = wanted.iter().map(|name| (*name).to_owned()).collect();
    names.sort();
    names
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FixedConnector {
    gateways: BTreeMap<GatewayName, Arc<dyn Gateway>>,
}

impl FixedConnector {
    pub(crate) fn empty() -> FixedConnector {
        FixedConnector::default()
    }

    pub(crate) fn with(mut self, gateway: Arc<dyn Gateway>) -> FixedConnector {
        self.gateways.insert(gateway.name().clone(), gateway);
        self
    }
}

#[async_trait]
impl GatewayConnector for FixedConnector {
    async fn connect(
        &self,
        name: &GatewayName,
        _entry: &GatewayEntry,
        _cancel: &CancellationToken,
    ) -> Result<Arc<dyn Gateway>, ConnectError> {
        self.gateways.get(name).cloned().ok_or_else(|| {
            ConnectError::Gateway(GatewayError::Unreachable {
                endpoint: name.to_string(),
                message: "the test connector knows no such gateway".to_owned(),
            })
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Step {
    Line(String),
    Bytes(Vec<u8>),
    Resize(TermSize),
    Close,
    Gate(Arc<Notify>),
}

#[derive(Clone, Debug)]
pub(crate) struct RawProbe {
    raw: Arc<AtomicBool>,
    reading: Arc<watch::Sender<bool>>,
}

impl RawProbe {
    pub(crate) fn raw(&self) -> bool {
        self.raw.load(Ordering::SeqCst)
    }

    pub(crate) async fn pending_read(&self) {
        drop(self.reading.subscribe().wait_for(|reading| *reading).await);
    }
}

struct Leave(Arc<AtomicBool>);

impl Drop for Leave {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TerminalSizeHandle(Arc<Mutex<TermSize>>);

impl TerminalSizeHandle {
    pub(crate) fn set(&self, size: TermSize) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = size;
    }

    pub(crate) fn get(&self) -> TermSize {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub(crate) struct ScriptedTerminal {
    script: VecDeque<Step>,
    size: TerminalSizeHandle,
    raw: Arc<AtomicBool>,
    reading: Arc<watch::Sender<bool>>,
    live: bool,
}

pub(crate) fn term_size(cols: u16, rows: u16) -> Result<TermSize, Failure> {
    Ok(TermSize {
        cols: NonZeroU16::new(cols).ok_or("zero columns")?,
        rows: NonZeroU16::new(rows).ok_or("zero rows")?,
    })
}

impl ScriptedTerminal {
    pub(crate) fn live(mut self) -> Self {
        self.live = true;
        self
    }

    pub(crate) fn sized(self, cols: u16) -> Result<ScriptedTerminal, Failure> {
        self.sized_rows(cols, 30)
    }

    pub(crate) fn sized_rows(self, cols: u16, rows: u16) -> Result<ScriptedTerminal, Failure> {
        self.size.set(term_size(cols, rows)?);
        Ok(self)
    }

    pub(crate) fn size_handle(&self) -> TerminalSizeHandle {
        self.size.clone()
    }

    pub(crate) fn new(steps: Vec<Step>) -> Result<(ScriptedTerminal, RawProbe), Failure> {
        let raw = Arc::new(AtomicBool::new(false));
        let reading = Arc::new(watch::channel(false).0);
        Ok((
            ScriptedTerminal {
                script: steps.into(),
                size: TerminalSizeHandle(Arc::new(Mutex::new(term_size(100, 30)?))),
                raw: Arc::clone(&raw),
                reading: Arc::clone(&reading),
                live: false,
            },
            RawProbe { raw, reading },
        ))
    }
}

#[async_trait]
impl Terminal for ScriptedTerminal {
    fn size(&self) -> TermSize {
        self.size.get()
    }

    fn live_progress(&self) -> bool {
        self.live
    }

    fn enter_raw(&mut self) -> io::Result<RawMode> {
        self.raw.store(true, Ordering::SeqCst);
        Ok(RawMode::new(Leave(Arc::clone(&self.raw))))
    }

    async fn read_line(&mut self) -> io::Result<Option<String>> {
        match self.script.front() {
            Some(Step::Line(_)) => match self.script.pop_front() {
                Some(Step::Line(line)) => Ok(Some(line)),
                _ => std::future::pending().await,
            },
            Some(Step::Close) => {
                self.script.pop_front();
                Ok(None)
            }
            _ => {
                self.reading.send_replace(true);
                std::future::pending().await
            }
        }
    }

    async fn next_input(&mut self) -> TerminalInput {
        loop {
            match self.script.front() {
                Some(Step::Gate(gate)) => {
                    Arc::clone(gate).notified().await;
                    self.script.pop_front();
                }
                Some(Step::Bytes(_) | Step::Resize(_) | Step::Close) => {
                    return match self.script.pop_front() {
                        Some(Step::Bytes(bytes)) => TerminalInput::Bytes(bytes),
                        Some(Step::Resize(size)) => {
                            self.size.set(size);
                            TerminalInput::Resized(size)
                        }
                        _ => TerminalInput::Closed,
                    };
                }
                _ => std::future::pending().await,
            }
        }
    }
}

pub(crate) use jackin_testkit::{CLOSED_ORIGIN, closed_endpoints};

pub(crate) async fn until(mut done: impl FnMut() -> bool) -> Result<(), Failure> {
    for _ in 0..400 {
        if done() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err("the condition never held".into())
}

#[derive(Debug)]
pub(crate) struct FakeAppLauncher {
    system_applications: PathBuf,
    running: AtomicBool,
    polls_to_exit: AtomicUsize,
    term_count: AtomicUsize,
    launched_bundle: Mutex<Option<PathBuf>>,
    open_error: Mutex<Option<String>>,
    cancel_on_check: Mutex<Option<CancellationToken>>,
}

impl FakeAppLauncher {
    pub(crate) fn new(system_applications: PathBuf) -> Self {
        Self {
            system_applications,
            running: AtomicBool::default(),
            polls_to_exit: AtomicUsize::default(),
            term_count: AtomicUsize::default(),
            launched_bundle: Mutex::default(),
            open_error: Mutex::default(),
            cancel_on_check: Mutex::default(),
        }
    }

    pub(crate) fn launched_bundle(&self) -> Option<PathBuf> {
        self.launched_bundle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn is_running_state(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn clear_launched(&self) {
        *self
            .launched_bundle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_running(&self, running: bool) {
        self.running.store(running, Ordering::SeqCst);
        self.term_count.store(0, Ordering::SeqCst);
        self.polls_to_exit.store(0, Ordering::SeqCst);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_polls_to_exit(&self, polls: usize) {
        self.polls_to_exit.store(polls, Ordering::SeqCst);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_stays_running(&self) {
        self.polls_to_exit.store(usize::MAX, Ordering::SeqCst);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_open_error(&self, error: Option<&str>) {
        *self
            .open_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = error.map(str::to_owned);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn cancel_on_running_check(&self, cancel: CancellationToken) {
        *self
            .cancel_on_check
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cancel);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn term_count(&self) -> usize {
        self.term_count.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl AppLauncher for FakeAppLauncher {
    fn system_applications(&self) -> PathBuf {
        self.system_applications.clone()
    }

    async fn open(&self, bundle: &Path) -> Result<(), String> {
        if let Some(error) = self
            .open_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Err(error);
        }
        *self
            .launched_bundle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(bundle.to_path_buf());
        Ok(())
    }

    async fn is_running(&self) -> Result<bool, String> {
        if let Some(cancel) = self
            .cancel_on_check
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            cancel.cancel();
        }
        let running = self.running.load(Ordering::SeqCst);
        if running && self.term_count.load(Ordering::SeqCst) > 0 {
            let remaining = self.polls_to_exit.load(Ordering::SeqCst);
            if remaining == usize::MAX {
                return Ok(true);
            }
            if remaining <= 1 {
                self.polls_to_exit.store(0, Ordering::SeqCst);
                self.running.store(false, Ordering::SeqCst);
                return Ok(false);
            }
            self.polls_to_exit.store(remaining - 1, Ordering::SeqCst);
        }
        Ok(running)
    }

    async fn send_term(&self) -> Result<(), String> {
        self.term_count.fetch_add(1, Ordering::SeqCst);
        if self.polls_to_exit.load(Ordering::SeqCst) == 0 {
            self.running.store(false, Ordering::SeqCst);
        }
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_millis(1)
    }
}

pub(crate) struct Harness {
    pub(crate) connector: FixedConnector,
    pub(crate) custom: Option<Arc<dyn GatewayConnector>>,
    pub(crate) cwd: HostPath,
    pub(crate) config_path: HostPath,
    pub(crate) cache_dir: HostPath,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) usage_endpoints: ProviderEndpoints,
    pub(crate) usage_vault: Arc<dyn jackin_usage::accounts::CredentialVault>,
    pub(crate) console: Arc<ScriptedConsole>,
    pub(crate) app_launcher: Arc<FakeAppLauncher>,
    host: HostPorts,
    engine: Arc<dyn ImageEngine>,
}

pub(crate) struct Invocation<'a> {
    harness: &'a Harness,
    args: Vec<String>,
    terminal: Option<ScriptedTerminal>,
    cancel: CancellationToken,
    abandon: CancellationToken,
}

impl Harness {
    pub(crate) fn new(world: &World) -> Harness {
        let clock: Arc<dyn Clock> = Arc::<jackin_testkit::FakeClock>::clone(&world.clock);
        let runner: Arc<dyn ProcessRunner> =
            Arc::<jackin_testkit::TestRunner>::clone(&world.runner);
        let engine: Arc<dyn ImageEngine> = Arc::<jackin_testkit::FakeEngine>::clone(&world.engine);
        let gateway: Arc<dyn Gateway> = Arc::<jackin_testkit::FakeGateway>::clone(&world.gateway);
        Harness {
            connector: FixedConnector::empty().with(gateway),
            custom: None,
            cwd: world.home().clone(),
            config_path: ConfigStore::default_path(world.home()),
            cache_dir: world.cache_dir().clone(),
            env: vec![(
                "HOME".to_owned(),
                world.home().as_path().display().to_string(),
            )],
            usage_endpoints: closed_endpoints(),
            usage_vault: Arc::new(jackin_testkit::MemoryVault::default()),
            console: Arc::new(ScriptedConsole::default()),
            app_launcher: Arc::new(FakeAppLauncher::new(
                world.home().as_path().with_file_name("system-applications"),
            )),
            host: HostPorts {
                clock,
                fs: Arc::clone(&world.fs),
                runner,
                home: world.home().clone(),
            },
            engine,
        }
    }

    pub(crate) fn fs(&self, fs: Arc<dyn FileSystem>) -> Harness {
        Harness {
            connector: self.connector.clone(),
            custom: self.custom.clone(),
            cwd: self.cwd.clone(),
            config_path: self.config_path.clone(),
            cache_dir: self.cache_dir.clone(),
            env: self.env.clone(),
            usage_endpoints: self.usage_endpoints.clone(),
            usage_vault: Arc::clone(&self.usage_vault),
            console: Arc::clone(&self.console),
            app_launcher: Arc::clone(&self.app_launcher),
            host: HostPorts {
                clock: Arc::clone(&self.host.clock),
                fs,
                runner: Arc::clone(&self.host.runner),
                home: self.host.home.clone(),
            },
            engine: Arc::clone(&self.engine),
        }
    }

    pub(crate) fn runner(&self, runner: Arc<dyn ProcessRunner>) -> Harness {
        Harness {
            connector: self.connector.clone(),
            custom: self.custom.clone(),
            cwd: self.cwd.clone(),
            config_path: self.config_path.clone(),
            cache_dir: self.cache_dir.clone(),
            env: self.env.clone(),
            usage_endpoints: self.usage_endpoints.clone(),
            usage_vault: Arc::clone(&self.usage_vault),
            console: Arc::clone(&self.console),
            app_launcher: Arc::clone(&self.app_launcher),
            host: HostPorts {
                clock: Arc::clone(&self.host.clock),
                fs: Arc::clone(&self.host.fs),
                runner,
                home: self.host.home.clone(),
            },
            engine: Arc::clone(&self.engine),
        }
    }

    pub(crate) fn write_config(&self, text: &str) -> Result<(), Failure> {
        let path = self.config_path.as_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)?;
        Ok(())
    }

    pub(crate) fn store(&self) -> ConfigStore {
        ConfigStore::new(
            Arc::clone(&self.host.fs),
            Arc::clone(&self.host.clock),
            self.config_path.clone(),
        )
    }

    pub(crate) async fn stored(&self) -> Result<Config, Failure> {
        Ok(self.store().load().await?)
    }

    pub(crate) fn config_bytes(&self) -> Result<Option<String>, Failure> {
        match std::fs::read(self.config_path.as_path()) {
            Ok(bytes) => Ok(Some(String::from_utf8(bytes)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn command(&self, args: &[&str]) -> Invocation<'_> {
        let mut owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        if args.contains(&"load") {
            let explicit_provider = args.iter().any(|arg| {
                *arg == "--provider"
                    || arg.starts_with("--provider=")
                    || arg.starts_with("--provider-for=codex=")
            }) || args
                .windows(2)
                .any(|pair| pair[0] == "--provider-for" && pair[1].starts_with("codex="));
            if !explicit_provider {
                owned.extend([
                    "--provider".to_owned(),
                    "zai".to_owned(),
                    "--model".to_owned(),
                    "glm-5.3".to_owned(),
                ]);
                if selects_codex(args) {
                    owned.extend([
                        "--provider-for".to_owned(),
                        "codex=zai".to_owned(),
                        "--model-for".to_owned(),
                        "codex=glm-5.3".to_owned(),
                    ]);
                }
            }
        }
        Invocation {
            harness: self,
            args: owned,
            terminal: None,
            cancel: CancellationToken::new(),
            abandon: CancellationToken::new(),
        }
    }

    pub(crate) async fn run(&self, args: &[&str]) -> Result<Ran, Failure> {
        self.command(args).run().await
    }
}

impl Invocation<'_> {
    pub(crate) fn terminal(mut self, terminal: ScriptedTerminal) -> Self {
        self.terminal = Some(terminal);
        self
    }

    pub(crate) fn cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    pub(crate) fn abandon(mut self, abandon: CancellationToken) -> Self {
        self.abandon = abandon;
        self
    }

    pub(crate) async fn run(self) -> Result<Ran, Failure> {
        self.run_with_stdout(Shared::default()).await
    }

    pub(crate) async fn run_with_stdout(self, stdout: Shared) -> Result<Ran, Failure> {
        self.run_with_output(Box::new(stdout.clone()), Some(stdout))
            .await
    }

    pub(crate) async fn run_with_writer(
        self,
        stdout: Box<dyn Write + Send>,
    ) -> Result<Ran, Failure> {
        self.run_with_output(stdout, None).await
    }

    async fn run_with_output(
        self,
        stdout: Box<dyn Write + Send>,
        captured: Option<Shared>,
    ) -> Result<Ran, Failure> {
        let harness = self.harness;
        let stderr = Shared::default();
        let mut args: Vec<OsString> = vec![OsString::from("jackin")];
        args.extend(self.args.iter().map(OsString::from));
        let terminal: Option<Box<dyn Terminal>> = match self.terminal {
            Some(terminal) => Some(Box::new(terminal)),
            None => None,
        };
        let env = AppEnv {
            args,
            stdout,
            stderr: Box::new(stderr.clone()),
            terminal,
            cwd: harness.cwd.clone(),
            config_path: harness.config_path.clone(),
            cache_dir: harness.cache_dir.clone(),
            env: EnvSnapshot::from_pairs(harness.env.iter().cloned()),
            cancel: self.cancel,
            abandon: self.abandon,
        };
        let connect: Arc<dyn GatewayConnector> = match &harness.custom {
            Some(custom) => Arc::clone(custom),
            None => Arc::new(harness.connector.clone()),
        };
        let deps = Deps {
            host: harness.host.clone(),
            engine: Arc::clone(&harness.engine),
            connect,
            limits: default_limits(),
            usage_endpoints: harness.usage_endpoints.clone(),
            usage_vault: Arc::clone(&harness.usage_vault),
            console: Arc::<ScriptedConsole>::clone(&harness.console),
            app_launcher: Arc::<FakeAppLauncher>::clone(&harness.app_launcher),
        };
        let exit = jackin::run(env, deps).await;
        Ok(Ran {
            exit,
            stdout: captured.map_or_default(|out| out.text()),
            stderr: stderr.text(),
        })
    }
}

pub(crate) const GATEWAY_CONFIG: &str = "default_gateway = \"fake-gateway\"

[gateways.fake-gateway]
openshell_workspace = \"default\"
builder = \"b\"
platform = \"linux/arm64\"
";

pub(crate) fn connecting(
    world: &World,
    reply: ProcessReply,
) -> Result<(Harness, GrpcConnector), Failure> {
    let mut harness = Harness::new(world);
    harness.write_config(GATEWAY_CONFIG)?;
    world.runner.scripted().expect(
        ScriptedProgram::Openshell,
        &["gateway", "list", "-o", "json"],
        reply,
    );
    let runner: Arc<dyn ProcessRunner> = Arc::<jackin_testkit::TestRunner>::clone(&world.runner);
    let fs: Arc<dyn FileSystem> = Arc::clone(&world.fs);
    let connector = GrpcConnector::new(runner, fs, world.home().clone());
    harness.custom = Some(Arc::new(connector.clone()));
    Ok((harness, connector))
}

pub(crate) fn host_path(path: &Path) -> Result<HostPath, Failure> {
    Ok(HostPath::parse(path)?)
}

fn selects_codex(args: &[&str]) -> bool {
    let agents: Vec<&str> = args
        .windows(2)
        .filter(|pair| pair[0] == "--agent")
        .map(|pair| pair[1])
        .collect();
    agents.is_empty() || agents.contains(&"codex")
}
