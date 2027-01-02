// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

pub mod extract;

pub fn is_valid_identity_segment(identity: &str) -> bool {
    !identity.is_empty()
        && identity.len() <= 128
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !identity.contains("..")
}

pub fn canonical_anthropic_org(identity: &str) -> Option<String> {
    let trimmed = identity.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.contains('@') {
        return None;
    }
    if let Ok(parsed) = uuid::Uuid::parse_str(trimmed.strip_prefix("org-").unwrap_or(trimmed)) {
        return Some(parsed.hyphenated().to_string());
    }
    let valid_org = trimmed.strip_prefix("org-").is_some_and(|suffix| {
        suffix
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
    }) && is_valid_identity_segment(trimmed);
    valid_org.then(|| trimmed.to_owned())
}
