// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use super::{classify, sanitise};
use crate::{ClientError, decode_details, decode_snapshot};

const USAGE: &[u8] = include_bytes!("../../tests/fixtures/usage.json");
const EMPTY: &[u8] = include_bytes!("../../tests/fixtures/empty.json");
const REFRESH: &[u8] = include_bytes!("../../tests/fixtures/refresh.json");
const DETAILS: &[u8] = include_bytes!("../../tests/fixtures/details.json");

fn exited(code: i32) -> ExitStatus {
    ExitStatus::from_raw(code << 8)
}

fn signalled(signal: i32) -> ExitStatus {
    ExitStatus::from_raw(signal)
}

#[test]
fn exit_zero_with_a_schema_three_document_returns_the_snapshot() {
    let snapshot = classify(exited(0), USAGE, b"", decode_snapshot).expect("snapshot");
    assert!(snapshot.has_usage);
    assert!(!snapshot.accounts.is_empty());
}

#[test]
fn exit_one_on_refresh_keeps_the_failure_summary() {
    let snapshot = classify(exited(1), REFRESH, b"", decode_snapshot).expect("snapshot");
    assert!(snapshot.summary.is_some());
}

#[test]
fn exit_four_with_a_document_means_nothing_fetched_yet() {
    let snapshot = classify(exited(4), EMPTY, b"", decode_snapshot).expect("snapshot");
    assert!(!snapshot.has_usage);
    assert!(snapshot.accounts.is_empty());
}

#[test]
fn details_decode_for_exit_zero_and_one() {
    for code in [0, 1] {
        let details = classify(exited(code), DETAILS, b"", decode_details).expect("details");
        assert!(!details.is_empty());
    }
}

#[test]
fn other_schema_versions_are_a_mismatch_for_every_exit_code() {
    let usage = String::from_utf8_lossy(USAGE);
    for (found, code) in [(2, 0), (4, 1), (4, 4), (2, 2), (5, 7)] {
        let document = usage.replacen("\"schema\": 3", &format!("\"schema\": {found}"), 1);
        assert_eq!(
            classify(exited(code), document.as_bytes(), b"", decode_snapshot).err(),
            Some(ClientError::SchemaMismatch { found, expected: 3 }),
            "exit {code}"
        );
    }
}

#[test]
fn exit_zero_with_truncated_output_is_an_invalid_document() {
    let result = classify(exited(0), &USAGE[..USAGE.len() / 2], b"", decode_snapshot);
    assert!(matches!(result, Err(ClientError::InvalidDocument { .. })));
}

#[test]
fn exit_two_is_rejected_with_the_stripped_stderr() {
    assert_eq!(
        classify(
            exited(2),
            b"",
            b"error: unknown usage provider\n",
            decode_snapshot
        )
        .err(),
        Some(ClientError::Rejected {
            stderr: "unknown usage provider".to_owned()
        })
    );
}

#[test]
fn exit_three_is_refused() {
    assert_eq!(
        classify(exited(3), b"", b"error: not allowed\n", decode_snapshot).err(),
        Some(ClientError::Refused {
            stderr: "not allowed".to_owned()
        })
    );
}

#[test]
fn exit_one_hundred_thirty_is_cancelled() {
    assert_eq!(
        classify(exited(130), b"", b"", decode_snapshot).err(),
        Some(ClientError::Cancelled)
    );
}

#[test]
fn other_exits_without_a_document_fail_with_the_code() {
    for code in [1, 4, 7] {
        assert_eq!(
            classify(exited(code), b"", b"error: boom\n", decode_snapshot).err(),
            Some(ClientError::Failed {
                code,
                stderr: "boom".to_owned()
            })
        );
    }
}

#[test]
fn a_program_killed_by_a_signal_fails_with_the_shell_style_code() {
    assert_eq!(
        classify(signalled(9), b"", b"", decode_snapshot).err(),
        Some(ClientError::Failed {
            code: 137,
            stderr: String::new()
        })
    );
    assert_eq!(
        classify(signalled(2), b"", b"", decode_snapshot).err(),
        Some(ClientError::Cancelled)
    );
}

#[test]
fn stderr_is_truncated_stripped_of_controls_and_prefix() {
    let mut raw = b"error: a\x1b[31mb\n\tc".to_vec();
    raw.extend(std::iter::repeat_n(b'x', 100_000));
    let clean = sanitise(&raw);
    assert!(clean.starts_with("a[31mb  c"), "{clean}");
    assert!(clean.len() <= 4096);
    assert!(!clean.chars().any(char::is_control));
}
