// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsString;

use super::{ALLOWED_VARIABLES, Binary, Entry, Kind, distrust, spawn_inheriting, trusted_group};
use crate::CredentialVariable;

const ME: u32 = 501;
const OTHER: u32 = 502;
const ROOT: u32 = 0;
const STAFF: u32 = 20;
const ADMIN: u32 = 80;
const WHEEL: u32 = 0;

fn file(uid: u32, mode: u32) -> Entry {
    Entry {
        kind: Kind::File,
        uid,
        gid: STAFF,
        mode,
    }
}

fn directory(uid: u32, mode: u32) -> Entry {
    directory_of(uid, STAFF, mode)
}

fn directory_of(uid: u32, gid: u32, mode: u32) -> Entry {
    Entry {
        kind: Kind::Directory,
        uid,
        gid,
        mode,
    }
}

#[test]
fn files_owned_by_this_user_or_root_and_closed_to_writers_are_trusted() {
    for uid in [ME, ROOT] {
        assert_eq!(distrust(file(uid, 0o755), ME), None, "{uid}");
        assert_eq!(distrust(file(uid, 0o4755), ME), None, "{uid}");
    }
}

#[test]
fn a_file_owned_by_another_account_is_never_trusted() {
    for mode in [0o755, 0o700, 0o555] {
        assert_eq!(
            distrust(file(OTHER, mode), ME),
            Some("is owned by another account"),
            "{mode:o}"
        );
    }
}

#[test]
fn a_file_that_group_or_others_can_write_is_not_trusted_whoever_owns_it() {
    for uid in [ME, ROOT] {
        for mode in [0o775, 0o757, 0o777, 0o770] {
            assert_eq!(
                distrust(file(uid, mode), ME),
                Some("is writable by group or others"),
                "{uid} {mode:o}"
            );
        }
    }
}

#[test]
fn a_file_with_no_execute_bit_is_not_trusted() {
    assert_eq!(distrust(file(ME, 0o644), ME), Some("is not executable"));
}

#[test]
fn a_directory_owned_by_another_account_is_never_trusted_even_when_sticky() {
    for mode in [0o755, 0o1777, 0o775, 0o700] {
        assert_eq!(
            distrust(directory(OTHER, mode), ME),
            Some("is owned by another account"),
            "{mode:o}"
        );
    }
}

#[test]
fn a_group_writable_directory_is_trusted_only_for_a_trusted_group_or_when_sticky() {
    let refused = Some("is writable by a group other than admin or wheel");
    let admin_group = if cfg!(target_os = "macos") {
        None
    } else {
        refused
    };
    for uid in [ME, ROOT] {
        assert_eq!(
            distrust(directory_of(uid, STAFF, 0o775), ME),
            refused,
            "{uid}"
        );
        assert_eq!(
            distrust(directory_of(uid, ADMIN, 0o775), ME),
            admin_group,
            "{uid}"
        );
        assert_eq!(
            distrust(directory_of(uid, WHEEL, 0o775), ME),
            admin_group,
            "{uid}"
        );
        assert_eq!(
            distrust(directory_of(uid, STAFF, 0o1775), ME),
            None,
            "{uid}"
        );
        assert_eq!(
            distrust(directory_of(uid, ADMIN, 0o1775), ME),
            None,
            "{uid}"
        );
    }
    assert_eq!(distrust(directory_of(ME, 1000, 0o770), ME), refused);
}

#[test]
#[cfg(target_os = "macos")]
fn the_admin_and_wheel_groups_are_trusted_on_macos() {
    assert!(trusted_group(ADMIN) && trusted_group(WHEEL) && !trusted_group(STAFF));
}

#[test]
#[cfg(not(target_os = "macos"))]
fn no_group_is_trusted_off_macos() {
    assert!(!trusted_group(ADMIN) && !trusted_group(WHEEL) && !trusted_group(STAFF));
}

