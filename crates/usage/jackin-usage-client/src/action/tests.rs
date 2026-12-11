// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::{
    AccountId, ClientConfig, ClientError, Install, Label, LoginEnv, ProviderId, TerminalAction,
    terminal_script,
};

const JACKIN: &str = "/usr/bin/true";
const ACCOUNT: Uuid = Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
const ID: &str = "12345678-9abc-def0-1234-56789abcdef0";

fn install(path: &str) -> Install {
    Install::fixture(
        path,
        LoginEnv::Probed {
            xdg_config: None,
            xdg_cache: None,
        },
    )
}

fn tool_in(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("mkdir");
    let tool = dir.join("jackin");
    std::fs::copy("/bin/sh", &tool).expect("copy");
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    tool
}

fn account() -> AccountId {
    AccountId::new(ACCOUNT)
}

fn label(text: &str) -> Label {
    Label::parse(text).expect("label")
}

fn body_of(action: &TerminalAction) -> String {
    terminal_script(&install(JACKIN), &ClientConfig::default(), action)
        .expect("script")
        .body
}

fn golden(command: &str) -> String {
    format!("#!/bin/sh\n/bin/rm -f -- \"$0\"\nexec '{JACKIN}' {command}\n")
}

#[test]
fn every_action_has_its_golden_body() {
    let provider = ProviderId::parse("claude").expect("provider");
    let cases = [
        (
            TerminalAction::Connect { provider },
            "account usage connect -- 'claude'".to_owned(),
        ),
        (
            TerminalAction::Reconnect { account: account() },
            format!("account usage reconnect {ID}"),
        ),
        (
            TerminalAction::ReplaceKey { account: account() },
            format!("account usage replace-key {ID}"),
        ),
        (
            TerminalAction::Rename {
                account: account(),
                label: label("Work laptop"),
            },
            format!("account usage rename {ID} -- 'Work laptop'"),
        ),
        (
            TerminalAction::Remove { account: account() },
            format!("account usage rm {ID}"),
        ),
        (
            TerminalAction::Redeem {
                account: account(),
                reset: NonZeroU32::new(3).expect("non zero"),
            },
            format!("usage redeem {ID} 3"),
        ),
    ];
    for (action, command) in cases {
        assert_eq!(body_of(&action), golden(&command), "{action:?}");
    }
}

#[test]
fn the_display_command_is_the_exec_line_without_the_exec() {
    let script = terminal_script(
        &install(JACKIN),
        &ClientConfig::default(),
        &TerminalAction::Remove { account: account() },
    )
    .expect("script");
    assert_eq!(
        script.display_command,
        format!("'{JACKIN}' account usage rm {ID}")
    );
}

#[test]
fn file_names_are_unique_command_files_without_path_separators() {
    let action = TerminalAction::Remove { account: account() };
    let one = terminal_script(&install(JACKIN), &ClientConfig::default(), &action).expect("script");
    let two = terminal_script(&install(JACKIN), &ClientConfig::default(), &action).expect("script");
    assert_ne!(one.file_name, two.file_name);
    assert!(one.file_name.starts_with("jackin-usage-rm-"));
    assert!(one.file_name.ends_with(".command"));
    assert!(!one.file_name.contains('/'));
}

#[test]
fn single_quotes_in_the_label_and_the_path_are_escaped() {
    let rename = TerminalAction::Rename {
        account: account(),
        label: label("'; rm -rf ~ #"),
    };
    assert_eq!(
        body_of(&rename),
        golden(&format!("account usage rename {ID} -- ''\\''; rm -rf ~ #'"))
    );
    let root = tempfile::tempdir().expect("tempdir");
    let tool = tool_in(&root.path().join("it's here"));
    let script = terminal_script(
        &install(tool.to_str().expect("utf8")),
        &ClientConfig::default(),
        &TerminalAction::Remove { account: account() },
    )
    .expect("script");
    let quoted = tool.to_str().expect("utf8").replace('\'', "'\\''");
    assert!(
        script
            .body
            .contains(&format!("exec '{quoted}' account usage rm"))
    );
}

#[test]
fn unicode_labels_are_kept_verbatim_inside_the_quotes() {
    let rename = TerminalAction::Rename {
        account: account(),
        label: label("Café ☕ 東京"),
    };
    assert_eq!(
        body_of(&rename),
        golden(&format!("account usage rename {ID} -- 'Café ☕ 東京'"))
    );
}

