// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::num::NonZeroU16;
use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use jackin_core::{
    AccountName, BuilderName, EnvName, GatewayName, HintId, HintKind, LaunchId, OpReference,
    OpenShellWorkspace, OrganizationMember, OrganizationName, PlainEnvValue, Platform, Provider,
    RoleName, RoleRev, SandboxName, WorkspaceName,
};

use crate::error::CommandError;

#[derive(Debug, Parser)]
#[command(
    name = "jackin",
    about = "Run Codex in OpenShell sandboxes",
    version = env!("JACKIN_VERSION")
)]
pub struct Cli {
    #[arg(long, global = true, help = "Gateway name from the jackin config")]
    pub gateway: Option<GatewayName>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    #[command(subcommand, about = "Manage the jackin gateway entries")]
    Gateway(GatewayCommand),
    #[command(about = "Fetch the sandbox branches into the host repository")]
    Export(SandboxArg),
    #[command(about = "Stop a sandbox")]
    Stop(SandboxArg),
    #[command(about = "Start a stopped sandbox")]
    Start(SandboxArg),
    #[command(about = "Delete a sandbox; refuses unexported work without --force")]
    Purge(PurgeArgs),
    #[command(subcommand, about = "Manage accounts and their bindings")]
    Account(AccountCommand),
    #[command(about = "Check the host tools, the gateway, and the engine socket")]
    Doctor,
    #[command(about = "Build the role image and print its image ID")]
    Build(BuildArgs),
    #[command(about = "Build the image if needed, launch a sandbox, and attach to Codex")]
    Load(Box<LoadArgs>),
    #[command(about = "Reattach to the Codex terminal of a sandbox")]
    Attach(AttachArgs),
    #[command(subcommand, about = "Manage agent instances in a sandbox")]
    Agent(AgentCommand),
    #[command(about = "Merge each agent branch into the lead branch in the sandbox")]
    Integrate(SandboxArg),
    #[command(about = "Open a new shell in a sandbox")]
    Shell(SandboxArg),
    #[command(about = "List the jackin sandboxes")]
    Ls(JsonArg),
    #[command(about = "Show the limit windows of each account")]
    Usage(UsageArgs),
    #[command(about = "Show a sandbox, its labels, providers, and policy status")]
    Inspect(InspectArgs),
    #[command(subcommand, about = "Manage role sources")]
    Role(RoleCommand),
    #[command(subcommand, about = "Manage workspaces")]
    Workspace(WorkspaceCommand),
    #[command(subcommand, about = "Group usage accounts into organizations")]
    Org(OrgCommand),
}

#[derive(Debug, Subcommand)]
pub enum OrgCommand {
    #[command(about = "Create an organization")]
    Create(OrgArg),
    #[command(about = "Rename an organization")]
    Rename(OrgRenameArgs),
    #[command(about = "Remove an organization; its accounts are untouched")]
    Rm(OrgArg),
    #[command(
        about = "List the organizations, their members and the usage accounts in none of them"
    )]
    Ls(JsonArg),
    #[command(about = "Put accounts in an organization, moving them from another one")]
    Assign(OrgMembersArgs),
    #[command(about = "Take accounts out of an organization")]
    Unassign(OrgMembersArgs),
}

#[derive(Debug, Args)]
pub struct OrgArg {
    #[arg(help = "Organization name")]
    pub name: OrganizationName,
}

#[derive(Debug, Args)]
pub struct OrgRenameArgs {
    #[arg(help = "Organization name")]
    pub name: OrganizationName,
    #[arg(help = "New organization name")]
    pub new_name: OrganizationName,
}

#[derive(Debug, Args)]
pub struct OrgMembersArgs {
    #[arg(help = "Organization name")]
    pub name: OrganizationName,
    #[arg(
        required = true,
        value_name = "ACCOUNT",
        help = "Account email, or a stable usage account ID"
    )]
    pub accounts: Vec<OrganizationMember>,
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    #[command(about = "Restart one agent instance in a sandbox")]
    Restart(AgentRestartArgs),
}

