// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fmt::Display;
use std::time::Duration;

use unicode_general_category::{GeneralCategory, get_general_category};

const BLANK_GLYPHS: [char; 5] = ['\u{3164}', '\u{2800}', '\u{115f}', '\u{1160}', '\u{ffa0}'];

pub fn is_invisible_or_separator(c: char) -> bool {
    c.is_control()
        || c.is_whitespace()
        || BLANK_GLYPHS.contains(&c)
        || matches!(
            get_general_category(c),
            GeneralCategory::Format
                | GeneralCategory::LineSeparator
                | GeneralCategory::ParagraphSeparator
                | GeneralCategory::SpaceSeparator
        )
}

pub fn plain(value: impl Display) -> String {
    let text = value.to_string();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '"' | '\'' | '\\')
            || matches!(
                get_general_category(c),
                GeneralCategory::EnclosingMark
                    | GeneralCategory::NonspacingMark
                    | GeneralCategory::SpacingMark
            )
        {
            out.push(c);
        } else {
            out.extend(c.escape_debug());
        }
    }
    out
}

pub fn plain_list<T: Display>(items: &[T]) -> String {
    if items.is_empty() {
        return "none".to_owned();
    }
    items.iter().map(plain).collect::<Vec<_>>().join(", ")
}

pub fn plain_duration(duration: &Duration) -> String {
    format!("{duration:?}")
}
