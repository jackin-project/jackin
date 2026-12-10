// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_client::{
    CancellationToken, ClientConfig, Environment, InstallSource, locate_in, read_overview,
};

use crate::support::{USAGE, executable, jackin, version_script};

#[tokio::test]
async fn the_login_shell_runs_once_and_its_xdg_values_reach_later_children() {
    let root = tempfile::tempdir().expect("tempdir");
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("mkdir");
    let found = version_script(&bin, "jackin 7.0.0 (89abcdef)");
    let runs = root.path().join("runs");
    let shell = executable(
        root.path(),
        "shell",
        0o755,
        &format!(
            "echo run >> '{}'\necho 'alias jackin=x'\necho '/rc/banner/not-jackin'\necho 'jackin_path={}'\necho 'xdg_config=/login/config'\necho 'xdg_cache=/login/cache'",
            runs.display(),
            found.display()
        ),
    );
    let environment = Environment {
        known_dirs: Vec::new(),
        path_dirs: Vec::new(),
        login_shell: Some(shell),
    };
    let cancel = CancellationToken::new();
    let first = locate_in(&environment, &ClientConfig::default(), &cancel)
        .await
        .expect("install");
    assert_eq!(first.path, found);
    assert_eq!(first.version, "7.0.0");
    assert_eq!(first.source, InstallSource::LoginShell);
    let second = locate_in(&environment, &ClientConfig::default(), &cancel)
        .await
        .expect("install");
    assert_eq!(second, first);
    assert_eq!(
        std::fs::read_to_string(&runs)
            .expect("runs")
            .lines()
            .count(),
        1
    );

    let recorder = jackin(
        root.path(),
        &format!(
            "printf '%s|%s\\n' \"$XDG_CONFIG_HOME\" \"$XDG_CACHE_HOME\" > '{}/env'\ncat '{}/usage.json'",
            root.path().display(),
            root.path().display()
        ),
    );
    std::fs::write(root.path().join("usage.json"), USAGE).expect("document");
    let mut install = first;
    install.path = recorder;
    read_overview(&install, &ClientConfig::default(), &cancel)
        .await
        .expect("snapshot");
    assert_eq!(
        std::fs::read_to_string(root.path().join("env")).expect("env"),
        "/login/config|/login/cache\n"
    );
    let explicit = ClientConfig {
        binary_override: None,
        xdg_config_home: Some("/explicit".into()),
        xdg_cache_home: None,
    };
    read_overview(&install, &explicit, &cancel)
        .await
        .expect("snapshot");
    assert_eq!(
        std::fs::read_to_string(root.path().join("env")).expect("env"),
        "/explicit|/login/cache\n"
    );
}