#[derive(Debug, Args)]
pub struct AgentRestartArgs {
    #[arg(help = "Sandbox name")]
    pub sandbox: SandboxName,
    #[arg(help = "Agent name")]
    pub agent: String,
}

#[derive(Debug, Subcommand)]
pub enum GatewayCommand {
    #[command(about = "Add a gateway entry")]
    Add(GatewayAddArgs),
    #[command(about = "List the gateway entries")]
    Ls(JsonArg),
    #[command(about = "Remove a gateway entry")]
    Rm(GatewayRmArgs),
}

#[derive(Debug, Subcommand)]
pub enum AccountCommand {
    #[command(subcommand, about = "Manage usage connections on this host")]
    Usage(UsageAccountCommand),
    #[command(about = "Add an account")]
    Add(AccountAddArgs),
    #[command(about = "List the accounts")]
    Ls(JsonArg),
    #[command(about = "Remove an account")]
    Rm(AccountArg),
    #[command(
        about = "Make an account the default of its provider, or clear the default of a provider"
    )]
    Default(AccountDefaultArgs),
    #[command(about = "Bind an account to a role or a workspace")]
    Bind(BindArgs),
}

#[derive(Debug, Args)]
pub struct UsageArgs {
    #[command(subcommand)]
    pub command: Option<UsageCommand>,
    #[arg(long, help = "Print JSON")]
    pub json: bool,
    #[arg(long, value_name = "NAME", help = "Show only one organization")]
    pub org: Option<OrganizationName>,
}

#[derive(Debug, Subcommand)]
pub enum UsageCommand {
    #[command(about = "Receive quota updates from the signed-in Antigravity CLI status line")]
    AntigravityStatusline {
        #[arg(
            long,
            value_name = "PATH",
            help = "Receive the report in the Jackin database used for enrollment"
        )]
        database: Option<PathBuf>,
    },
    #[command(about = "Connect the Jackin usage browser extension")]
    BrowserBridge(BrowserBridgeArgs),
    #[command(about = "List usage providers, connection counts and tracking availability")]
    Providers {
        #[arg(help = "Show one provider by ID")]
        provider: Option<String>,
        #[arg(long, help = "Print a structured provider catalog")]
        json: bool,
        #[arg(long, value_name = "NAME", help = "Count only one organization")]
        org: Option<OrganizationName>,
    },
    #[command(about = "Set the usage proxy interactively, or disable it")]
    Proxy {
        #[arg(long, help = "Remove the usage proxy")]
        off: bool,
    },
    #[command(about = "Read usage for execution-account credential sources on this host")]
    Host(JsonArg),
    #[command(about = "Discover local agent profiles and summarize their read-only usage")]
    Local(UsageLocalArgs),
    #[command(about = "Install, open, check or remove the Jackin Usage macOS app")]
    App(UsageAppArgs),
    #[command(
        subcommand,
        about = "Record resets that a provider announced but does not report yet"
    )]
    Hint(HintCommand),
    #[command(about = "Print a redacted usage report for sharing")]
    Share {
        #[arg(long, value_name = "NAME", help = "Share only one organization")]
        org: Option<OrganizationName>,
    },

    #[command(about = "Read saved usage without accessing providers or credentials")]
    Snapshot {
        #[command(flatten)]
        filter: UsageFilter,
        #[arg(long, help = "Print JSON")]
        json: bool,
    },
    #[command(about = "Show a time-ordered spend schedule for each account")]
    Plan {
        #[command(flatten)]
        filter: UsageFilter,
        #[arg(long, help = "Print JSON")]
        json: bool,
    },
    #[command(about = "Show saved account limits, reset inventory and usage history")]
    Details {
        #[command(flatten)]
        filter: UsageFilter,
        #[arg(long, help = "Print a structured JSON report")]
        json: bool,
    },
    #[command(about = "Sign in interactively to an isolated browser profile for a usage account")]
    Login {
        #[arg(help = "Stable usage account ID")]
        account: uuid::Uuid,
    },
    #[command(
        about = "Capture or import a browser snapshot for a usage account",
        long_about = "Capture Anthropic API, OpenAI API, or Google Cloud usage from an isolated browser profile or the Jackin browser extension bridge. Pipe browser-capture JSON on stdin to import a snapshot, including prepaid credits for a Claude organization."
    )]
    Capture {
        #[arg(help = "Stable usage account ID")]
        account: uuid::Uuid,
    },
    #[command(about = "Refresh connected accounts from their providers")]
    Refresh {
        #[command(flatten)]
        filter: UsageFilter,
        #[arg(long, help = "Print the refreshed snapshot as JSON")]
        json: bool,
        #[arg(
            long,
            help = "Run a background scheduled refresh that honors cooldowns and skips browser capture"
        )]
        scheduled: bool,
    },
    #[command(about = "Confirm and spend one available reset from the account's saved inventory")]
    Redeem {
        #[arg(help = "Stable usage account ID")]
        account: uuid::Uuid,
        #[arg(help = "Reset number from the account inventory, starting at 1")]
        reset: std::num::NonZeroUsize,
    },
}