#[test]
fn labels_with_control_characters_empty_or_too_long_are_rejected() {
    for text in [
        "a\nb",
        "a\rb",
        "tab\there",
        "esc\u{1b}[0m",
        "nul\0",
        "",
        "line\u{2028}separator",
        "paragraph\u{2029}separator",
        "bidi\u{202e}override",
        "isolate\u{2066}x",
        "isolate\u{2069}x",
        "embed\u{202a}x",
        "mark\u{200e}x",
        "mark\u{200f}x",
        "arabic\u{061c}x",
        "zero\u{200b}width",
        "bom\u{feff}x",
        "soft\u{00ad}hyphen",
        "word\u{2060}joiner",
        "c1\u{85}x",
        "c1\u{9b}x",
    ] {
        assert!(
            matches!(Label::parse(text), Err(ClientError::InvalidAction { .. })),
            "{text:?}"
        );
    }
    assert_eq!(
        Label::parse(&"é".repeat(80)).map(|label| label.as_str().chars().count()),
        Ok(80)
    );
    assert!(matches!(
        Label::parse(&"é".repeat(81)),
        Err(ClientError::InvalidAction { .. })
    ));
}

#[test]
fn the_emoji_joiner_and_variation_selector_are_accepted() {
    for text in [
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} family",
        "\u{1f468}\u{200d}\u{1f469}\u{fe0f}\u{200d}\u{1f467}",
        "\u{2764}\u{fe0f} heart",
    ] {
        assert_eq!(label(text).as_str(), text);
    }
}

#[test]
fn a_jackin_path_with_control_characters_is_refused() {
    let root = tempfile::tempdir().expect("tempdir");
    let tool = tool_in(&root.path().join("evil\n"));
    let result = terminal_script(
        &install(tool.to_str().expect("utf8")),
        &ClientConfig::default(),
        &TerminalAction::Remove { account: account() },
    );
    assert!(matches!(result, Err(ClientError::InvalidAction { .. })));
}

fn run(script: &Path, dir: &Path) -> std::process::ExitStatus {
    std::process::Command::new("/bin/sh")
        .arg(script)
        .current_dir(dir)
        .status()
        .expect("sh")
}

const HOSTILE: &str = "'; touch pwned #  \"$HOME\" `id` $(id) -rf";

fn rename_hostile(path: &str) -> crate::TerminalScript {
    terminal_script(
        &install(path),
        &ClientConfig::default(),
        &TerminalAction::Rename {
            account: account(),
            label: label(HOSTILE),
        },
    )
    .expect("script")
}

#[test]
fn the_shell_reads_a_hostile_label_as_one_argument() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = rename_hostile("/usr/bin/true");
    let exec = script.body.lines().nth(2).expect("exec line");
    let call = exec
        .strip_prefix("exec '/usr/bin/true'")
        .expect("exec of the install path");
    let record = dir.path().join("argv");
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!(
            "f() {{ for a in \"$@\"; do printf '[%s]\\n' \"$a\"; done; }}; f{call} > argv"
        ))
        .current_dir(dir.path())
        .status()
        .expect("sh");
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(&record).expect("argv"),
        format!("[account]\n[usage]\n[rename]\n[{ID}]\n[--]\n[{HOSTILE}]\n")
    );
    assert!(!dir.path().join("pwned").exists());
}

#[test]
fn the_script_runs_the_install_and_deletes_itself() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = rename_hostile("/usr/bin/true");
    let file = dir.path().join(&script.file_name);
    std::fs::write(&file, &script.body).expect("write");
    assert!(run(&file, dir.path()).success());
    assert!(!dir.path().join("pwned").exists());
    assert!(!file.exists());
}

fn remove() -> TerminalAction {
    TerminalAction::Remove { account: account() }
}

fn xdg_config(config: &str, cache: &str) -> ClientConfig {
    ClientConfig {
        xdg_config_home: Some(PathBuf::from(config)),
        xdg_cache_home: Some(PathBuf::from(cache)),
        ..ClientConfig::default()
    }
}

