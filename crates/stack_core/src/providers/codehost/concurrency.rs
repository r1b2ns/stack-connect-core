//! Reading several things at once on the current task.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::task::Poll;

/// The outputs of `futures`, in their order, once every one is ready.
///
/// They run on the current task: the audit scope is a task-local, so a spawned
/// one would leave its requests out of the audit. Every pending future is
/// polled on each wake, which is fine for the few dozen requests of a screen.
pub(crate) async fn join_all<F: Future>(futures: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    enum Slot<F: Future> {
        Pending(Pin<Box<F>>),
        Ready(F::Output),
    }

    let mut slots: Vec<Slot<F>> = futures
        .into_iter()
        .map(|future| Slot::Pending(Box::pin(future)))
        .collect();
    poll_fn(|cx| {
        let mut is_pending = false;
        for slot in &mut slots {
            if let Slot::Pending(future) = slot {
                match future.as_mut().poll(cx) {
                    Poll::Ready(output) => *slot = Slot::Ready(output),
                    Poll::Pending => is_pending = true,
                }
            }
        }
        if is_pending {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    slots
        .into_iter()
        .filter_map(|slot| match slot {
            Slot::Ready(output) => Some(output),
            Slot::Pending(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use tokio::sync::Barrier;

    use super::*;

    /// Each future waits for the others: one at a time would never end.
    #[tokio::test]
    async fn outputs_keep_their_order_and_wait_together() {
        let barrier = Barrier::new(3);
        let outputs = join_all([30, 10, 20].map(|value| {
            let barrier = &barrier;
            async move {
                barrier.wait().await;
                value
            }
        }))
        .await;
        assert_eq!(outputs, [30, 10, 20]);
    }

    #[tokio::test]
    async fn nothing_to_wait_for_is_ready_at_once() {
        assert!(join_all(Vec::<std::future::Ready<u8>>::new())
            .await
            .is_empty());
    }
}
