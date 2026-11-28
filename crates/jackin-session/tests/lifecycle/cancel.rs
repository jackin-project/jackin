// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use jackin_core::{Phase, SandboxName};
use jackin_openshell::{GatewayOp, PowerAction};
use jackin_session::LifecycleError;
use jackin_testkit::{Fault, Rig, TestResult, Trigger, guard_within};
use tokio_util::sync::CancellationToken;

const WITHIN: Duration = Duration::from_secs(20);

async fn power(
    rig: &Rig,
    name: &SandboxName,
    action: PowerAction,
    token: &CancellationToken,
    readable: bool,
) -> Result<(), LifecycleError> {
    let session = &rig.world.session;
    if readable {
        session.power(name, action, token).await.map(drop)
    } else {
        session.power_unreadable(name, action, token).await
    }
}

#[tokio::test]
async fn a_cancel_interrupts_a_hung_lookup_in_a_power_change_and_changes_nothing() -> TestResult {
    guard_within(WITHIN, async {
        for readable in [true, false] {
            let rig = Rig::new().await?;
            rig.launch(1).await?;
            let handle = rig.handle(1).await?;
            let name = handle.name();
            let hold = Trigger::Op(GatewayOp::Find);
            rig.gateway().inject(Fault::HoldAt {
                trigger: hold.clone(),
            });
            let token = CancellationToken::new();
            let stopping = power(&rig, &name, PowerAction::Stop, &token, readable);
            let driver = async {
                assert!(rig.gateway().until_held(&hold).await);
                token.cancel();
            };
            let (result, ()) = tokio::join!(stopping, driver);
            assert!(
                matches!(result, Err(LifecycleError::Cancelled)),
                "{readable}: {result:?}"
            );
            assert_eq!(handle.phase(), Phase::Ready, "{readable}");
            rig.gateway().release(&hold);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cancel_that_arrives_after_the_lookup_sends_no_power_request() -> TestResult {
    guard_within(WITHIN, async {
        for readable in [true, false] {
            let rig = Rig::new().await?;
            rig.launch(1).await?;
            let handle = rig.handle(1).await?;
            let name = handle.name();
            let token = CancellationToken::new();
            rig.gateway().inject(Fault::CancelAt {
                trigger: Trigger::Op(GatewayOp::Find),
                token: token.clone(),
            });
            let result = power(&rig, &name, PowerAction::Stop, &token, readable).await;
            assert!(
                matches!(result, Err(LifecycleError::Cancelled)),
                "{readable}: {result:?}"
            );
            assert_eq!(handle.phase(), Phase::Ready, "{readable}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cancel_while_the_power_request_is_pending_reports_an_unconfirmed_outcome() -> TestResult
{
    guard_within(WITHIN, async {
        for readable in [true, false] {
            let rig = Rig::new().await?;
            rig.launch(1).await?;
            let handle = rig.handle(1).await?;
            let name = handle.name();
            let hold = Trigger::Op(GatewayOp::Power);
            rig.gateway().inject(Fault::HoldAt {
                trigger: hold.clone(),
            });
            let token = CancellationToken::new();
            let stopping = power(&rig, &name, PowerAction::Stop, &token, readable);
            tokio::pin!(stopping);
            tokio::select! {
                held = rig.gateway().until_held(&hold) => {
                    assert!(held, "the power request never reached the gateway hold");
                }
                result = &mut stopping => {
                    return Err(format!("power returned before the gateway hold: {result:?}").into());
                }
            }
            token.cancel();
            let result = tokio::time::timeout(Duration::from_secs(5), stopping)
                .await
                .map_err(|_| "power still waiting after cancellation with the RPC pending")?;
            let Err(error) = result else {
                return Err("power succeeded with its gateway response pending".into());
            };
            let diagnostic = error.to_string();
            assert!(
                diagnostic.contains("cancelled")
                    && diagnostic.contains("unconfirmed")
                    && diagnostic.contains(name.as_str())
                    && diagnostic.contains(&Phase::Stopped.to_string()),
                "{readable}: {diagnostic}"
            );
            assert_eq!(handle.phase(), Phase::Ready, "{readable}");
            rig.gateway().release(&hold);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cancel_after_the_power_request_was_sent_leaves_the_sandbox_changing_not_unchanged()
-> TestResult {
    guard_within(WITHIN, async {
        for readable in [true, false] {
            let rig = Rig::new().await?;
            rig.launch(1).await?;
            let handle = rig.handle(1).await?;
            let name = handle.name();
            let session = &rig.world.session;
            session
                .power(&name, PowerAction::Stop, &CancellationToken::new())
                .await?;
            assert_eq!(handle.phase(), Phase::Stopped);

            let token = CancellationToken::new();
            rig.gateway().inject(Fault::CancelAt {
                trigger: Trigger::Op(GatewayOp::Power),
                token: token.clone(),
            });
            let result = power(&rig, &name, PowerAction::Start, &token, readable).await;
            assert!(
                matches!(&result, Err(LifecycleError::PowerCancelled { sandbox, wanted })
                    if *sandbox == name && *wanted == Phase::Ready),
                "{readable}: {result:?}"
            );
            assert_ne!(handle.phase(), Phase::Stopped, "{readable}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cancel_during_a_lookup_after_the_power_request_still_says_the_request_was_sent()
-> TestResult {
    guard_within(WITHIN, async {
        for readable in [true, false] {
            let rig = Rig::new().await?;
            rig.launch(1).await?;
            let handle = rig.handle(1).await?;
            let name = handle.name();
            rig.world
                .session
                .power(&name, PowerAction::Stop, &CancellationToken::new())
                .await?;
            let hold = Trigger::Op(GatewayOp::Find);
            for _ in 0..2 {
                rig.gateway().inject(Fault::HoldAt {
                    trigger: hold.clone(),
                });
            }
            let token = CancellationToken::new();
            let starting = power(&rig, &name, PowerAction::Start, &token, readable);
            let driver = async {
                assert!(rig.gateway().until_held(&hold).await);
                rig.gateway().release(&hold);
                assert!(rig.gateway().until_held(&hold).await);
                token.cancel();
            };
            let (result, ()) = tokio::join!(starting, driver);
            assert!(
                matches!(&result, Err(LifecycleError::PowerCancelled { sandbox, wanted })
                    if *sandbox == name && *wanted == Phase::Ready),
                "{readable}: {result:?}"
            );
            assert_ne!(handle.phase(), Phase::Stopped, "{readable}");
            rig.gateway().release(&hold);
        }
        Ok(())
    })
    .await
}
