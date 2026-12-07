// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct GitHead {
    common_dir: PathBuf,
    full_sha: String,
    short_sha: String,
}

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
    let mut matched: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(peeled) = line.strip_prefix('^') {
            if matched.is_some() {
                return Some(peeled.to_owned());
            }
            continue;
        }
        if matched.is_some() {
            return matched;
        }
        if let Some((sha, name)) = line.split_once(' ')
            && name == reference
        {
            matched = Some(sha.to_owned());
        }
    }
    matched
}

fn emit_rerun_nearest_existing(path: &Path, stop_at: &Path) {
    for candidate in path.ancestors() {
        if candidate.exists() {
            println!("cargo:rerun-if-changed={}", candidate.display());
            break;
        }
        if candidate == stop_at {
            break;
        }
    }
}

fn read_git_head(manifest_dir: &Path) -> Option<GitHead> {
    let git_dir = find_git_dir(manifest_dir)?;
    let head_path = git_dir.join("HEAD");
    emit_rerun_nearest_existing(&head_path, &git_dir);
    let common_dir = resolve_common_dir(&git_dir);
    let packed_refs = common_dir.join("packed-refs");
    if packed_refs.exists() {
        println!("cargo:rerun-if-changed={}", packed_refs.display());
    }
    emit_rerun_nearest_existing(&common_dir.join("refs/tags"), &common_dir);
    let head = fs::read_to_string(&head_path).ok()?;
    let head = head.trim();
    let full_sha = if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        let ref_path = common_dir.join(reference);
        emit_rerun_nearest_existing(&ref_path, &common_dir);
        if ref_path.exists() {
            fs::read_to_string(ref_path).ok()?.trim().to_owned()
        } else {
            read_packed_ref(&common_dir, reference)?
        }
    } else {
        head.to_owned()
    };
    let short_sha: String = full_sha.chars().take(8).collect();
    (short_sha.len() >= 7 && short_sha.chars().all(|c| c.is_ascii_hexdigit())).then_some(GitHead {
        common_dir,
        full_sha,
        short_sha,
    })
}

fn is_exact_release_tag(common_dir: &Path, full_sha: &str, pkg_version: &str) -> bool {
    let tag_ref = format!("refs/tags/v{pkg_version}");
    let loose = common_dir.join(&tag_ref);
    if loose.exists() {
        println!("cargo:rerun-if-changed={}", loose.display());
        if let Ok(raw) = fs::read_to_string(&loose)
            && raw.trim() == full_sha
        {
            return true;
        }
        let target = format!("{tag_ref}^{{commit}}");
        if let Ok(child) = Command::new("git")
            .arg("--git-dir")
            .arg(common_dir)
            .args(["rev-parse", "--verify", "-q", &target])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            && let Ok(output) = child.wait_with_output()
            && output.status.success()
        {
            return String::from_utf8_lossy(&output.stdout).trim() == full_sha;
        }
        return false;
    }
    read_packed_ref(common_dir, &tag_ref).is_some_and(|sha| sha == full_sha)
}

fn main() {
    let pkg_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| {
        option_env!("CARGO_PKG_VERSION")
            .unwrap_or("0.0.0")
            .to_owned()
    });
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map_or_else(
        || PathBuf::from(option_env!("CARGO_MANIFEST_DIR").unwrap_or(".")),
        PathBuf::from,
    );
    let version = match read_git_head(&manifest_dir) {
        Some(head) if is_exact_release_tag(&head.common_dir, &head.full_sha, &pkg_version) => {
            format!("{pkg_version} ({})", head.short_sha)
        }
        Some(head) => format!("{pkg_version}-dev ({})", head.short_sha),
        None => pkg_version,
    };
    println!("cargo:rustc-env=JACKIN_VERSION={version}");
}
