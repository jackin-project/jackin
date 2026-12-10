// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::{Entry, Kind, distrust};

const ME: u32 = 501;
const OTHER: u32 = 502;
const ROOT: u32 = 0;

fn file(uid: u32, mode: u32) -> Entry {
    Entry {
        kind: Kind::File,
        uid,
        mode,
    }
}

fn directory(uid: u32, mode: u32) -> Entry {
    Entry {
        kind: Kind::Directory,
        uid,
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
fn a_group_writable_directory_is_trusted_only_when_this_user_owns_it_or_it_is_sticky() {
    assert_eq!(distrust(directory(ME, 0o775), ME), None);
    assert_eq!(distrust(directory(ROOT, 0o1775), ME), None);
    assert_eq!(
        distrust(directory(ROOT, 0o775), ME),
        Some("is writable by a group and not owned by this user")
    );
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
        mode: 0o777,
    };
    assert_eq!(distrust(link(ME), ME), None);
    assert_eq!(distrust(link(ROOT), ME), None);
    assert_eq!(
        distrust(link(OTHER), ME),
        Some("is owned by another account")
    );
}