#[test]
fn the_script_and_the_display_command_carry_the_explicit_xdg_directories() {
    let script = terminal_script(&install(JACKIN), &xdg_config("/cfg", "/cache"), &remove())
        .expect("script");
    let command =
        format!("XDG_CONFIG_HOME='/cfg' XDG_CACHE_HOME='/cache' '{JACKIN}' account usage rm {ID}");
    assert_eq!(script.display_command, command);
    assert_eq!(
        script.body,
        format!(
            "#!/bin/sh\n/bin/rm -f -- \"$0\"\nXDG_CONFIG_HOME='/cfg' XDG_CACHE_HOME='/cache' exec '{JACKIN}' account usage rm {ID}\n"
        )
    );
}

#[test]
fn the_login_shell_directories_fill_what_the_config_leaves_out() {
    let install = Install::fixture(
        JACKIN,
        LoginEnv::Probed {
            xdg_config: Some(PathBuf::from("/login/config")),
            xdg_cache: Some(PathBuf::from("/login/cache")),
        },
    );
    let config = ClientConfig {
        xdg_cache_home: Some(PathBuf::from("/own/cache")),
        ..ClientConfig::default()
    };
    let script = terminal_script(&install, &config, &remove()).expect("script");
    assert!(
        script.display_command.starts_with(&format!(
            "XDG_CONFIG_HOME='/login/config' XDG_CACHE_HOME='/own/cache' '{JACKIN}' "
        )),
        "{}",
        script.display_command
    );
}

#[test]
fn the_shell_hands_the_quoted_xdg_directories_to_the_program() {
    let script = terminal_script(
        &install("/usr/bin/env"),
        &xdg_config("/it's/cfg $HOME", "/cache dir"),
        &remove(),
    )
    .expect("script");
    let line = script.body.lines().nth(2).expect("exec line");
    let (prefix, _) = line.split_once("exec ").expect("exec");
    let dir = tempfile::tempdir().expect("tempdir");
    let record = dir.path().join("env");
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("{prefix}exec /usr/bin/env"))
        .env_remove("XDG_CONFIG_HOME")
        .stdout(std::fs::File::create(&record).expect("record"))
        .status()
        .expect("sh");
    assert!(status.success());
    let text = std::fs::read_to_string(&record).expect("env output");
    assert!(
        text.lines()
            .any(|line| line == "XDG_CONFIG_HOME=/it's/cfg $HOME"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line == "XDG_CACHE_HOME=/cache dir"),
        "{text}"
    );
}

#[test]
fn a_relative_config_path_is_refused() {
    for config in [
        ClientConfig {
            binary_override: Some(PathBuf::from("jackin")),
            ..ClientConfig::default()
        },
        xdg_config("cfg", "/cache"),
        xdg_config("/cfg", "cache"),
    ] {
        assert!(matches!(
            terminal_script(&install(JACKIN), &config, &remove()),
            Err(ClientError::InvalidConfig { .. })
        ));
    }
}

#[test]
fn an_xdg_directory_with_control_characters_is_refused() {
    let result = terminal_script(&install(JACKIN), &xdg_config("/cfg\n", "/cache"), &remove());
    assert!(matches!(result, Err(ClientError::InvalidAction { .. })));
}

#[test]
fn an_install_that_stops_being_trusted_gets_no_script() {
    let root = tempfile::tempdir().expect("tempdir");
    let tool = tool_in(&root.path().join("bin"));
    let install = install(tool.to_str().expect("utf8"));
    terminal_script(&install, &ClientConfig::default(), &remove()).expect("trusted at first");
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o775)).expect("chmod");
    assert!(matches!(
        terminal_script(&install, &ClientConfig::default(), &remove()),
        Err(ClientError::NotExecutable { .. })
    ));
    std::fs::remove_file(&tool).expect("remove");
    assert!(matches!(
        terminal_script(&install, &ClientConfig::default(), &remove()),
        Err(ClientError::NotInstalled { .. })
    ));
}

#[test]
fn the_script_never_resolves_a_command_through_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hostile = dir.path().join("bin");
    std::fs::create_dir_all(&hostile).expect("mkdir");
    let marker = dir.path().join("hostile-ran");
    let rm = hostile.join("rm");
    std::fs::write(&rm, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("write");
    std::fs::set_permissions(&rm, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let script = rename_hostile("/usr/bin/true");
    let file = dir.path().join(&script.file_name);
    std::fs::write(&file, &script.body).expect("write");
    let status = std::process::Command::new("/bin/sh")
        .arg(&file)
        .current_dir(dir.path())
        .env("PATH", &hostile)
        .status()
        .expect("sh");
    assert!(status.success());
    assert!(!marker.exists());
    assert!(!file.exists());
}
