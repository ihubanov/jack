//! #942: does the tool call running now belong to the round `ctrl+k` itself admitted?
//!
//! The stop holds dispatch until the operator's words are READ (#932) — but the round the key forces
//! exists precisely to answer the key with what was already in flight, and refusing its `Agent` call
//! left that round unable to hand anything on (gate959 measured it: `agent refused, stop in force`,
//! no row, no second helper). A round whose answer-stop snapshot still equals the live generation
//! began AFTER the last key, so the key admits it; older rounds do not.
//!
//! **Why not a `thread_local`.** The answer runs on a multi-threaded runtime, so its task migrates
//! to another worker thread at the first `await`. A thread-local flag is then (a) missing where it
//! is asked, (b) still set on the thread the task left, for whatever runs there next — a helper,
//! another turn — and (c) reset by the guard's `Drop` on a third thread. `task_local!` is scoped to
//! the TASK, which is the thing that migrates, so it is right at every point of the call.

tokio::task_local! {
    /// Set for exactly the duration of one admitted call, and only on the task running it.
    static KEYED_ROUND: bool;
}

/// Run `f` with the keyed-round flag set to `allow` for its whole life, across every `await`.
///
/// `allow` is false for a round that began before the key, so its calls are refused as they always
/// were. The scope ends when `f` does, however it ends, so nothing can leak into the next call.
pub async fn scoped<F: std::future::Future>(allow: bool, f: F) -> F::Output {
    KEYED_ROUND.scope(allow, f).await
}

/// Does the call running now belong to the round the key admitted?
///
/// `false` outside any scope, which is every call that goes through no round — the honest answer.
pub fn in_keyed_round() -> bool {
    KEYED_ROUND.try_with(|allow| *allow).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// #942 (review point 2, the LEAK): a task doing something else must not inherit the round.
    ///
    /// ONE worker thread, which makes this deterministic instead of a lucky interleaving. The
    /// admitted task enters the scope, spawns a neighbour from INSIDE it, and then waits; with a
    /// single thread the neighbour cannot run anywhere but the thread the flag was just set on —
    /// precisely where a thread-local hands it over. `task_local` gives it to the task instead.
    #[tokio::test(flavor = "current_thread")]
    async fn a_neighbour_task_does_not_inherit_the_round() {
        let inherited = Arc::new(AtomicBool::new(true));
        crate::keyed_round::scoped(true, {
            let inherited = inherited.clone();
            async move {
                assert!(
                    crate::keyed_round::in_keyed_round(),
                    "admitted to begin with"
                );
                let neighbour = tokio::spawn(async {
                    tokio::task::yield_now().await;
                    crate::keyed_round::in_keyed_round()
                });
                // Waiting here parks the admitted task ON that same thread, so the neighbour runs
                // beside the scope while the flag is still set.
                let saw = neighbour.await.expect("neighbour task");
                inherited.store(saw, Ordering::SeqCst);
                assert!(
                    crate::keyed_round::in_keyed_round(),
                    "the admitted task keeps its own round"
                );
            }
        })
        .await;
        assert!(
            !inherited.load(Ordering::SeqCst),
            "a neighbour task inherited the admitted round"
        );
    }

    /// #942 (review point 2, the MOVE): the flag survives the task changing thread.
    ///
    /// A task is rescheduled onto another worker at a suspension point, so a flag kept on the
    /// thread is gone where it is next asked and left behind where it is not. The noise tasks keep
    /// both workers busy so the moved task is stolen rather than resumed in place; the sleep parks
    /// it, which puts its wake-up through the queue instead of the current thread.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_flag_survives_the_task_changing_thread() {
        let _noise: Vec<_> = (0..8)
            .map(|_| {
                tokio::spawn(async {
                    for _ in 0..20_000 {
                        tokio::task::yield_now().await;
                    }
                })
            })
            .collect();

        let moved = tokio::spawn(async {
            let start = std::thread::current().id();
            crate::keyed_round::scoped(true, async move {
                assert!(
                    crate::keyed_round::in_keyed_round(),
                    "admitted to begin with"
                );
                let deadline = Instant::now() + Duration::from_secs(5);
                while std::thread::current().id() == start {
                    assert!(
                        Instant::now() < deadline,
                        "the task never moved to another worker, so the row proves nothing"
                    );
                    tokio::task::yield_now().await;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                assert!(
                    crate::keyed_round::in_keyed_round(),
                    "still admitted after the task moved to another thread"
                );
            })
            .await;
        });

        tokio::time::timeout(Duration::from_secs(20), moved)
            .await
            .expect("the moved task finished")
            .expect("the moved task did not panic");
    }

    /// #942: outside every scope the answer is a plain false, not a panic.
    #[test]
    fn outside_a_scope_the_answer_is_false() {
        assert!(!crate::keyed_round::in_keyed_round());
    }

    /// #942: the scope ends with the future, so a refused round does not admit the next call.
    #[tokio::test]
    async fn the_scope_ends_with_the_call() {
        crate::keyed_round::scoped(true, async {
            assert!(crate::keyed_round::in_keyed_round());
        })
        .await;
        assert!(!crate::keyed_round::in_keyed_round());
    }
}