#[derive(Debug, Subcommand)]
pub enum HintCommand {
    #[command(
        about = "Record an announced reset so that Spend first can use it",
        long_about = "Record a reset that a provider announced. Spend first treats the announced time as a deadline until the provider reports the reset, the time passes, or you remove the hint. Nothing contacts a provider and no saved reset is claimed."
    )]
    Add(HintAddArgs),
    #[command(about = "List the recorded reset hints")]
    Ls(JsonArg),
    #[command(about = "Remove a recorded reset hint")]
    Rm(HintRmArgs),
}

#[derive(Debug, Args)]
pub struct HintAddArgs {
    #[arg(help = "Usage provider ID, for example codex or claude")]
    pub provider: String,
    #[command(flatten)]
    pub when: HintWhen,
    #[arg(
        long,
        value_name = "ZONE",
        help = "IANA time zone of times without an offset, for example America/Los_Angeles"
    )]
    pub tz: Option<String>,
    #[arg(
        long,
        value_enum,
        value_name = "KIND",
        help = "What the reset does (default unknown, which counts as a refill)"
    )]
    pub kind: Option<HintKindArg>,
    #[arg(
        long = "account",
        value_name = "ID|EMAIL",
        help = "Account the hint applies to (repeatable, default all subscription accounts of the provider)"
    )]
    pub accounts: Vec<OrganizationMember>,
    #[arg(long, value_name = "TEXT", help = "Note that is shown with the hint")]
    pub note: Option<String>,
    #[arg(long, value_name = "URL", help = "Link to the announcement")]
    pub url: Option<String>,
    #[arg(long, help = "Print JSON")]
    pub json: bool,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct HintWhen {
    #[arg(long, value_name = "TIME", help = "The reset happens at this time")]
    pub at: Option<String>,
    #[arg(
        long,
        value_name = "TIME",
        help = "The reset happens no later than this time"
    )]
    pub by: Option<String>,
    #[arg(long, value_name = "TIME", help = "The reset happens around this time")]
    pub around: Option<String>,
    #[arg(
        long,
        num_args = 2,
        value_names = ["FROM", "UNTIL"],
        help = "The reset happens between these two times"
    )]
    pub between: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum HintKindArg {
    Refill,
    Credit,
    Unknown,
}

impl From<HintKindArg> for HintKind {
    fn from(arg: HintKindArg) -> HintKind {
        match arg {
            HintKindArg::Refill => HintKind::Refill,
            HintKindArg::Credit => HintKind::Credit,
            HintKindArg::Unknown => HintKind::Unknown,
        }
    }
}

#[derive(Debug, Args)]
pub struct HintRmArgs {
    #[arg(help = "Hint ID from jackin usage hint ls")]
    pub id: HintId,
    #[arg(long, help = "Print JSON")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct UsageAppArgs {
    #[command(subcommand)]
    pub command: Option<UsageAppCommand>,
}

