// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::CredentialVariable;
use crate::ClientError;

#[test]
fn names_a_shell_variable_may_have_are_accepted() {
    for name in [
        "ANTHROPIC_API_KEY",
        "_token",
        "Key2",
        "MY_CUSTOM_KEY",
        "PATHS",
        "HOMEDIR",
        "LCX",
    ] {
        assert_eq!(CredentialVariable::parse(name).expect(name).as_str(), name);
    }
}

#[test]
fn names_that_are_not_variable_names_are_refused() {
    let too_long = "A".repeat(129);
    for name in ["", "1KEY", "A-B", "A B", "A=B", "ÄKEY", "A\0B", &too_long] {
        assert!(
            matches!(
                CredentialVariable::parse(name),
                Err(ClientError::InvalidCredentialVariable { .. })
            ),
            "{name:?}"
        );
    }
}

#[test]
fn variables_that_steer_the_child_are_refused_so_forwarding_cannot_change_how_it_loads_code_or_runs()
 {
    for name in [
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_FRAMEWORK_PATH",
        "BASH_ENV",
        "ENV",
        "PATH",
        "HOME",
        "SHELL",
        "IFS",
        "NODE_OPTIONS",
        "GODEBUG",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "PERL5OPT",
        "RUBYOPT",
        "XDG_CONFIG_HOME",
        "LC_ALL",
        "NO_COLOR",
    ] {
        assert!(
            matches!(
                CredentialVariable::parse(name),
                Err(ClientError::InvalidCredentialVariable { .. })
            ),
            "{name}"
        );
    }
}
