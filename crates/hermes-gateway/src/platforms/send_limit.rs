// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The time limit on each send that the gateway makes through an adapter.

use std::cell::Cell;
use std::future::Future;
use std::time::Duration;

use hermes_core::errors::GatewayError;
use tokio::time::{timeout, Instant};

use super::unconfirmed::unconfirmed_send;

/// Longer than any real send: 1,800 lines at IRC's 2 s pace, or 400 MB at 1 Mbit/s with no client limit.
pub(crate) const SEND_LIMIT: Duration = Duration::from_secs(60 * 60);

tokio::task_local! {
    /// When the current send's time began, or `None` during a wait that its platform asked for.
    static COUNTED_FROM: Cell<Option<Instant>>;
}

/// Return the start of the current send's time. Panics outside `limit_send`.
pub(crate) fn counted_from() -> Option<Instant> {
    COUNTED_FROM.with(Cell::get)
}

/// Run a send, and give up on it as possibly delivered once it has taken `SEND_LIMIT`.
///
/// Giving up drops `send`, and with it any lock that it holds.
pub(crate) async fn limit_send<F>(send: F) -> Result<(), GatewayError>
where
    F: Future<Output = Result<(), GatewayError>>,
{
    let limited = async move {
        tokio::pin!(send);
        loop {
            let spent = counted_from().map_or(Duration::ZERO, |from| from.elapsed());
            let left = SEND_LIMIT.saturating_sub(spent);
            if left.is_zero() {
                let reason = format!("the platform gave no answer within {SEND_LIMIT:?}");
                return Err(unconfirmed_send(&reason));
            }
            if let Ok(sent) = timeout(left, &mut send).await {
                return sent;
            }
        }
    };
    COUNTED_FROM
        .scope(Cell::new(Some(Instant::now())), limited)
        .await
}

/// Wait as long as the platform asks. The time of the current send starts again afterwards.
#[cfg(any(test, feature = "signal", feature = "telegram"))]
pub(crate) async fn platform_wait<W: Future>(wait: W) -> W::Output {
    // Adapters also wait outside a send, where there is no time to count.
    let count_from = |from| {
        let _ = COUNTED_FROM.try_with(|counted| counted.set(from));
    };
    count_from(None);
    let output = wait.await;
    count_from(Some(Instant::now()));
    output
}

#[cfg(test)]
mod tests {
    use hermes_core::errors::SendErrorKind;
    use tokio::time::sleep;

    use super::*;
    use crate::platforms::unconfirmed::may_have_arrived;

    const JUST_UNDER: Duration = Duration::from_secs(60 * 60 - 1);

    /// Run `send` under the limit on a paused clock. Return its result and the seconds it took.
    async fn run<F>(send: F) -> (Result<(), GatewayError>, u64)
    where
        F: Future<Output = Result<(), GatewayError>>,
    {
        let start = Instant::now();
        let sent = timeout(SEND_LIMIT * 10, limit_send(send)).await;
        (sent.expect("the send ends"), start.elapsed().as_secs())
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_send_that_outlasts_the_limit_is_given_up() {
        let slow = async {
            sleep(JUST_UNDER).await;
            Ok(())
        };
        run(slow).await.0.unwrap();
        let refused = async { Err(GatewayError::ConnectionFailed("refused".into())) };
        let error = run(refused).await.0.unwrap_err();
        assert_eq!(error.to_string(), "Connection failed: refused");

        let (sent, seconds) = run(std::future::pending()).await;
        let error = sent.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Send failed: the platform gave no answer within 3600s; the message may have been \
             delivered"
        );
        assert!(may_have_arrived(&error));
        assert_eq!(error.send_error_kind(), SendErrorKind::Unknown);
        assert_eq!(seconds, SEND_LIMIT.as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_that_the_platform_asks_for_is_not_counted() {
        let wait = SEND_LIMIT * 3;
        let answered_after = |time| async move {
            sleep(JUST_UNDER).await;
            platform_wait(sleep(wait)).await;
            sleep(time).await;
            Ok(())
        };
        run(answered_after(JUST_UNDER)).await.0.unwrap();

        let (sent, seconds) = run(answered_after(SEND_LIMIT * 2)).await;
        assert!(may_have_arrived(&sent.unwrap_err()));
        assert_eq!(seconds, (JUST_UNDER + wait + SEND_LIMIT).as_secs());
    }

    #[tokio::test]
    async fn a_wait_outside_a_send_returns_its_output() {
        assert_eq!(platform_wait(async { 7 }).await, 7);
    }
}
