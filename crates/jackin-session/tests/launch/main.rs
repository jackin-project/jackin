// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod adr008;
mod cancel;
mod cap_fs;
mod crash;
mod credentials;
mod delivery;
mod docker;
mod docker_fence;
mod docker_support;
mod events;
mod exists;
mod failure_text;
mod fence;
mod hooks;
mod hostile_git;
mod hostile_launch;
mod image_handoff;
mod instance_identity;
mod modes;
mod multi_instance;
mod omp_models;
mod ownership;
mod phases;
mod proofs;
mod provider;
mod recovery;
mod recreate;
mod static_files;
mod supervisor;
mod support;
mod upload_timeout;
mod workspace_fence;
mod worktree;

#[expect(dead_code, reason = "each test binary uses part of the shared tap")]
#[path = "../common/tap.rs"]
mod tap;

#[path = "../support/trap.rs"]
mod trap;
