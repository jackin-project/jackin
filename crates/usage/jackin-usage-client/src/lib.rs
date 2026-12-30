// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod action;
mod decode;
mod error;
mod label;
mod locate;
mod model;
mod present;
mod run;
mod variable;
mod wire;

pub use action::{TerminalAction, TerminalScript, terminal_script};
pub use decode::{decode_details, decode_snapshot};
pub use error::ClientError;
pub use label::Label;
pub use locate::{
    Check, ClientConfig, Environment, Install, InstallSource, LoginEnv, ProbeFailure, check,
    locate, locate_in, locate_in_at,
};
pub use model::*;
pub use present::{
    ExtraUsageCapText, KeyTypeText, Meter, MoneyText, balance_text, extra_usage_cap_text,
    is_fresh_session_window, key_type_text, meter, resource_order, resource_title,
    starts_on_first_use, title, visible_reset,
};
#[doc(hidden)]
pub use run::ALLOWED_VARIABLES;
pub use run::{RefreshScope, read_details, read_overview, refresh, refresh_scheduled};
pub use tokio_util::sync::CancellationToken;
pub use variable::CredentialVariable;

pub const SUPPORTED_SCHEMA: u32 = 4;
