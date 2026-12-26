// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

pub mod accounts;
pub mod balances;
pub mod build;
pub mod card;
pub mod detail;
pub mod expected;
mod first;
pub mod local;
pub mod model;
pub mod observed;
pub mod priority;
pub mod render;
pub mod report;
pub mod resets;
pub mod schedule;
pub mod text;
mod timing;

pub use accounts::{ACCOUNTS_TABLE_MIN_WIDTH, accounts_lines};
pub use balances::{BALANCES_MIN_WIDTH, BalanceRow, balance_rows, balances_lines};
pub use build::{ViewFilter, build, build_from_bundle};
pub use card::card;
pub use expected::{
    ExpectedMark, ExpectedReset, HintStatus, expected_lines, expected_summary, hint_provider_name,
    recorded_hints, takes_hints,
};
pub use first::{SpendFirstAction, SpendFirstKind, spend_first};
pub use model::{
    AccountQuota, Activity, Attention, Currency, ExpectedDeadline, Fact, MatchedLocalProfile,
    Meter, MeterTree, Note, OfferState, PositiveAmount, ProviderGroup, ResetCredit, ResetStatus,
    Role, TodayTokens, Unit, UsageView, Used, UsedFraction, short_id,
};
pub use observed::{ObservedReset, ResetCause, WindowPoint, observed_lines};
pub use priority::{
    SpendKind, SpendPriorityRow, SpendPriorityStep, SpendRoute, spend_priority_lines,
    spend_priority_rows,
};
pub use render::{Ctx, Depth, Line, Report, Span, Tone};
pub use report::report;
pub use schedule::{
    AccountSpendPlan, PhaseCredit, ScheduleActionKind, SchedulePhase, spend_plan, spend_plan_lines,
};
pub use timing::StartState;
