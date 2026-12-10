// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{MARKER, parse, probe};
use crate::locate::{Environment, LoginEnv};

fn stub_shell(dir: &Path, body: &str) -> Environment {
    let path = dir.join("login-shell");
    std::fs::write(
        &path,
        format!("#!/bin/sh\necho run >> '{}/runs'\n{body}\n", dir.display()),
    )
    .expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    Environment {
        login_shell: Some(path),
        ..Environment::default()
    }
}

fn runs(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("runs")).map_or(0, |text| text.lines().count())
}

#[tokio::test]
async fn a_success_is_remembered_for_good_and_a_failure_is_not() {
    let dir = tempfile::tempdir().expect("tempdir");
    let environment = stub_shell(dir.path(), "echo 'xdg_config=/c'\necho jackin_probe=end");
    let cancel = CancellationToken::new();
    let start = Instant::now();
    let first = probe(&environment, &cancel, start).await.expect("probe");
    assert_eq!(
        first.login,
        LoginEnv::Probed {
            xdg_config: Some(PathBuf::from("/c")),
            xdg_cache: None,
        }
    );
    let much_later = start + Duration::from_hours(24);
    assert_eq!(
        probe(&environment, &cancel, much_later)
            .await
            .expect("probe"),
        first
    );
    assert_eq!(runs(dir.path()), 1);
    let failing = tempfile::tempdir().expect("tempdir");
    let environment = stub_shell(failing.path(), "exit 1");
    for _ in 0..2 {
        probe(&environment, &cancel, start).await.expect("probe");
    }
    assert_eq!(runs(failing.path()), 2);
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
