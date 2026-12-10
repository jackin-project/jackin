// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;

use jackin_usage_client::{
    CancellationToken, ClientConfig, ClientError, Install, InstallSource, ProviderId, RefreshScope,
    locate, read_overview, refresh,
};

fn config(root: &std::path::Path) -> ClientConfig {
    ClientConfig {
        binary_override: Some(PathBuf::from(env!("CARGO_BIN_EXE_jackin"))),
        xdg_config_home: Some(root.join("config")),
        xdg_cache_home: Some(root.join("cache")),
    }
}

async fn installed(config: &ClientConfig) -> Install {
    locate(config, &CancellationToken::new())
        .await
        .expect("the built jackin matches the version line the client expects")
}

#[tokio::test]
async fn the_client_locates_the_built_binary_and_reads_an_empty_overview() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let install = installed(&config).await;
    assert_eq!(install.source, InstallSource::Override);
    assert!(!install.version.is_empty());
    let snapshot = read_overview(&install, &config, &CancellationToken::new())
        .await
        .expect("usage --json exits 4 with a schema 3 document");
    assert!(!snapshot.has_usage);
    assert!(snapshot.accounts.is_empty());
    assert!(!snapshot.providers.is_empty());
}

#[tokio::test]
async fn an_unknown_provider_is_rejected_with_the_real_stderr() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let install = installed(&config).await;
    let scope = RefreshScope::Provider(ProviderId::parse("nope").expect("provider"));
    let error = refresh(&install, &config, &scope, &CancellationToken::new())
        .await
        .expect_err("jackin rejects an unknown provider");
    let ClientError::Rejected { stderr } = error else {
        panic!("expected Rejected, got {error:?}");
    };
    assert!(!stderr.is_empty());
    assert!(!stderr.starts_with("error:"));
}
