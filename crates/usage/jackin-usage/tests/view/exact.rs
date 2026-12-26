// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::presentation;
use jackin_usage::view::{AccountQuota, Meter, MeterTree, Role, UsageView, Used, UsedFraction};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use uuid::Uuid;

fn reading(percent: f64) -> presentation::ReadingText {
    let meter = Meter {
        key: "session".to_owned(),
        name: "session".to_owned(),
        role: Role::Overall,
        window_secs: None,
        resets_at: None,
        used: Used::Fraction(UsedFraction::new(percent / 100.0)),
        rolled_over: false,
        expected: None,
    };
    let account = AccountQuota {
        id: Uuid::nil(),
        email: None,
        email_source: None,
        concealed: false,
        label: "work".to_owned(),
        identity: None,
        plan: None,
        acquisition: AcquisitionMode::PolledApi,
        freshness: FreshnessState::NeverRead,
        outcome: LastOutcome::Ok,
        duplicates: Vec::new(),
        observed: Vec::new(),
        provider_resets: std::collections::BTreeMap::new(),
        saved_reset_granted_at: None,
        absent_windows: std::collections::BTreeMap::new(),
        last_windows: std::collections::BTreeMap::new(),
        meter_trees: vec![MeterTree {
            root: meter.clone(),
            children: Vec::new(),
        }],
        hidden_meters: Vec::new(),
        notes: Vec::new(),
        facts: Vec::new(),
        matched_profiles: Vec::new(),
        expected: None,
    };
    let view = UsageView {
        organization: None,
        now: Timestamp(0),
        utc_offset_secs: 0,
        warn_at: UsedFraction::new(0.8),
        critical_at: UsedFraction::new(0.95),
        groups: Vec::new(),
        attention: Vec::new(),
        expected_resets: Vec::new(),
    };
    presentation::meter_reading(&view, &account, &meter)
}

#[test]
fn a_meter_just_under_full_keeps_the_exact_percent_below_100() {
    let reading = reading(99.999);
    assert_eq!(reading.exact, ">99% used · exact >99.99%");
    assert!(
        reading
            .details
            .iter()
            .any(|line| line.contains("exact >99.99%"))
    );
}
