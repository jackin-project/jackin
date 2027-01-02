// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_usage::onboarding::RefreshPath;

use super::browser_label;

#[test]
fn browser_progress_names_only_the_paths_in_use() {
    let label = |count, paths: &[RefreshPath]| {
        browser_label(count, &paths.iter().copied().collect::<BTreeSet<_>>())
    };
    assert_eq!(
        label(2, &[RefreshPath::Extension]),
        "Browser capture · waiting on extension (2 accounts)"
    );
    assert_eq!(
        label(1, &[RefreshPath::Profile]),
        "Browser capture · isolated profile (1 account)"
    );
    assert_eq!(
        label(1, &[RefreshPath::AdminApi]),
        "Browser capture · Admin API (1 account)"
    );
    assert_eq!(
        label(
            3,
            &[
                RefreshPath::Extension,
                RefreshPath::Profile,
                RefreshPath::AdminApi
            ]
        ),
        "Browser capture · Admin API + isolated profile + extension (3 accounts)"
    );
}
