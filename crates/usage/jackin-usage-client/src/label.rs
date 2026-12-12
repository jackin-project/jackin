// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use unicode_general_category::{GeneralCategory, get_general_category};

use crate::ClientError;

const MAX_LABEL_CHARS: usize = 80;
const ZERO_WIDTH_JOINER: char = '\u{200d}';
const BLANK_GLYPHS: [char; 5] = ['\u{3164}', '\u{2800}', '\u{115f}', '\u{1160}', '\u{ffa0}'];
const REPLACEMENT: char = '\u{fffd}';
const UNNAMED: &str = "(unnamed)";

fn invisible(c: char) -> bool {
    BLANK_GLYPHS.contains(&c)
        || (c != ZERO_WIDTH_JOINER
            && (c.is_control()
                || matches!(
                    get_general_category(c),
                    GeneralCategory::LineSeparator
                        | GeneralCategory::ParagraphSeparator
                        | GeneralCategory::Format
                )))
}

pub(crate) fn is_invisible_or_separator(c: char) -> bool {
    c == ZERO_WIDTH_JOINER
        || invisible(c)
        || c.is_whitespace()
        || matches!(get_general_category(c), GeneralCategory::SpaceSeparator)
}

fn combining(c: char) -> bool {
    matches!(c, '\u{034f}' | '\u{180b}'..='\u{180d}' | '\u{180f}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
        || matches!(
            get_general_category(c),
            GeneralCategory::NonspacingMark | GeneralCategory::EnclosingMark
        )
}

fn has_base(c: char) -> bool {
    !(c.is_whitespace() || invisible(c) || c == ZERO_WIDTH_JOINER || combining(c))
}

fn blank(text: &str) -> bool {
    !text.chars().any(has_base)
}

pub(crate) fn shown(text: &str) -> Option<String> {
    (!blank(text)).then(|| {
        text.chars()
            .map(|c| if invisible(c) { REPLACEMENT } else { c })
            .collect()
    })
}

pub(crate) fn display_label(text: &str) -> String {
    shown(text).unwrap_or_else(|| UNNAMED.to_owned())
}

fn invalid(detail: impl Into<String>) -> ClientError {
    ClientError::InvalidAction {
        detail: detail.into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Label(String);

impl Label {
    pub fn parse(text: &str) -> Result<Self, ClientError> {
        if blank(text) {
            Err(invalid("the label is empty or renders as blank"))
        } else if text.chars().any(invisible) {
            Err(invalid(
                "the label contains a control, line break or invisible formatting character",
            ))
        } else if text.chars().count() > MAX_LABEL_CHARS {
            Err(invalid(format!(
                "the label is longer than {MAX_LABEL_CHARS} characters"
            )))
        } else {
            Ok(Self(text.to_owned()))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
