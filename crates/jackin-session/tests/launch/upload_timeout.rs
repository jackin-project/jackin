// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;
use std::time::Duration;

use jackin_core::{HostPath, sandbox_layout};
use jackin_openshell::{GatewayError, GatewayOp};
use jackin_session::{LaunchError, LaunchEvent, LaunchLimits, LaunchStep, SkipReason, StepResult};
use jackin_testkit::{Fault, Rig, Trigger};
use tokio_util::sync::CancellationToken;

use super::support::{
    TestResult, builder, failure, has_file, launch_id, limits, ready, under_project, unreachable,
    write,
};

fn upload_limit(seconds: u64) -> LaunchLimits {
    LaunchLimits {
        upload: Duration::from_secs(seconds),
        ..limits(30, 20)
    }
}

async fn with_limit(seconds: u64) -> Result<Rig, Box<dyn std::error::Error>> {
    builder().await?.limits(upload_limit(seconds)).build().await
}

fn ready_outcome(
    result: Result<jackin_session::LaunchOutcome, jackin_session::LaunchFailure>,
) -> TestResult {
    match result {
        Ok(jackin_session::LaunchOutcome::Ready(_)) => Ok(()),
        other => Err(format!("expected a ready launch, got {other:?}").into()),
    }
}

#[tokio::test]
async fn an_upload_that_exceeds_its_limit_fails_with_a_typed_timeout_and_a_retry_converges()
-> TestResult {
    jackin_testkit::guard_within(Duration::from_secs(20), async {
        let rig = with_limit(600).await?;
        let held = Trigger::Op(GatewayOp::UploadTree);
        rig.gateway().inject(Fault::HoldAt {
            trigger: held.clone(),
        });
        let (done, wait) = tokio::sync::oneshot::channel();
        let peer = async {
            assert!(
                rig.gateway().until_held(&held).await,
                "the upload was not held"
            );
            rig.world.clock.advance(Duration::from_secs(601));
            wait.await?;
            rig.gateway().release(&held);
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let launch = async {
            let result = rig.launch_with(1, CancellationToken::new()).await;
            done.send(()).unwrap_or_default();
            result
        };
        let (failed, peer) = tokio::join!(launch, peer);
        peer?;
        let failed = failed?.err().ok_or("the held upload finished")?;
        assert_eq!(failed.step, LaunchStep::Upload);
        assert!(
            matches!(
                *failed.error,
                LaunchError::Gateway(GatewayError::Timeout {
                    op: GatewayOp::UploadTree,
                    after, .. }) if after == Duration::from_secs(600)
            ),
            "{:?}",
            failed.error
        );
        let handle = rig.handle(1).await?;
        assert!(
            handle
                .file(&sandbox_layout::uploaded_marker(&launch_id(1)))
                .is_none()
        );
        let staging = std::fs::read_dir(rig.world.cache_dir().as_path())?
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .count();
        assert_eq!(staging, 0);

        let roomy = rig.session_with(limits(30, 20));
        ready_outcome(
            rig.run_on(&roomy, rig.request(1)?, CancellationToken::new())
                .await?
                .result,
        )?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn time_spent_waiting_for_the_upload_lock_is_not_charged_to_the_upload_limit() -> TestResult {
    let rig = builder().await?.build().await?;
    let marker = sandbox_layout::uploaded_marker(&launch_id(1));
    rig.gateway().inject(Fault::FailAt {
        trigger: Trigger::Write(marker.clone()),
        error: unreachable(),
    });
    assert_eq!(
        failure(rig.launch_observed(1).await?)?.step,
        LaunchStep::Upload
    );
    let handle = rig.handle(1).await?;
    assert!(under_project(&handle));
    assert!(!has_file(&handle, &marker));
    let sandbox = handle.name().clone();
    jackin_testkit::guard_within(Duration::from_secs(30), async {
        rig.world.fs.create_dir_all(rig.world.cache_dir()).await?;
        let lock = HostPath::resolve(
            Path::new(&format!("upload-{}.lock", launch_id(1))),
            rig.world.cache_dir(),
        )?;
        let held = rig.world.fs.lock(&lock).await?;
        let polls = || {
            rig.world
                .clock
                .slept()
                .iter()
                .filter(|duration| **duration == Duration::from_millis(100))
                .count()
        };
        let before = polls();
        let peer = async {
            while polls() <= before {
                tokio::task::yield_now().await;
            }
            rig.world.clock.advance(Duration::from_secs(4));
            tokio::task::yield_now().await;
            write(&rig, &sandbox, &marker, "").await?;
            drop(held);
            TestResult::Ok(())
        };
        let session = rig.session_with(upload_limit(3));
        let (outcome, peer) = tokio::join!(
            rig.run_on(&session, rig.request(1)?, CancellationToken::new()),
            peer
        );
        peer?;
        let outcome = outcome?;
        assert!(
            outcome.events.iter().any(|event| matches!(
                event,
                LaunchEvent::StepFinished {
                    step: LaunchStep::Upload,
                    result: StepResult::Skipped(SkipReason::AlreadyUploaded),
                }
            )),
            "{:?}",
            outcome.result
        );
        ready(outcome)?;
        Ok(())
    })
    .await
}