#[derive(Debug, Subcommand)]
pub enum UsageAppCommand {
    #[command(about = "Install the Jackin Usage app bundle and open it")]
    Install(UsageAppInstallArgs),
    #[command(about = "Open the installed Jackin Usage app")]
    Open,
    #[command(about = "Show the installed Jackin Usage app and whether it matches this jackin")]
    Status {
        #[arg(long, help = "Print JSON")]
        json: bool,
    },
    #[command(about = "Remove the installed Jackin Usage app")]
    Uninstall {
        #[arg(
            long,
            value_name = "DIR",
            help = "Directory that holds the app (default ~/Applications)"
        )]
        dir: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
pub struct UsageAppInstallArgs {
    #[arg(
        long,
        value_name = "PATH",
        help = "App bundle directory or a zip with exactly one app bundle"
    )]
    pub from: PathBuf,
    #[arg(
        long,
        value_name = "DIR",
        help = "Directory that receives the app (default ~/Applications)"
    )]
    pub dir: Option<PathBuf>,
    #[arg(long, help = "Stop a running Jackin Usage app before the swap")]
    pub restart: bool,
}

#[derive(Debug, Args)]
#[command(subcommand_precedence_over_arg = true)]
pub struct BrowserBridgeArgs {
    #[command(subcommand)]
    pub command: Option<BrowserBridgeCommand>,
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        help = "Jackin usage database"
    )]
    pub database: Option<PathBuf>,
    #[arg(
        hide = true,
        num_args = 0..,
        allow_hyphen_values = true,
        help = "Native Messaging arguments supplied by the browser"
    )]
    _caller_args: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum BrowserBridgeCommand {
    #[command(about = "Install the Native Messaging host for the Jackin browser extension")]
    Install {
        #[arg(
            long = "extension-id",
            value_name = "ID",
            help = "Chromium extension ID from chrome://extensions (required, repeatable)"
        )]
        extension_ids: Vec<String>,
    },
}

#[derive(Debug, Args)]
pub struct UsageLocalArgs {
    #[arg(
        long,
        help = "Filter by local tool (claude-code, codex, omp, pi, opencode, grok, kimi, minimax, amp)"
    )]
    pub tool: Option<String>,
    #[arg(long, help = "Filter by provider")]
    pub provider: Option<String>,
    #[arg(long, help = "Expand dormant profiles with zero recorded sessions")]
    pub all: bool,
    #[arg(long, help = "Print JSON")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct UsageLsArgs {
    #[arg(long, help = "Print JSON")]
    pub json: bool,
    #[arg(long, help = "Show the fetch time, the full ID and the last error")]
    pub wide: bool,
    #[arg(long, value_name = "NAME", help = "Select one organization")]
    pub org: Option<OrganizationName>,
}

#[derive(Debug, Args)]
pub struct UsageFilter {
    #[arg(long, help = "Select a provider")]
    pub provider: Option<String>,
    #[arg(long, help = "Select a usage account by its stable ID")]
    pub account: Option<uuid::Uuid>,
    #[arg(long, value_name = "NAME", help = "Select one organization")]
    pub org: Option<OrganizationName>,
}

impl UsageFilter {
    pub fn within(mut self, outer: Option<OrganizationName>) -> Result<UsageFilter, CommandError> {
        self.org = merge_org(outer, self.org)?;
        Ok(self)
    }
}

pub fn merge_org(
    outer: Option<OrganizationName>,
    inner: Option<OrganizationName>,
) -> Result<Option<OrganizationName>, CommandError> {
    match (outer, inner) {
        (Some(outer), Some(inner)) if outer != inner => Err(CommandError::Argument(format!(
            "--org names both {outer} and {inner}"
        ))),
        (outer, inner) => Ok(outer.or(inner)),
    }
}

pub fn reject_org(org: Option<&OrganizationName>) -> Result<(), CommandError> {
    match org {
        Some(_) => Err(CommandError::Argument(
            "--org does not apply to this usage command".to_owned(),
        )),
        None => Ok(()),
    }
}

