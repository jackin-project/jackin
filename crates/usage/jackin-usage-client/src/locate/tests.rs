// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::parse_version;

#[test]
fn well_formed_version_lines_give_the_version_and_the_commit() {
    for (line, expected) in [
        ("jackin 1.0.0\n", ("1.0.0", None)),
        ("jackin 1.0.0", ("1.0.0", None)),
        ("jackin 9.9.9 (abcdef12)\n", ("9.9.9", Some("abcdef12"))),
        ("jackin 4.0.0 (0123456)\n", ("4.0.0", Some("0123456"))),
    ] {
        assert_eq!(
            parse_version(line),
            Some((expected.0.to_owned(), expected.1.map(str::to_owned))),
            "{line:?}"
        );
    }
}

#[test]
fn every_wrong_version_line_is_not_jackin() {
    for line in [
        "other 1.0.0\n",
        "jackin\n",
        "jackin \n",
        "jackin 1.0.0 (xyz1234)\n",
        "jackin 1.0.0 (abc12)\n",
        "jackin 1.0.0 (ABCDEF12)\n",
        "jackin 1.0.0 (abcdef123)\n",
        "jackin 1.0.0 extra\n",
        "jackin 1.0.0 (abcdef12) trailing\n",
        "jackin 1.0.0\nsecond line\n",
        "",
    ] {
        assert_eq!(parse_version(line), None, "{line:?}");
    }
}
