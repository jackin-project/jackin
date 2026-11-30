// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::time::Duration;

use jackin_core::{
    AccountName, Agent, DockerCapability, DockerLabel, FileLock, FileMode, HookKind, HostPath,
    LabelSelector, PLACEHOLDER_SCHEME, Phase, Provider, SandboxLabels, SandboxName, SandboxPath,
    SecretBytes, StartRequest, sandbox_layout,
};
use jackin_image::{BuiltImage, ImageHold, ImageSource, ensure_held};
use jackin_openshell::{
    GatewayError, GatewayOp, Missing, PowerAction, ProgramRun, ProgramStdin, ProviderState,
    SandboxFile, SandboxQuery, SandboxView,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::accounts::AccountError;
use crate::credentials::KimiLoginMetadata;
use crate::files::render_auth_json;
use crate::launch::certs::{self, Bound};
use crate::launch::decide::{Act, Boot, Decision, Done, Finish, HookPlan, Observed, Wait, decide};
use crate::launch::hooks::{self, HookRun};
use crate::launch::probe;
use crate::launch::tracker::Tracker;
use crate::launch::{
    LaunchError, LaunchEvent, LaunchEvents, LaunchFailure, LaunchOutcome, LaunchStep,
    RECOVERY_LOOKUP_BUDGET, RestoreCandidate, RestoreFinding, SkipReason,
};
use crate::lock::{self, LockError};
use crate::plan::{LaunchPlan, PlannedFile};
use crate::project;
use crate::service::{POLL, Session, read_until_cancelled};
use crate::workspace::workspace_lock;

const EXEC_TIMEOUT: Duration = Duration::from_secs(30);
const IMAGE_PROGRESS: usize = 64;
const MARKER_MODE: FileMode = FileMode(0o600);

enum Uploaded {
    Done,
    ByPeer,
}

enum Stop {
    Cancelled,
    Failed(LaunchStep, LaunchError),
}

fn failed(step: LaunchStep, error: impl Into<LaunchError>) -> Stop {
    Stop::Failed(step, error.into())
}

fn provider_unsettled(error: &LaunchError) -> bool {
    matches!(
        error,
        LaunchError::ProviderUnavailable { source, .. } if source.leaves_provider_unsettled()
    )
}

fn placeholder(
    sandbox: &SandboxName,
    key: &str,
    exit_code: i32,
    stdout: &[u8],
) -> Result<String, LaunchError> {
    let missing = || LaunchError::PlaceholderMissing {
        sandbox: sandbox.clone(),
        key: key.to_owned(),
    };
    let invalid = || LaunchError::PlaceholderInvalid {
        sandbox: sandbox.clone(),
        key: key.to_owned(),
    };
    if exit_code != 0 || stdout.is_empty() {
        return Err(missing());
    }
    let text = std::str::from_utf8(stdout).map_err(|_| invalid())?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if text.is_empty() {
        return Err(missing());
    }
    if text
        .strip_prefix(PLACEHOLDER_SCHEME)
        .is_none_or(str::is_empty)
        || text.contains(['\n', '\r'])
    {
        return Err(invalid());
    }
    Ok(text.to_owned())
}

struct Run<'a> {
    session: &'a Session,
    plan: &'a LaunchPlan,
    events: &'a LaunchEvents,
    cancel: &'a CancellationToken,
    done: Done,
    tracker: Tracker,
    known: Option<SandboxName>,
    touched: bool,
    acknowledged: Option<SandboxName>,
    create_unsettled: bool,
    image_hold: Option<ImageHold>,
    kimi: BTreeMap<AccountName, KimiLoginMetadata>,
}

impl Session {
    pub async fn launch(
        &self,
        plan: LaunchPlan,
        events: LaunchEvents,
        cancel: CancellationToken,
    ) -> Result<LaunchOutcome, LaunchFailure> {
        Run {
            session: self,
            plan: &plan,
            events: &events,
            cancel: &cancel,
            done: Done::new(),
            tracker: Tracker::new(),
            known: None,
            touched: false,
            acknowledged: None,
            create_unsettled: false,
            image_hold: None,
            kimi: BTreeMap::new(),
        }
        .execute()
        .await
    }
}

