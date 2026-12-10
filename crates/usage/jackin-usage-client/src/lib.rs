// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod decode;
mod error;
mod model;
mod wire;

pub use decode::{decode_details, decode_snapshot};
pub use error::ClientError;
pub use model::*;

pub const SUPPORTED_SCHEMA: u32 = 3;
