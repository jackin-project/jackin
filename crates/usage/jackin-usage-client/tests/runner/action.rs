// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use jackin_usage_client::{
    AccountId, ClientError, Install, InstallSource, Label, ProviderId, TerminalAction,
    terminal_script,
};
use uuid::Uuid;

const ACCOUNT: Uuid = Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
const ID: &str = "12345678-9abc-def0-1234-56789abcdef0";

fn install(path: &str) -> Install {
    Install {
        path: PathBuf::from(path),
        version: "1.0.0".to_owned(),
        commit: None,
        source: InstallSource::KnownDir,
    }
}

fn account() -> AccountId {
    AccountId::new(ACCOUNT)
}

fn label(text: &str) -> Label {
    Label::parse(text).expect("label")
}

fn body_of(action: &TerminalAction) -> String {
    terminal_script(&install("/usr/local/bin/jackin"), action)
        .expect("script")
        .body
}

fn golden(command: &str) -> String {
    format!("#!/bin/sh\nrm -f -- \"$0\"\nexec '/usr/local/bin/jackin' {command}\n")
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
        &install("/usr/local/bin/jackin"),
        &TerminalAction::Remove { account: account() },
    )
    .expect("script");
    assert_eq!(
        script.display_command,
        format!("'/usr/local/bin/jackin' account usage rm {ID}")
    );
}

#[test]
fn file_names_are_unique_command_files_without_path_separators() {
    let action = TerminalAction::Remove { account: account() };
    let one = terminal_script(&install("/bin/jackin"), &action).expect("script");
    let two = terminal_script(&install("/bin/jackin"), &action).expect("script");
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
    let script = terminal_script(
        &install("/tmp/it's here/jackin"),
        &TerminalAction::Remove { account: account() },
    )
    .expect("script");
    assert!(
        script
            .body
            .contains("exec '/tmp/it'\\''s here/jackin' account usage rm")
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
    for text in ["a\nb", "a\rb", "tab\there", "esc\u{1b}[0m", "nul\0", ""] {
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
fn a_jackin_path_with_control_characters_is_refused() {
    let result = terminal_script(
        &install("/tmp/evil\n/jackin"),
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

#[test]
fn the_script_passes_a_hostile_label_to_jackin_as_one_argument_and_deletes_itself() {
    let dir = tempfile::tempdir().expect("tempdir");
    let record = dir.path().join("argv");
    let stub = dir.path().join("jackin");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]\\n' \"$a\"; done > '{}'\n",
            record.display()
        ),
    )
    .expect("stub");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let hostile = "'; touch pwned #  \"$HOME\" `id` $(id) -rf";
    let script = terminal_script(
        &Install {
            path: stub,
            version: "1.0.0".to_owned(),
            commit: None,
            source: InstallSource::Override,
        },
        &TerminalAction::Rename {
            account: account(),
            label: label(hostile),
        },
    )
    .expect("script");
    let file = dir.path().join(&script.file_name);
    std::fs::write(&file, &script.body).expect("write");
    assert!(run(&file, dir.path()).success());
    assert_eq!(
        std::fs::read_to_string(&record).expect("argv"),
        format!("[account]\n[usage]\n[rename]\n[{ID}]\n[--]\n[{hostile}]\n")
    );
    assert!(!dir.path().join("pwned").exists());
    assert!(!file.exists());
}