#[derive(Debug, Subcommand)]
pub enum UsageAccountCommand {
    #[command(
        subcommand,
        about = "Manage CLIProxyAPI hubs and their mirrored usage accounts"
    )]
    Hub(HubCommand),
    #[command(about = "List usage connections")]
    Ls(UsageLsArgs),
    #[command(about = "Connect a usage account interactively")]
    Connect {
        #[arg(help = "Usage provider ID")]
        provider: String,
        #[arg(long, help = "Provider cluster for a regional account")]
        region: Option<String>,
        #[arg(
            long,
            help = "Kimi or MiniMax authentication method (key or device); device requires a registered OAuth client ID"
        )]
        auth: Option<jackin_usage::onboarding::UsageAuth>,
        #[arg(
            long,
            help = "Antigravity only: connect through the Antigravity CLI status line instead of Google sign-in"
        )]
        status_line: bool,
        #[arg(
            long,
            help = "Anthropic API or OpenAI API only: attach an Admin API key (read from hidden prompt or stdin) for spend-delta refreshes"
        )]
        admin_key: bool,
    },
    #[command(
        about = "Attach or replace the Admin API key for an Anthropic API or OpenAI API account"
    )]
    SetAdminKey {
        #[arg(help = "Stable usage account ID")]
        id: uuid::Uuid,
    },
    #[command(about = "Remove the Admin API key from an Anthropic API or OpenAI API account")]
    ClearAdminKey {
        #[arg(help = "Stable usage account ID")]
        id: uuid::Uuid,
    },
    #[command(about = "Sign in again and keep the account settings")]
    Reconnect {
        #[arg(help = "Stable usage account ID")]
        id: uuid::Uuid,
        #[arg(long, help = "Provider cluster for a regional account")]
        region: Option<String>,
        #[arg(
            long,
            help = "Kimi or MiniMax authentication method (key or device); device requires a registered OAuth client ID"
        )]
        auth: Option<jackin_usage::onboarding::UsageAuth>,
    },
    #[command(about = "Replace the API key for a usage account")]
    ReplaceKey {
        #[arg(help = "Stable usage account ID")]
        id: uuid::Uuid,
        #[arg(long, help = "Provider cluster for a regional account")]
        region: Option<String>,
    },
    #[command(about = "Set the email address of an account without a provider-supplied email")]
    SetEmail {
        #[arg(help = "Stable usage account ID")]
        id: uuid::Uuid,
        #[arg(help = "Account email address")]
        email: String,
    },
    #[command(about = "Set the display name of a usage account")]
    Rename {
        #[arg(help = "Stable usage account ID")]
        id: uuid::Uuid,
        #[arg(help = "New display name")]
        label: String,
    },
    #[command(about = "Remove a local usage connection")]
    Rm {
        #[arg(help = "Stable usage account ID")]
        id: uuid::Uuid,
    },
}

#[derive(Debug, Subcommand)]
pub enum HubCommand {
    #[command(about = "List connected hubs")]
    Ls,
    #[command(about = "Connect a CLIProxyAPI hub and mirror its accounts")]
    Connect {
        #[arg(help = "CLIProxyAPI server address")]
        address: String,
    },
    #[command(about = "Validate and replace a hub management key")]
    ReplaceKey {
        #[arg(help = "Stable hub ID")]
        id: uuid::Uuid,
    },
    #[command(about = "Reconcile the local accounts with a hub")]
    Sync {
        #[arg(help = "Stable hub ID")]
        id: uuid::Uuid,
    },
    #[command(about = "Remove a local hub connection and its mirrored accounts")]
    Rm {
        #[arg(help = "Stable hub ID")]
        id: uuid::Uuid,
    },
}

#[derive(Debug, Subcommand)]
pub enum RoleCommand {
    #[command(about = "Add a role source")]
    Add(RoleAddArgs),
    #[command(about = "List the role sources")]
    Ls(JsonArg),
    #[command(about = "Remove a role source")]
    Rm(RoleArg),
    #[command(about = "Validate a role manifest, its Dockerfile, and its policy file")]
    Check(RoleCheckArgs),
}

