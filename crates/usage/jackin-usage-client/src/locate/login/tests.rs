// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;

use super::{MARKER, parse};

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
