// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod action;
mod decode;
mod error;
mod locate;
mod model;
mod present;
mod run;
mod wire;

pub use action::{Label, TerminalAction, TerminalScript, terminal_script};
pub use decode::{decode_details, decode_snapshot};
pub use error::ClientError;
pub use locate::{ClientConfig, Environment, Install, InstallSource, locate, locate_in};
pub use model::*;
pub use present::{Meter, MoneyText, balance_text, meter, resource_order, title};
pub use run::{RefreshScope, read_details, read_overview, refresh};
pub use tokio_util::sync::CancellationToken;

pub const SUPPORTED_SCHEMA: u32 = 3;