#[derive(Debug, Subcommand)]
pub enum WorkspaceCommand {
    #[command(about = "Add a workspace")]
    Add(WorkspaceAddArgs),
    #[command(about = "List the workspaces")]
    Ls(JsonArg),
    #[command(about = "Remove a workspace")]
    Rm(WorkspaceArg),
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum PlatformArg {
    #[value(name = "linux/arm64")]
    LinuxArm64,
    #[value(name = "linux/amd64")]
    LinuxAmd64,
}

impl From<PlatformArg> for Platform {
    fn from(arg: PlatformArg) -> Platform {
        match arg {
            PlatformArg::LinuxArm64 => Platform::LinuxArm64,
            PlatformArg::LinuxAmd64 => Platform::LinuxAmd64,
        }
    }
}

#[derive(Debug, Args)]
pub struct JsonArg {
    #[arg(long, help = "Print JSON")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct GatewayRmArgs {
    #[arg(help = "Gateway name from the jackin config")]
    pub name: GatewayName,
    #[arg(
        long,
        help = "Remove the entry without contacting the gateway; its OpenShell providers stay on it"
    )]
    pub offline: bool,
}

#[derive(Debug, Args)]
pub struct GatewayAddArgs {
    #[arg(help = "Name of the gateway as registered with openshell gateway add")]
    pub name: GatewayName,
    #[arg(
        long,
        default_value = "default",
        help = "OpenShell workspace that jackin uses"
    )]
    pub workspace: OpenShellWorkspace,
    #[arg(
        long,
        default_value = "default",
        help = "Docker buildx builder with the docker driver"
    )]
    pub builder: BuilderName,
    #[arg(
        long,
        value_enum,
        help = "Image platform; defaults to the host architecture"
    )]
    pub platform: Option<PlatformArg>,
    #[arg(
        long,
        requires = "engine_certs",
        help = "Port of the dedicated Docker engine on host.openshell.internal"
    )]
    pub engine_port: Option<NonZeroU16>,
    #[arg(
        long,
        requires = "engine_port",
        help = "Directory with the engine client ca.pem, cert.pem, and key.pem"
    )]
    pub engine_certs: Option<PathBuf>,
    #[arg(long, help = "Make this the default gateway")]
    pub default: bool,
}

#[derive(Debug, Args)]
pub struct AccountArg {
    #[arg(help = "Account name")]
    pub account: AccountName,
}

#[derive(Debug, Args)]
pub struct AccountDefaultArgs {
    #[arg(
        help = "Account name to make the default account of its provider",
        required_unless_present = "clear",
        conflicts_with = "clear"
    )]
    pub account: Option<AccountName>,
    #[arg(
        long,
        value_name = "PROVIDER",
        help = "Remove the default account of this provider"
    )]
    pub clear: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("scope").required(true).multiple(false).args(["role", "workspace"])))]
