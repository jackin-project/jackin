// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

#![cfg(test)]

mod contract;
mod locate;
mod login_shell;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

fn jackin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_jackin"))
}

fn subdir(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn link_to(dir: &Path, target: &Path) -> PathBuf {
    let path = dir.join("jackin");
    symlink(target, &path).expect("symlink");
    path
}

fn link_jackin(dir: &Path) -> PathBuf {
    link_to(dir, &jackin())
}

fn copy_jackin(dir: &Path, mode: u32) -> PathBuf {
    let path = dir.join("jackin");
    std::fs::copy(jackin(), &path).expect("copy");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    path
}
