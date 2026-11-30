// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::presentation;
use jackin_usage::view::{AccountQuota, Feed, Meter, Reading, Role, UsageView, Used, UsedFraction};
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
    };
    let account = AccountQuota {
        id: Uuid::nil(),
        label: "work".to_owned(),
        plan: None,
        reading: Reading::Waiting,
        duplicates: Vec::new(),
        feed: Feed::Provider,
        main: Some(meter.clone()),
        secondary: Vec::new(),
        notes: Vec::new(),
        facts: Vec::new(),
    };
    let view = UsageView {
        now: Timestamp(0),
        utc_offset_secs: 0,
        warn_at: UsedFraction::new(0.8),
        critical_at: UsedFraction::new(0.95),
        groups: Vec::new(),
        attention: Vec::new(),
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