impl Run<'_> {
    async fn execute(mut self) -> Result<LaunchOutcome, LaunchFailure> {
        if self.cancel.is_cancelled() {
            return Ok(self.cancelled().await);
        }
        let deps = &self.session.deps;
        match project::precheck(
            deps,
            self.plan.project(),
            self.plan.launch_id(),
            self.cancel,
        )
        .await
        {
            Ok(()) => {}
            Err(_) if self.cancel.is_cancelled() => return Ok(self.cancelled().await),
            Err(error) => {
                return Err(LaunchFailure {
                    launch_id: self.plan.launch_id().clone(),
                    step: LaunchStep::Upload,
                    sandbox: None,
                    error: Box::new(error),
                });
            }
        }
        let bound = match certs::bind(deps.host.fs.as_ref(), self.plan.docker()).await {
            Ok(bound) => bound,
            Err(error) => {
                return Err(LaunchFailure {
                    launch_id: self.plan.launch_id().clone(),
                    step: LaunchStep::Credentials,
                    sandbox: None,
                    error: Box::new(error),
                });
            }
        };
        for warning in self.plan.warnings() {
            self.events.emit(LaunchEvent::Warning(*warning)).await;
        }
        self.drive(&bound).await
    }

    async fn drive(&mut self, bound: &Bound) -> Result<LaunchOutcome, LaunchFailure> {
        loop {
            let observed = match self.observe().await {
                Ok(observed) => observed,
                Err(stop) => return self.stopped(stop).await,
            };
            if self.cancel.is_cancelled() {
                return Ok(self.cancelled().await);
            }
            self.done.absorb(&observed);
            if matches!(observed, Observed::Ready(..)) {
                self.image_hold = None;
            }
            let limits = self.session.deps.limits;
            match decide(self.plan, bound.label(), &observed, &self.done, &limits) {
                Decision::Finish(finish) => return Ok(self.finished(finish).await),
                Decision::Fail(step, error) => {
                    return self.stopped(Stop::Failed(step, error)).await;
                }
                Decision::Run(act) => {
                    if let Err(stop) = self.act(act, bound).await {
                        return self.stopped(stop).await;
                    }
                }
            }
        }
    }

    async fn stopped(&mut self, stop: Stop) -> Result<LaunchOutcome, LaunchFailure> {
        match stop {
            Stop::Failed(step, error)
                if !self.cancel.is_cancelled() || provider_unsettled(&error) =>
            {
                self.tracker
                    .enter(self.events, step, self.known.as_ref())
                    .await;
                Err(LaunchFailure {
                    launch_id: self.plan.launch_id().clone(),
                    step,
                    sandbox: self.known.clone(),
                    error: Box::new(error),
                })
            }
            Stop::Cancelled | Stop::Failed(..) => Ok(self.cancelled().await),
        }
    }

    async fn cancelled(&self) -> LaunchOutcome {
        LaunchOutcome::Cancelled(RestoreCandidate {
            launch_id: self.plan.launch_id().clone(),
            finding: self.recovered().await,
        })
    }

    async fn recovered(&self) -> RestoreFinding {
        let gateway = self.session.deps.gateway.as_ref();
        let by_label = SandboxQuery::Labels(LabelSelector::launch(self.plan.launch_id()));
        let by_name = SandboxQuery::Name(self.plan.draft().name().clone());
        let mut labelled = None;
        let mut named = None;
        {
            let lookups = async {
                let found = gateway.find_sandboxes(&by_label).await;
                let needs_name = found.as_ref().map_or(true, Vec::is_empty);
                labelled = Some(found);
                if needs_name {
                    named = Some(gateway.find_sandboxes(&by_name).await);
                }
            };
            let budget = self.session.deps.host.clock.sleep(RECOVERY_LOOKUP_BUDGET);
            tokio::select! {
                biased;
                () = lookups => {}
                () = budget => {}
            }
        }
        self.finding(labelled, named)
    }

    fn finding(
        &self,
        labelled: Option<Result<Vec<SandboxView>, GatewayError>>,
        named: Option<Result<Vec<SandboxView>, GatewayError>>,
    ) -> RestoreFinding {
        let launch = self.plan.launch_id();
        let hit = named
            .as_ref()
            .and_then(|found| found.as_ref().ok())
            .and_then(|views| {
                views.iter().find(|view| {
                    SandboxLabels::from_labels(&view.labels)
                        .is_ok_and(|labels| labels.planned.launch == *launch)
                })
            });
        match labelled {
            None | Some(Err(_)) => self.unconfirmed(hit.map(|view| view.name.clone())),
            Some(Ok(views)) if views.len() > 1 => {
                let mut names: Vec<SandboxName> = views.into_iter().map(|view| view.name).collect();
                names.sort();
                RestoreFinding::Ambiguous(names)
            }
            Some(Ok(views)) if views.len() == 1 => self.seen(&views[0]),
            Some(Ok(_)) => match (&named, hit) {
                (Some(Ok(_)), Some(view)) => self.seen(view),
                (Some(Ok(views)), None)
                    if views.is_empty()
                        && !self.create_unsettled
                        && self.acknowledged.is_none() =>
                {
                    RestoreFinding::Absent {
                        requested: self.touched,
                    }
                }
                _ => self.unconfirmed(None),
            },
        }
    }

    fn seen(&self, view: &SandboxView) -> RestoreFinding {
        if view.phase == Phase::Deleting {
            self.unconfirmed(Some(view.name.clone()))
        } else {
            RestoreFinding::Observed(view.name.clone())
        }
    }

    fn unconfirmed(&self, seen: Option<SandboxName>) -> RestoreFinding {
        RestoreFinding::Unconfirmed {
            last_observed: self.acknowledged.clone().or(seen),
            planned: self.plan.draft().name().clone(),
        }
    }

    async fn finished(&mut self, finish: Finish) -> LaunchOutcome {
        self.tracker
            .finish(self.events, finish.running, self.known.as_ref())
            .await;
        LaunchOutcome::Ready(finish.target)
    }

    async fn enter(&mut self, step: LaunchStep) -> bool {
        self.tracker
            .enter(self.events, step, self.known.as_ref())
            .await
    }

    fn live(&self) -> Result<(), Stop> {
        if self.cancel.is_cancelled() {
            Err(Stop::Cancelled)
        } else {
            Ok(())
        }
    }

    async fn observe(&mut self) -> Result<Observed, Stop> {
        let hint = self.tracker.current().unwrap_or(LaunchStep::Sandbox);
        let gateway = self.session.deps.gateway.as_ref();
        let mut views = read_until_cancelled(
            self.cancel,
            GatewayOp::Find,
            gateway.find_sandboxes(&SandboxQuery::Labels(LabelSelector::launch(
                self.plan.launch_id(),
            ))),
        )
        .await
        .map_err(|error| failed(hint, error))?;
        self.touched |= !views.is_empty();
        match views.len() {
            0 => Ok(self.vanished_sandbox()),
            1 => {
                let view = views.remove(0);
                self.known = Some(view.name.clone());
                self.acknowledged = Some(view.name.clone());
                match self.settled(view, hint).await? {
                    Observed::Absent => Ok(self.vanished_sandbox()),
                    observed => Ok(observed),
                }
            }
            _ => {
                self.known = None;
                Ok(Observed::Ambiguous(
                    views.into_iter().map(|view| view.name).collect(),
                ))
            }
        }
    }

    fn vanished_sandbox(&mut self) -> Observed {
        if self.known.take().is_some() {
            self.done.forget_sandbox();
        }
        Observed::Absent
    }

    async fn settled(&self, view: SandboxView, hint: LaunchStep) -> Result<Observed, Stop> {
        if !view.phase.accepts_exec() {
            return Ok(Observed::Settling(view));
        }
        let probe = read_until_cancelled(
            self.cancel,
            GatewayOp::ReadFiles,
            probe::read(
                self.session.deps.gateway.as_ref(),
                &view.name,
                self.plan.launch_id(),
            ),
        )
        .await;
        match probe {
            Ok(probe) => Ok(Observed::Ready(view, probe)),
            Err(LaunchError::Gateway(GatewayError::NotFound {
                what: Missing::Sandbox(gone),
            })) if gone == view.name => Ok(Observed::Absent),
            Err(error) => Err(failed(hint, error)),
        }
    }

    async fn act(&mut self, act: Act, bound: &Bound) -> Result<(), Stop> {
        match act {
            Act::Image => self.image().await,
            Act::Provider => self.provider().await,
            Act::Create(image) => self.create(&image, bound.label()).await,
            Act::Replace(sandbox) => self.replace(&sandbox).await,
            Act::Power(sandbox) => self.power(&sandbox).await,
            Act::Wait(kind) => self.wait(kind).await,
            Act::Credentials(sandbox) => self.credentials(&sandbox, bound).await,
            Act::Upload(sandbox) => self.upload(&sandbox).await,
            Act::Hooks(sandbox, plan) => self.hooks(&sandbox, plan).await,
            Act::Start(sandbox, attempt) => self.start(&sandbox, attempt).await,
        }
    }

    async fn image(&mut self) -> Result<(), Stop> {
        let announced = self.enter(LaunchStep::Image).await;
        let (events, plan, cancel) = (self.events, self.plan, self.cancel);
        let engine = self.session.deps.engine.as_ref();
        let (sender, mut receiver) = mpsc::channel(IMAGE_PROGRESS);
        let work = async {
            let result = ensure_held(engine, plan.image_request(), &sender, cancel).await;
            drop(sender);
            result
        };
        let forward = async {
            while let Some(event) = receiver.recv().await {
                if announced {
                    events.emit(LaunchEvent::Image(event)).await;
                }
            }
        };
        let (result, ()) = tokio::join!(work, forward);
        let held = result.map_err(|error| failed(LaunchStep::Image, error))?;
        if announced && held.image.source == ImageSource::Cache {
            self.tracker
                .skip(LaunchStep::Image, SkipReason::ImageCached);
        }
        self.done.image = Some(held.image);
        self.image_hold = Some(held.hold);
        Ok(())
    }

    async fn provider(&mut self) -> Result<(), Stop> {
        let announced = self.enter(LaunchStep::Provider).await;
        let providers: Vec<_> = self.plan.draft().providers().to_vec();
        let accounts: Vec<_> = self.plan.instance_accounts().to_vec();
        let agents: Vec<_> = self
            .plan
            .instances()
            .iter()
            .map(|instance| instance.agent)
            .collect();
        let names: Vec<_> = if providers.is_empty() {
            vec![(
                self.plan.draft().provider().clone(),
                self.plan.account_entry().clone(),
                agents.first().copied().unwrap_or(Agent::Codex),
            )]
        } else {
            providers
                .into_iter()
                .zip(accounts)
                .zip(agents.iter().chain(std::iter::repeat(&Agent::Codex)))
                .map(|((name, account), agent)| (name, account, *agent))
                .collect()
        };
        for (name, account, agent) in &names {
            let metadata = self
                .session
                .launch_metadata(account, *agent, self.cancel)
                .await
                .map_err(|source| match source {
                    cancelled if cancelled.is_cancelled() => Stop::Cancelled,
                    other => failed(
                        LaunchStep::Provider,
                        LaunchError::ProviderUnavailable {
                            account: account.name().clone(),
                            source: Box::new(other),
                        },
                    ),
                })?;
            if let Some(metadata) = &metadata {
                self.kimi.insert(account.name().clone(), metadata.clone());
            }
            let state = read_until_cancelled(
                self.cancel,
                GatewayOp::Provider,
                self.session.deps.gateway.provider_state(name),
            )
            .await
            .map_err(|error| failed(LaunchStep::Provider, error))?;
            self.live()?;
            if state == ProviderState::Present && !Session::holds_static_key(account, *agent) {
                if announced {
                    self.tracker
                        .skip(LaunchStep::Provider, SkipReason::ProviderPresent);
                }
                continue;
            }
            let synced = self
                .session
                .sync_provider(account, name, *agent, metadata.as_ref(), self.cancel)
                .await
                .map_err(|source| match source {
                    cancelled if cancelled.is_cancelled() => Stop::Cancelled,
                    other => failed(
                        LaunchStep::Provider,
                        LaunchError::ProviderUnavailable {
                            account: account.name().clone(),
                            source: Box::new(other),
                        },
                    ),
                })?;
            if !synced && announced {
                self.tracker
                    .skip(LaunchStep::Provider, SkipReason::ProviderPresent);
            }
        }
        self.done.steps.insert(LaunchStep::Provider);
        Ok(())
    }

    async fn create(&mut self, image: &BuiltImage, docker: DockerLabel) -> Result<(), Stop> {
        if self.image_hold.is_none() {
            self.done.image = None;
            return Ok(());
        }
        self.enter(LaunchStep::Sandbox).await;
        let create = self.plan.draft().complete(image, docker);
        let _held = self.hold_workspace().await?;
        self.live()?;
        self.touched = true;
        match self.session.deps.gateway.create_sandbox(&create).await {
            Ok(view) => {
                self.done.created = self.done.created.saturating_add(1);
                self.acknowledged = Some(view.name.clone());
                self.known = Some(view.name);
                Ok(())
            }
            Err(GatewayError::AlreadyExists { .. }) => self.join(create.name()).await,
            Err(error) => {
                self.create_unsettled = error.outcome_unknown();
                Err(failed(LaunchStep::Sandbox, error))
            }
        }
    }

    async fn hold_workspace(&self) -> Result<FileLock, Stop> {
        let deps = &self.session.deps;
        let workspace = self.plan.workspace();
        let held = lock::hold(
            &deps.host,
            &deps.cache_dir,
            &workspace_lock(workspace),
            self.cancel,
        )
        .await
        .map_err(|error| match error {
            LockError::Cancelled => Stop::Cancelled,
            LockError::Fs(error) => failed(LaunchStep::Sandbox, LaunchError::Fs(error)),
            LockError::Path(error) => failed(LaunchStep::Sandbox, LaunchError::Path(error)),
        })?;
        let config = deps
            .config
            .load()
            .await
            .map_err(|error| failed(LaunchStep::Sandbox, error))?;
        match config.workspace(workspace) {
            None => {
                return Err(failed(
                    LaunchStep::Sandbox,
                    LaunchError::WorkspaceRemoved(workspace.clone()),
                ));
            }
            Some(entry) if entry.path != *self.plan.project().path() => {
                return Err(failed(
                    LaunchStep::Sandbox,
                    LaunchError::WorkspaceReplaced(workspace.clone()),
                ));
            }
            Some(_) => {
                self.plan
                    .project()
                    .verify(deps.host.fs.as_ref())
                    .await
                    .map_err(|_| {
                        failed(
                            LaunchStep::Sandbox,
                            LaunchError::WorkspaceReplaced(workspace.clone()),
                        )
                    })?;
            }
        }
        Ok(held)
    }

    async fn join(&mut self, name: &SandboxName) -> Result<(), Stop> {
        let found = read_until_cancelled(
            self.cancel,
            GatewayOp::Find,
            self.session
                .deps
                .gateway
                .find_sandboxes(&SandboxQuery::Name(name.clone())),
        )
        .await
        .map_err(|error| failed(LaunchStep::Sandbox, error))?;
        let Some(view) = found.first() else {
            return self.vanished(name).await;
        };
        let other = SandboxLabels::from_labels(&view.labels)
            .ok()
            .map(|labels| labels.planned.launch);
        if other.as_ref() == Some(self.plan.launch_id()) {
            self.known = Some(view.name.clone());
            self.acknowledged = Some(view.name.clone());
            Ok(())
        } else {
            Err(failed(
                LaunchStep::Sandbox,
                LaunchError::NameCollision {
                    name: name.clone(),
                    other,
                },
            ))
        }
    }

    async fn vanished(&mut self, name: &SandboxName) -> Result<(), Stop> {
        self.done.created = self.done.created.saturating_add(1);
        if self.done.created >= self.session.deps.limits.create_attempts.get() {
            return Err(failed(
                LaunchStep::Sandbox,
                LaunchError::NameCollision {
                    name: name.clone(),
                    other: None,
                },
            ));
        }
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Stop::Cancelled),
            () = self.session.deps.host.clock.sleep(POLL) => Ok(()),
        }
    }

    async fn replace(&mut self, sandbox: &SandboxName) -> Result<(), Stop> {
        self.enter(LaunchStep::Sandbox).await;
        self.live()?;
        self.session
            .deps
            .gateway
            .delete_sandbox(sandbox)
            .await
            .map_err(|error| failed(LaunchStep::Sandbox, error))?;
        self.known = None;
        self.acknowledged = None;
        Ok(())
    }

    async fn power(&mut self, sandbox: &SandboxName) -> Result<(), Stop> {
        self.enter(LaunchStep::Ready).await;
        self.live()?;
        self.session
            .deps
            .gateway
            .set_power(sandbox, PowerAction::Start)
            .await
            .map_err(|error| failed(LaunchStep::Ready, error))?;
        self.done.boot = Boot::Powered;
        Ok(())
    }

    async fn wait(&mut self, kind: Wait) -> Result<(), Stop> {
        self.enter(match kind {
            Wait::Ready => LaunchStep::Ready,
            Wait::Supervisor => LaunchStep::Supervisor,
            Wait::Attempt => LaunchStep::Start,
        })
        .await;
        let clock = &self.session.deps.host.clock;
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(Stop::Cancelled),
            () = clock.sleep(POLL) => {}
        }
        self.done.wait(kind, POLL);
        Ok(())
    }

    async fn write(
        &self,
        step: LaunchStep,
        sandbox: &SandboxName,
        path: &SandboxPath,
        mode: FileMode,
        content: Vec<u8>,
    ) -> Result<(), Stop> {
        self.live()?;
        self.session
            .deps
            .gateway
            .write_file(
                sandbox,
                &SandboxFile {
                    path: path.clone(),
                    mode,
                    content: SecretBytes::new(content),
                },
            )
            .await
            .map_err(|error| failed(step, error))
    }

    async fn credentials(&mut self, sandbox: &SandboxName, bound: &Bound) -> Result<(), Stop> {
        const STEP: LaunchStep = LaunchStep::Credentials;
        self.enter(STEP).await;
        let files = self.plan.files();
        for tuple in self
            .plan
            .instances()
            .iter()
            .filter_map(|instance| {
                jackin_core::lookup_tuple(instance.agent, instance.provider).ok()
            })
            .filter(|tuple| matches!(tuple.id, "T02" | "T03"))
        {
            if let Some(key) = tuple.credential_env() {
                self.read_placeholder(sandbox, key).await?;
            }
        }
        let chatgpt_codex =
            self.plan.instances().iter().any(|instance| {
                instance.agent == Agent::Codex && instance.provider == Provider::Codex
            });
        if chatgpt_codex {
            self.write_codex_auth(sandbox).await?;
        }
        for file in &files.static_files {
            if !file.text.is_empty() {
                self.write_planned(sandbox, file).await?;
            }
        }
        self.write_kimi_credentials(sandbox).await?;
        for file in &files.multi {
            self.write_planned(sandbox, file).await?;
        }
        self.engine_certs(sandbox, bound).await?;
        self.write_planned(sandbox, &files.env).await?;
        self.done.steps.insert(STEP);
        Ok(())
    }

    async fn write_kimi_credentials(&mut self, sandbox: &SandboxName) -> Result<(), Stop> {
        const STEP: LaunchStep = LaunchStep::Credentials;
        let mut prepared = Vec::new();
        for (index, (instance, exec)) in self
            .plan
            .instances()
            .iter()
            .zip(&self.plan.files().layout.exec)
            .enumerate()
        {
            if instance.agent != Agent::KimiCode {
                continue;
            }
            let Some(metadata) = self.kimi.get(&instance.account) else {
                return Err(failed(
                    STEP,
                    LaunchError::ProviderUnavailable {
                        account: instance.account.clone(),
                        source: Box::new(AccountError::MissingCredential {
                            account: instance.account.clone(),
                        }),
                    },
                ));
            };
            let key = "KIMI_API_KEY";
            let outcome = self
                .session
                .deps
                .gateway
                .run_program(
                    &ProgramRun {
                        sandbox: sandbox.clone(),
                        program: sandbox_layout::PRINTENV.clone(),
                        args: vec![key.to_owned()],
                        workdir: None,
                        env: BTreeMap::new(),
                        stdin: ProgramStdin::Closed,
                        touch_on_success: None,
                        timeout: EXEC_TIMEOUT,
                    },
                    self.cancel,
                )
                .await
                .map_err(|error| failed(STEP, error))?;
            let access = placeholder(sandbox, key, outcome.exit_code, &outcome.stdout)
                .map_err(|error| failed(STEP, error))?;
            let home = if index == 0 {
                SandboxPath::from_static("/sandbox")
            } else {
                exec.home.clone()
            };
            let [config, auth] = crate::plan::plan_kimi_files(&home, metadata, &access)
                .map_err(|error| failed(STEP, LaunchError::Path(error)))?;
            prepared.push((config, auth));
        }
        for (config, auth) in prepared {
            self.write_planned(sandbox, &config).await?;
            self.write_planned(sandbox, &auth).await?;
        }
        Ok(())
    }

    async fn write_home_auth(
        &self,
        sandbox: &SandboxName,
        agent: Agent,
        file: &PlannedFile,
    ) -> Result<(), Stop> {
        let relative = file
            .path
            .as_str()
            .strip_prefix("/sandbox")
            .unwrap_or(file.path.as_str());
        let path = SandboxPath::parse(&format!(
            "/sandbox/.jackin/homes/{}{relative}",
            agent.as_str()
        ))
        .map_err(|error| failed(LaunchStep::Credentials, LaunchError::Path(error)))?;
        self.write(
            LaunchStep::Credentials,
            sandbox,
            &path,
            file.mode,
            file.text.clone().into_bytes(),
        )
        .await
    }

    async fn read_placeholder(
        &self,
        sandbox: &SandboxName,
        key: &'static str,
    ) -> Result<String, Stop> {
        const STEP: LaunchStep = LaunchStep::Credentials;
        let outcome = self
            .session
            .deps
            .gateway
            .run_program(
                &ProgramRun {
                    sandbox: sandbox.clone(),
                    program: sandbox_layout::PRINTENV.clone(),
                    args: vec![key.to_owned()],
                    workdir: None,
                    env: BTreeMap::new(),
                    stdin: ProgramStdin::Closed,
                    touch_on_success: None,
                    timeout: EXEC_TIMEOUT,
                },
                self.cancel,
            )
            .await
            .map_err(|error| failed(STEP, error))?;
        placeholder(sandbox, key, outcome.exit_code, &outcome.stdout)
            .map_err(|error| failed(STEP, error))
    }

    async fn write_codex_auth(&mut self, sandbox: &SandboxName) -> Result<(), Stop> {
        const STEP: LaunchStep = LaunchStep::Credentials;
        let spec = Agent::Codex.spec();
        let key = spec.codex.openshell.keys.access_token;
        let placeholder = self.read_placeholder(sandbox, key).await?;
        let codex_instance = self
            .plan
            .instances()
            .iter()
            .find(|instance| instance.agent == Agent::Codex);
        let chatgpt_account = codex_instance
            .and_then(|instance| self.plan.chatgpt_account_for(instance.agent))
            .or_else(|| self.plan.chatgpt_account());
        let Some(chatgpt_account) = chatgpt_account else {
            return Err(failed(
                STEP,
                LaunchError::ProviderUnavailable {
                    account: self.plan.account_entry().name().clone(),
                    source: Box::new(AccountError::MissingCredential {
                        account: self.plan.account_entry().name().clone(),
                    }),
                },
            ));
        };
        let auth = render_auth_json(
            &placeholder,
            chatgpt_account,
            self.session.deps.host.clock.now(),
        );
        self.write(
            STEP,
            sandbox,
            &spec.auth_file.path,
            spec.auth_file.mode,
            auth.clone().into_bytes(),
        )
        .await?;
        for instance in self
            .plan
            .instances()
            .iter()
            .filter(|instance| instance.agent == Agent::Codex)
        {
            let file = PlannedFile {
                path: spec.auth_file.path.clone(),
                mode: spec.auth_file.mode,
                text: auth.clone(),
            };
            self.write_home_auth(sandbox, instance.agent, &file).await?;
        }
        Ok(())
    }

    async fn write_planned(&self, sandbox: &SandboxName, file: &PlannedFile) -> Result<(), Stop> {
        self.write(
            LaunchStep::Credentials,
            sandbox,
            &file.path,
            file.mode,
            file.text.clone().into_bytes(),
        )
        .await
    }

    async fn engine_certs(&self, sandbox: &SandboxName, bound: &Bound) -> Result<(), Stop> {
        const STEP: LaunchStep = LaunchStep::Credentials;
        let (DockerCapability::Enabled(access), Bound::Engine { ca, .. }) =
            (self.plan.docker(), bound)
        else {
            return Ok(());
        };
        let files = certs::read_set(self.session.deps.host.fs.as_ref(), access, *ca)
            .await
            .map_err(|error| failed(STEP, error))?;
        for (cert, bytes) in files {
            self.write(STEP, sandbox, &cert.sandbox_path(), cert.mode(), bytes)
                .await?;
        }
        Ok(())
    }

    async fn upload(&mut self, sandbox: &SandboxName) -> Result<(), Stop> {
        const STEP: LaunchStep = LaunchStep::Upload;
        let announced = self.enter(STEP).await;
        let deps = &self.session.deps;
        let launch = self.plan.launch_id();
        let _held = project::hold(deps, launch, self.cancel)
            .await
            .map_err(|error| failed(STEP, error))?;
        let dir = project::staging_dir(deps, launch).map_err(|error| failed(STEP, error))?;
        let limit = deps.limits.upload;
        let mut upload = None;
        let completed = deps
            .host
            .clock
            .timeout(
                limit,
                Box::pin(async {
                    upload = Some(self.upload_once(sandbox, &dir).await);
                }),
            )
            .await;
        project::release(deps, &dir).await;
        if !completed {
            return Err(failed(
                STEP,
                GatewayError::Timeout {
                    op: GatewayOp::UploadTree,
                    after: limit,
                    group: None,
                },
            ));
        }
        match upload {
            Some(Ok(Uploaded::Done)) => Ok(()),
            Some(Ok(Uploaded::ByPeer)) => {
                if announced {
                    self.tracker
                        .skip(LaunchStep::Upload, SkipReason::AlreadyUploaded);
                }
                Ok(())
            }
            Some(Err(stop)) => Err(stop),
            None => Err(failed(
                STEP,
                GatewayError::Timeout {
                    op: GatewayOp::UploadTree,
                    after: limit,
                    group: None,
                },
            )),
        }
    }

    async fn upload_once(&self, sandbox: &SandboxName, dir: &HostPath) -> Result<Uploaded, Stop> {
        const STEP: LaunchStep = LaunchStep::Upload;
        let deps = &self.session.deps;
        let launch = self.plan.launch_id();
        let marker = sandbox_layout::uploaded_marker(launch);
        let found = read_until_cancelled(
            self.cancel,
            GatewayOp::ReadFiles,
            deps.gateway
                .read_files(sandbox, std::slice::from_ref(&marker)),
        )
        .await
        .map_err(|error| failed(STEP, error))?;
        if found.first().is_some_and(Option::is_some) {
            return Ok(Uploaded::ByPeer);
        }
        let staged = project::stage(deps, self.plan.project(), dir, self.cancel)
            .await
            .map_err(|error| failed(STEP, error))?;
        staged
            .upload(deps, self.plan.project(), sandbox, launch, self.cancel)
            .await
            .map_err(|error| failed(STEP, error))?;
        self.session
            .setup_worktrees(sandbox, self.plan.instances(), self.cancel)
            .await
            .map_err(|error| failed(STEP, error))?;
        self.write(STEP, sandbox, &marker, MARKER_MODE, Vec::new())
            .await?;
        Ok(Uploaded::Done)
    }

    async fn hooks(&mut self, sandbox: &SandboxName, plan: HookPlan) -> Result<(), Stop> {
        const STEP: LaunchStep = LaunchStep::Hooks;
        let announced = self.enter(STEP).await;
        if announced && plan.setup_done {
            self.tracker
                .skip(LaunchStep::Hooks, SkipReason::SetupAlreadyDone);
        }
        if plan.setup || plan.preflight {
            let _held = self.hold_hooks().await?;
            let gateway = self.session.deps.gateway.as_ref();
            let mut setup = plan.setup;
            if setup && self.setup_done(sandbox).await? {
                if announced {
                    self.tracker
                        .skip(LaunchStep::Hooks, SkipReason::SetupAlreadyDone);
                }
                setup = false;
            }
            let env = read_until_cancelled(
                self.cancel,
                GatewayOp::ReadFiles,
                crate::state::env_file(gateway, sandbox, self.plan.launch_id()),
            )
            .await
            .map_err(|error| failed(STEP, error))?;
            let timeout = self.session.deps.limits.hook;
            for (wanted, kind) in [
                (setup, HookKind::Setup),
                (plan.preflight, HookKind::Preflight),
            ] {
                if !wanted {
                    continue;
                }
                self.live()?;
                let touch_on_success = (kind == HookKind::Setup)
                    .then(|| sandbox_layout::setup_done_marker(self.plan.launch_id()));
                hooks::run(
                    HookRun {
                        gateway,
                        sandbox,
                        kind,
                        env: &env,
                        touch_on_success,
                        timeout,
                    },
                    self.cancel,
                )
                .await
                .map_err(|error| failed(STEP, error))?;
            }
        }
        self.done.steps.insert(STEP);
        Ok(())
    }

    async fn hold_hooks(&self) -> Result<FileLock, Stop> {
        let deps = &self.session.deps;
        lock::hold(
            &deps.host,
            &deps.cache_dir,
            &format!("hooks-{}.lock", self.plan.launch_id()),
            self.cancel,
        )
        .await
        .map_err(|error| match error {
            LockError::Cancelled => Stop::Cancelled,
            LockError::Fs(error) => failed(LaunchStep::Hooks, LaunchError::Fs(error)),
            LockError::Path(error) => failed(LaunchStep::Hooks, LaunchError::Path(error)),
        })
    }

    async fn setup_done(&self, sandbox: &SandboxName) -> Result<bool, Stop> {
        let marker = sandbox_layout::setup_done_marker(self.plan.launch_id());
        let found = read_until_cancelled(
            self.cancel,
            GatewayOp::ReadFiles,
            self.session
                .deps
                .gateway
                .read_files(sandbox, std::slice::from_ref(&marker)),
        )
        .await
        .map_err(|error| failed(LaunchStep::Hooks, error))?;
        Ok(found.first().is_some_and(Option::is_some))
    }

    async fn start(
        &mut self,
        sandbox: &SandboxName,
        attempt: jackin_core::AttemptId,
    ) -> Result<(), Stop> {
        self.enter(LaunchStep::Start).await;
        self.write(
            LaunchStep::Start,
            sandbox,
            &sandbox_layout::RUN_START,
            MARKER_MODE,
            StartRequest(attempt).render().into_bytes(),
        )
        .await?;
        self.done.started = Some(attempt);
        Ok(())
    }
}
