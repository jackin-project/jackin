// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fs;
use std::path::{Path, PathBuf};

fn find_git_dir(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(current) = dir {
        let dot_git = current.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        if dot_git.is_file()
            && let Ok(text) = fs::read_to_string(&dot_git)
            && let Some(raw) = text.strip_prefix("gitdir:")
        {
            let target = Path::new(raw.trim());
            return Some(if target.is_absolute() {
                target.to_path_buf()
            } else {
                current.join(target)
            });
        }
        dir = current.parent();
    }
    None
}

fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    let commondir = git_dir.join("commondir");
    if let Ok(text) = fs::read_to_string(commondir) {
        let rel = text.trim();
        if !rel.is_empty() {
            let path = Path::new(rel);
            return if path.is_absolute() {
                path.to_path_buf()
            } else {
                git_dir.join(path)
            };
        }
    }
    git_dir.to_path_buf()
}

fn read_packed_ref(common_dir: &Path, reference: &str) -> Option<String> {
    let text = fs::read_to_string(common_dir.join("packed-refs")).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
            continue;
        }
        if let Some((sha, name)) = line.split_once(' ')
            && name == reference
        {
            return Some(sha.to_owned());
        }
    }
    None
}

fn read_git_short_sha(manifest_dir: &Path) -> Option<String> {
    let git_dir = find_git_dir(manifest_dir)?;
    let head_path = git_dir.join("HEAD");
    if head_path.exists() {
        println!("cargo:rerun-if-changed={}", head_path.display());
    }
    let head = fs::read_to_string(&head_path).ok()?;
    let head = head.trim();
    let full = if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        let common_dir = resolve_common_dir(&git_dir);
        let packed_refs = common_dir.join("packed-refs");
        if packed_refs.exists() {
            println!("cargo:rerun-if-changed={}", packed_refs.display());
        }
        let ref_path = common_dir.join(reference);
        if ref_path.exists() {
            println!("cargo:rerun-if-changed={}", ref_path.display());
            fs::read_to_string(ref_path).ok()?.trim().to_owned()
        } else {
            if let Some(parent) = ref_path.parent()
                && parent.exists()
            {
                println!("cargo:rerun-if-changed={}", parent.display());
            }
            read_packed_ref(&common_dir, reference)?
        }
    } else {
        head.to_owned()
    };
    let short: String = full.chars().take(8).collect();
    (short.len() >= 7 && short.chars().all(|c| c.is_ascii_hexdigit())).then_some(short)
}

fn main() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let version = match read_git_short_sha(&manifest_dir) {
        Some(sha) => format!("{} ({sha})", env!("CARGO_PKG_VERSION")),
        None => env!("CARGO_PKG_VERSION").to_owned(),
    };
    println!("cargo:rustc-env=JACKIN_VERSION={version}");
}