pub struct BindArgs {
    #[arg(help = "Account name")]
    pub account: AccountName,
    #[arg(long, help = "Role that gets the account as its default")]
    pub role: Option<RoleName>,
    #[arg(long, help = "Workspace that gets the account for its provider")]
    pub workspace: Option<WorkspaceName>,
    #[arg(long, help = "Agent that gets the account for a role binding")]
    pub agent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindScope {
    Role {
        role: RoleName,
        agent: jackin_core::Agent,
    },
    Workspace(WorkspaceName),
}

impl BindArgs {
    pub fn scope(&self) -> Result<BindScope, CommandError> {
        match (&self.role, &self.workspace, &self.agent) {
            (Some(role), None, Some(agent)) => Ok(BindScope::Role {
                role: role.clone(),
                agent: parse_agent(agent)?,
            }),
            (Some(_), None, None) => {
                Err(CommandError::Argument("--role requires --agent".to_owned()))
            }
            (None, Some(_), Some(_)) => Err(CommandError::Argument(
                "--agent is only allowed with --role".to_owned(),
            )),
            (None, Some(workspace), None) => Ok(BindScope::Workspace(workspace.clone())),
            _ => Err(CommandError::Argument(
                "pass exactly one of --role and --workspace".to_owned(),
            )),
        }
    }
}

#[derive(Debug, Args)]
pub struct RoleArg {
    #[arg(help = "Role name")]
    pub name: RoleName,
}

#[derive(Debug, Args)]
pub struct RoleAddArgs {
    #[arg(help = "Role name")]
    pub name: RoleName,
    #[arg(help = "Role directory, or the URL of a Git repository")]
    pub source: String,
    #[arg(long, help = "Branch, tag, or commit of a Git source")]
    pub rev: Option<RoleRev>,
}

#[derive(Debug, Args)]
pub struct RoleCheckArgs {
    #[arg(help = "Role repository directory")]
    pub path: PathBuf,
}

#[derive(Debug, Args)]
pub struct WorkspaceArg {
    #[arg(help = "Workspace name")]
    pub name: WorkspaceName,
}

#[derive(Debug, Args)]
pub struct WorkspaceAddArgs {
    #[arg(help = "Workspace name")]
    pub name: WorkspaceName,
    #[arg(help = "Project directory")]
    pub path: PathBuf,
    #[arg(long, help = "Enable the Docker capability for this workspace")]
    pub docker: bool,
}

#[derive(Debug, Args)]
pub struct SandboxArg {
    #[arg(help = "Sandbox name")]
    pub sandbox: SandboxName,
}

#[derive(Debug, Args)]
pub struct InspectArgs {
    #[arg(help = "Sandbox name")]
    pub sandbox: SandboxName,
    #[arg(long, help = "Print JSON")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BuildArgs {
    #[arg(help = "Role name; defaults to the workspace default role")]
    pub role: Option<RoleName>,
    #[arg(long, help = "Agent whose image bytes are built; default: codex")]
    pub agent: Option<String>,
    #[arg(
        long,
        help = "Provider tuple to validate; default: the agent's native provider"
    )]
    pub provider: Option<String>,
    #[arg(long, help = "Model tuple to validate; default: the tuple default")]
    pub model: Option<String>,
    #[arg(long, help = "Build the image again")]
    pub rebuild: bool,
    #[arg(long, help = "Print JSON")]
    pub json: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialArg {
    Env(EnvName),
    OnePassword(OpReference),
    File(PathBuf),
    OmpHost,
}

const MAX_ENV_NAME: usize = 128;

impl CredentialArg {
    pub fn parse(text: &str) -> Result<CredentialArg, CommandError> {
        const FORMS: &str =
            "--credential expects env:NAME, an op:// reference, file:PATH, or omp-host";
        let bad = || CommandError::Argument(FORMS.to_owned());
        if let Some(name) = text.strip_prefix("env:") {
            if name.len() > MAX_ENV_NAME {
                return Err(bad());
            }
            return EnvName::parse(name)
                .map(CredentialArg::Env)
                .map_err(|_| bad());
        }
        if text == "omp-host" {
            return Ok(CredentialArg::OmpHost);
        }
        if text.starts_with("op://") {
            return OpReference::parse(text)
                .map(CredentialArg::OnePassword)
                .map_err(|_| bad());
        }
        match text.strip_prefix("file:") {
            Some(path) if !path.is_empty() => Ok(CredentialArg::File(PathBuf::from(path))),
            _ => Err(bad()),
        }
    }
}

pub fn parse_agent(text: &str) -> Result<jackin_core::Agent, CommandError> {
    jackin_core::Agent::ALL
        .into_iter()
        .find(|agent| agent.as_str() == text)
        .ok_or_else(|| {
            let names: Vec<&str> = jackin_core::Agent::ALL
                .into_iter()
                .map(jackin_core::Agent::as_str)
                .collect();
            CommandError::Argument(format!(
                "the agent is unknown; expected one of {}",
                names.join(", ")
            ))
        })
}

