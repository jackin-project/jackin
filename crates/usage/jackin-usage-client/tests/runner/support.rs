// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use jackin_usage_client::{ClientConfig, Install, InstallSource};

pub(crate) const USAGE: &str = include_str!("../fixtures/usage.json");
pub(crate) const EMPTY: &str = include_str!("../fixtures/empty.json");
pub(crate) const REFRESH: &str = include_str!("../fixtures/refresh.json");
pub(crate) const DETAILS: &str = include_str!("../fixtures/details.json");

pub(crate) fn executable(dir: &Path, name: &str, mode: u32, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod script");
    path
}

pub(crate) fn jackin(dir: &Path, body: &str) -> PathBuf {
    executable(dir, "jackin", 0o755, body)
}

pub(crate) fn emit(dir: &Path, name: &str, document: &str, exit: i32) -> PathBuf {
    std::fs::write(dir.join(format!("{name}.json")), document).expect("write document");
    jackin(
        dir,
        &format!("cat \"{}/{name}.json\"\nexit {exit}", dir.display()),
    )
}

pub(crate) fn install(path: PathBuf) -> Install {
    Install {
        path,
        version: "0.0.0".to_owned(),
        commit: None,
        source: InstallSource::Override,
    }
}

pub(crate) fn config() -> ClientConfig {
    ClientConfig::default()
}

pub(crate) fn version_script(dir: &Path, stdout: &str) -> PathBuf {
    jackin(dir, &format!("printf '%s\\n' '{stdout}'"))
}

pub(crate) async fn process_gone(pid: i32) -> bool {
    let Some(pid) = rustix::process::Pid::from_raw(pid) else {
        return true;
    };
    for _ in 0..300 {
        if matches!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH)
        ) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    false
}