#[test]
fn a_world_writable_directory_is_trusted_only_when_sticky() {
    assert_eq!(distrust(directory(ROOT, 0o1777), ME), None);
    assert_eq!(distrust(directory(ME, 0o1777), ME), None);
    for uid in [ME, ROOT] {
        assert_eq!(
            distrust(directory(uid, 0o777), ME),
            Some("is writable by anyone"),
            "{uid}"
        );
        assert_eq!(
            distrust(directory(uid, 0o757), ME),
            Some("is writable by anyone"),
            "{uid}"
        );
    }
}

#[test]
fn closed_directories_of_this_user_and_root_are_trusted() {
    for uid in [ME, ROOT] {
        assert_eq!(distrust(directory(uid, 0o755), ME), None);
        assert_eq!(distrust(directory(uid, 0o700), ME), None);
    }
}

#[test]
fn a_symlink_needs_only_a_trusted_owner() {
    let link = |uid| Entry {
        kind: Kind::Symlink,
        uid,
        gid: STAFF,
        mode: 0o777,
    };
    assert_eq!(distrust(link(ME), ME), None);
    assert_eq!(distrust(link(ROOT), ME), None);
    assert_eq!(
        distrust(link(OTHER), ME),
        Some("is owned by another account")
    );
}

#[tokio::test]
async fn only_the_allowlisted_variables_of_the_caller_reach_the_child() {
    let inherited = ALLOWED_VARIABLES
        .iter()
        .map(|key| (OsString::from(key), OsString::from(format!("v-{key}"))))
        .chain([
            (
                OsString::from("JACKIN_SECRET_TOKEN"),
                OsString::from("leak"),
            ),
            (OsString::from("LC_ALL"), OsString::from("C")),
        ]);
    let program = Binary::check(std::path::Path::new("/usr/bin/env")).expect("env is trusted");
    let child = spawn_inheriting(&program, &[], &[], &[], inherited).expect("spawn");
    let output = child.wait_with_output().await.expect("output");
    let text = String::from_utf8_lossy(&output.stdout);
    for key in ALLOWED_VARIABLES {
        assert!(
            text.lines().any(|line| line == format!("{key}=v-{key}")),
            "{key}"
        );
    }
    assert!(text.lines().any(|line| line == "LC_ALL=C"));
    assert!(!text.contains("JACKIN_SECRET_TOKEN"));
}

#[tokio::test]
async fn a_forwarded_credential_variable_reaches_the_child_and_unlisted_ones_stay_out() {
    let inherited = [
        ("MY_CUSTOM_KEY", "forwarded-secret"),
        ("OTHER_CUSTOM_KEY", "must-not-leak"),
        ("ANTHROPIC_API_KEY", "default-secret"),
    ]
    .map(|(key, value)| (OsString::from(key), OsString::from(value)));
    let forward = [CredentialVariable::parse("MY_CUSTOM_KEY").expect("name")];
    let program = Binary::check(std::path::Path::new("/usr/bin/env")).expect("env is trusted");
    let child = spawn_inheriting(&program, &[], &[], &forward, inherited).expect("spawn");
    let output = child.wait_with_output().await.expect("output");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.lines()
            .any(|line| line == "MY_CUSTOM_KEY=forwarded-secret")
    );
    assert!(
        text.lines()
            .any(|line| line == "ANTHROPIC_API_KEY=default-secret")
    );
    assert!(!text.contains("OTHER_CUSTOM_KEY"));
    assert!(!text.contains("must-not-leak"));
}

#[tokio::test]
async fn xdg_runtime_dir_reaches_the_child_so_the_browser_socket_can_be_found() {
    let inherited = [(
        OsString::from("XDG_RUNTIME_DIR"),
        OsString::from("/run/user/7"),
    )];
    let program = Binary::check(std::path::Path::new("/usr/bin/env")).expect("env is trusted");
    let child = spawn_inheriting(&program, &[], &[], &[], inherited).expect("spawn");
    let output = child.wait_with_output().await.expect("output");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.lines()
            .any(|line| line == "XDG_RUNTIME_DIR=/run/user/7")
    );
}