pub fn parse_provider(text: &str) -> Result<Provider, CommandError> {
    Provider::ALL
        .into_iter()
        .find(|provider| provider.as_str() == text)
        .ok_or_else(|| {
            let names: Vec<&str> = Provider::ALL.into_iter().map(Provider::as_str).collect();
            CommandError::Argument(format!(
                "the provider is unknown; expected one of {}",
                names.join(", ")
            ))
        })
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("source")
        .required(true)
        .multiple(false)
        .args(["chatgpt_from", "credential", "from_host_login"])
))]
pub struct AccountAddArgs {
    #[arg(help = "Provider of the account")]
    pub provider: String,
    #[arg(long, help = "Account name")]
    pub name: AccountName,
    #[arg(long, help = "Provider cluster for a regional account")]
    pub region: Option<String>,
    #[arg(
        long,
        help = "Agent to sync this account for; defaults to the provider native agent, or omp for omp-only providers"
    )]
    pub agent: Option<String>,
    #[arg(
        long = "chatgpt-from",
        value_name = "CODEX_HOME",
        help = "Import a Codex ChatGPT login"
    )]
    pub chatgpt_from: Option<PathBuf>,
    #[arg(
        long = "from-host-login",
        help = "Import the host login for the provider"
    )]
    pub from_host_login: bool,
    #[arg(
        long,
        value_name = "SOURCE",
        help = "Credential as env:NAME, an op:// reference, file:PATH, or omp-host"
    )]
    pub credential: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvAssignment {
    pub name: EnvName,
    pub value: PlainEnvValue,
}

impl EnvAssignment {
    pub fn parse(text: &str) -> Result<EnvAssignment, CommandError> {
        let bad = || CommandError::Argument("--env expects NAME=VALUE".to_owned());
        let (name, value) = text.split_once('=').ok_or_else(bad)?;
        let name = EnvName::parse(name).map_err(|_| bad())?;
        let value = PlainEnvValue::parse(value).map_err(|source| CommandError::EnvValue {
            name: name.clone(),
            source,
        })?;
        Ok(EnvAssignment { name, value })
    }
}

#[derive(Debug, Args)]
pub struct LoadArgs {
    #[arg(help = "Role name; defaults to the workspace default role")]
    pub role: Option<RoleName>,
    #[arg(default_value = ".", help = "Project directory")]
    pub path: PathBuf,
    #[arg(long, help = "Account to use for this launch")]
    pub account: Option<AccountName>,
    #[arg(long, help = "Agent to run for this launch; repeat for more instances")]
    pub agent: Vec<String>,
    #[arg(long, help = "Provider to use for this launch")]
    pub provider: Option<String>,
    #[arg(
        long = "provider-for",
        value_name = "AGENT=PROVIDER",
        help = "Provider for one instance"
    )]
    pub provider_for: Vec<String>,
    #[arg(
        long = "account-for",
        value_name = "AGENT=ACCOUNT",
        help = "Account for one instance"
    )]
    pub account_for: Vec<String>,
    #[arg(
        long = "model-for",
        value_name = "AGENT=MODEL",
        help = "Model for one instance"
    )]
    pub model_for: Vec<String>,
    #[arg(long, help = "Model to use for this launch")]
    pub model: Option<String>,
    #[arg(long, help = "Task text for the instances")]
    pub task: Option<String>,
    #[arg(long = "task-file", help = "Host file that holds the task text")]
    pub task_file: Option<PathBuf>,
    #[arg(long, help = "GitHub issue URL that holds the task")]
    pub issue: Option<String>,
    #[arg(long, help = "Build the image again")]
    pub rebuild: bool,
    #[arg(long, help = "Continue an earlier launch")]
    pub launch_id: Option<LaunchId>,
    #[arg(
        long = "env",
        value_name = "NAME=VALUE",
        help = "Value for a role env entry"
    )]
    pub env: Vec<String>,
}

#[derive(Debug, Args)]
pub struct AttachArgs {
    #[arg(help = "Sandbox name")]
    pub sandbox: SandboxName,
    #[arg(
        long,
        conflicts_with = "agent",
        help = "Run preflight and start Codex again after it exited; it cannot be combined with --agent"
    )]
    pub restart: bool,
    #[arg(
        long,
        conflicts_with = "restart",
        help = "Attach to this agent instance instead of the lead; it cannot be combined with --restart"
    )]
    pub agent: Option<String>,
}

#[derive(Debug, Args)]
pub struct PurgeArgs {
    #[arg(help = "Sandbox name")]
    pub sandbox: SandboxName,
    #[arg(long, help = "Delete the sandbox even when its work is not exported")]
    pub force: bool,
}
