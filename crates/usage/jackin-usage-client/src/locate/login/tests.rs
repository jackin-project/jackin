// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;
use std::time::Duration;

use tokio::time::Instant;

use super::{MARKER, Probe, Slot, TIMEOUT_MEMORY, parse, remembered};
use crate::locate::{LoginEnv, ProbeFailure};

#[test]
fn a_timeout_is_remembered_for_the_window_and_forgotten_after_it() {
    let at = Instant::now();
    let slot = Slot::TimedOut(at);
    let expected = Some(Probe::unavailable(ProbeFailure::Timeout));
    assert_eq!(remembered(&slot, at), expected);
    assert_eq!(
        remembered(&slot, at + TIMEOUT_MEMORY - Duration::from_millis(1)),
        expected
    );
    assert_eq!(remembered(&slot, at + TIMEOUT_MEMORY), None);
}

#[test]
fn a_success_is_remembered_and_an_empty_slot_is_not() {
    let probe = Probe {
        login: LoginEnv::Probed {
            xdg_config: Some(PathBuf::from("/c")),
            xdg_cache: None,
        },
        jackin: None,
    };
    let now = Instant::now();
    assert_eq!(
        remembered(&Slot::Probed(probe.clone()), now + Duration::from_hours(24)),
        Some(probe)
    );
    assert_eq!(remembered(&Slot::Empty, now), None);
}

#[test]
fn output_without_the_marker_is_not_a_probe() {
    assert_eq!(parse("jackin_path=/x/jackin\nxdg_config=/c\n"), None);
    assert!(parse(&format!("{MARKER}\n")).is_some());
}

#[test]
fn only_an_absolute_path_named_jackin_is_a_discovered_binary() {
    for (line, expected) in [
        ("jackin_path=/opt/bin/jackin", Some("/opt/bin/jackin")),
        ("jackin_path=/opt/bin/other", None),
        ("jackin_path=/opt/bin/jackin-evil", None),
        ("jackin_path=jackin", None),
        ("jackin_path=alias jackin=x", None),
        ("jackin_path=", None),
    ] {
        let probe = parse(&format!("{line}\n{MARKER}\n")).expect("probe");
        assert_eq!(probe.jackin, expected.map(PathBuf::from), "{line}");
    }
}
