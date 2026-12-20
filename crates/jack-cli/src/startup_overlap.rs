//! #696 item 1: the startup notices the first request does not read, taken off its path.
//!
//! The measured shape was a serial setup: 6.8 s median, 51 s worst, between launch and the first
//! model request. A large part of it is the SAGE tier notices — `startup_notice` builds the session
//! surface, whose own-node path is `sage_node::ensure` (attach, or START the node, up to 3 × 30 s),
//! and `review_notice` is a real round-trip to that node. None of it is on the request's path: the
//! request needs the provider, the tool set and the system prompt. A lifecycle line on the debug
//! sink is quite happy to arrive a second later.
//!
//! So this module is the one place that can move such a group to a thread and back. It is
//! deliberately value-carrying and side-effect-free: the caller passes the collection closure, gets
//! the same lines back in the same order, and decides where to write them. Switching it off leaves
//! the caller's own order byte-identical, which is what makes the switch safe to ship default-off.
//!
//! The bound is a JOIN, never a timeout. A notice that is slow must still be a notice, not a
//! silently dropped one; the wait lands where the value is consumed (the end of setup, not the
//! first request), so the slow tier is cheap up to the point it is actually read.

/// #428: one startup-step debug line — a START or an END with the elapsed milliseconds.
///
/// The interactive startup path is a serial chain of blocking calls (vitals, the SAGE surface,
/// MCP connects, the hunch smoke, the skills/agents catalogs, the vector-store open, the
/// reasoning window). Their cost was previously visible only as gaps between other subsystems'
/// lines. Emitting `phase=start` before a step and `phase=end elapsed_ms=…` after it makes every
/// step's wall time attributable from the `--debug` log alone. The `jack-startup-step: ` prefix
/// matches the existing `jack-startup: ` vocabulary and the `key=value` fields match the rest of
/// the debug log.
#[must_use]
pub(crate) fn step_line(step: &str, phase: &str, elapsed: Option<std::time::Duration>) -> String {
    let head = format!("jack-startup-step: step={step} phase={phase}");
    match elapsed {
        Some(d) => format!("{head} elapsed_ms={}", d.as_millis()),
        None => head,
    }
}

/// Emit [`step_line`] through the debug sink. A no-op without `--debug`.
pub(crate) fn log_step(step: &str, phase: &str, elapsed: Option<std::time::Duration>) {
    jack_provider::debug::log(&step_line(step, phase, elapsed));
}

/// A startup-notice collection that may be running on its own thread.
///
/// Constructed by [`DeferredNotices::start`]; the lines are taken back by [`Self::finish`]. While it
/// is alive with the switch off it holds the already-collected lines and no thread, so the caller
/// has one code path either way.
pub(crate) struct DeferredNotices {
    /// The collecting thread — `Some` only with the overlap on.
    handle: Option<std::thread::JoinHandle<Vec<String>>>,
    /// The lines, collected inline — populated only with the overlap off.
    inline: Vec<String>,
}

impl DeferredNotices {
    /// Start `collect` on a thread when `enabled`, or run it inline and hold the result.
    ///
    /// A thread that fails to spawn falls back to the inline run rather than losing the notices: a
    /// missing line is a worse outcome than a serial second, and the process is at capacity anyway.
    ///
    /// The closure sits in a shared cell rather than being moved straight into the spawn: `spawn`
    /// consumes it and hands nothing back on failure, so a plain move would leave the fallback with
    /// no closure to call (E0382). A `Mutex<Option<_>>` lets whichever side runs actually take it
    /// once — the thread on success, this frame on failure — and a poisoned lock is recovered the
    /// way `emit` recovers its own, because a notice must never take the session down.
    pub(crate) fn start(
        enabled: bool,
        collect: impl FnOnce() -> Vec<String> + Send + 'static,
    ) -> Self {
        if enabled {
            let cell = std::sync::Arc::new(std::sync::Mutex::new(Some(collect)));
            let thread_cell = std::sync::Arc::clone(&cell);
            let spawned = std::thread::Builder::new()
                .name("jack-startup-notices".to_string())
                .spawn(move || {
                    let collect = thread_cell
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .expect("the collector is stored until it is taken");
                    collect()
                });
            if let Ok(handle) = spawned {
                return Self {
                    handle: Some(handle),
                    inline: Vec::new(),
                };
            }
            // The spawn failed and nothing ran, so the closure is still in the cell.
            let collect = cell
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .expect("the collector is stored until it is taken");
            return Self {
                handle: None,
                inline: collect(),
            };
        }
        Self {
            handle: None,
            inline: collect(),
        }
    }

    /// Join (when it ran on a thread) and return every line, in the order it was collected.
    ///
    /// A panicking collector is fail-open: its thread's payload is dropped and the caller gets what
    /// it had, because a notice must never take a session down.
    pub(crate) fn finish(self) -> Vec<String> {
        match self.handle {
            Some(handle) => handle.join().unwrap_or_default(),
            None => self.inline,
        }
    }

    /// Hand the lines to `sink`, **without the caller waiting for them** when they are being
    /// collected on a thread.
    ///
    /// This is the delivery that actually saves the wait: joining before the first request would
    /// only overlap the rest of setup, which is tens of milliseconds, so the slow tier (a node
    /// start, a review-queue round-trip) would still land before the request. Instead the join moves
    /// onto a printer thread of its own, and the caller is already racing the model by the time the
    /// lines are written. The order among the lines is preserved because one thread drains the whole
    /// vector.
    ///
    /// Inline (the switch off) this is exactly the old loop: collect, then write, both before the
    /// caller continues.
    pub(crate) fn deliver(self, sink: impl Fn(String) + Send + 'static) {
        self.deliver_then(sink, || {});
    }

    /// [`Self::deliver`], plus `after` run on the SAME thread **after** the collection has joined.
    ///
    /// The collection is where a slow tier lands — `startup_notice` starts the node and
    /// `sage_node::reconcile_judge` (reached from the `judge_notice` line) is what records the judge
    /// verdict. A caller that wants to READ one of those results cannot do it before this returns,
    /// and cannot do it from its own thread either when the overlap is on: it would race the very
    /// pass that fills the value. This is that seam — the callback runs once the values are settled,
    /// on both the deferred and the inline path.
    pub(crate) fn deliver_then(
        self,
        sink: impl Fn(String) + Send + 'static,
        after: impl Fn() + Send + Sync + 'static,
    ) {
        if self.handle.is_none() {
            for line in self.inline {
                sink(line);
            }
            after();
            return;
        }
        // Held OUTSIDE the closure so a failed spawn can still run it. The sink's lines are
        // diagnostics and are allowed to be lost with the thread; the `after` read is the session's
        // own fact, and losing it silently is precisely the shape the caller exists to fix.
        let settle = std::sync::Arc::new(after);
        let in_thread = std::sync::Arc::clone(&settle);
        let spawned = std::thread::Builder::new()
            .name("jack-startup-notice-sink".to_string())
            .spawn(move || {
                for line in self.finish() {
                    sink(line);
                }
                in_thread();
            });
        if spawned.is_err() {
            // The collector thread is by then unjoined and may still be filling the slots, so this
            // read can lag it; that is strictly better than the total loss it replaces, and the
            // next turn's state sets the value again.
            settle();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Off: the closure runs inline, before `finish`, and its order is the caller's.
    #[test]
    fn disabled_runs_inline() {
        let notices = DeferredNotices::start(false, || vec!["a".to_string(), "b".to_string()]);
        assert!(notices.handle.is_none(), "off must not spawn a thread");
        assert_eq!(notices.finish(), vec!["a".to_string(), "b".to_string()]);
    }

    /// On: the same lines come back, in the same order, and they came from a thread.
    #[test]
    fn enabled_preserves_the_lines_and_order() {
        let notices =
            DeferredNotices::start(true, || vec!["first".to_string(), "second".to_string()]);
        assert!(notices.handle.is_some(), "on must run on its own thread");
        assert_eq!(
            notices.finish(),
            vec!["first".to_string(), "second".to_string()]
        );
    }

    /// The collection really overlaps the caller: a closure that waits for a flag the caller only
    /// sets after `start` returns cannot have run to completion before it returned.
    #[test]
    fn the_collection_overlaps_the_caller() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let notices = DeferredNotices::start(true, move || {
            rx.recv().expect("the caller must release the collector");
            vec!["released".to_string()]
        });
        // Still running: the collector is parked and nothing has been produced.
        tx.send(()).expect("release the collector");
        assert_eq!(notices.finish(), vec!["released".to_string()]);
    }

    /// A panicking collector fails open instead of panicking the join.
    #[test]
    fn a_panicking_collector_is_empty_not_fatal() {
        let notices = DeferredNotices::start(true, || panic!("collector failed"));
        assert!(notices.finish().is_empty());
    }

    /// #428: the start line carries step and phase only; the end line adds elapsed_ms.
    #[test]
    fn startup_step_lines_mark_the_start_and_end_of_a_step() {
        let start = step_line("hunch-smoke", "start", None);
        assert_eq!(start, "jack-startup-step: step=hunch-smoke phase=start");
        let end = step_line(
            "hunch-smoke",
            "end",
            Some(std::time::Duration::from_millis(19340)),
        );
        assert_eq!(
            end,
            "jack-startup-step: step=hunch-smoke phase=end elapsed_ms=19340"
        );
        // The two unlogged gaps from #428 are named steps, so a resume log can be grepped for them.
        // #428 follow-up: `composer-live`, `setup-tail`, `session-open`, `agent-build`,
        // `startup-settle`, `startup-notices` and the three `reasoning-window-*` sub-steps are the
        // lines that attribute the spans the original eight names could not.
        // #428 (store sub-steps): the three `reasoning-window-store-*` names split that last one
        // step — the vocabulary it opened — so a slow store open names the part that was slow.
        let one_ms = Some(std::time::Duration::from_millis(1));
        for step in [
            "hunch-smoke",
            "vector-store-open",
            "skills-catalog",
            "agents-catalog",
            "composer-live",
            "setup-tail",
            "session-open",
            "agent-build",
            "startup-settle",
            "startup-notices",
            "reasoning-window-gate",
            "reasoning-window-node",
            "reasoning-window-store",
            "reasoning-window-store-file-open",
            "reasoning-window-store-node-build",
            "reasoning-window-store-migrate",
        ] {
            let start_named = step_line(step, "start", None);
            assert!(start_named.contains(&format!("step={step}")));
            let end_named = step_line(step, "end", one_ms);
            let prefix = format!("jack-startup-step: step={step} phase=end elapsed_ms=");
            assert!(end_named.starts_with(&prefix));
        }
    }

    /// #798 item 3: `after` runs AFTER the lines, on BOTH paths. This is the whole point of the
    /// seam — the banner verdict is only correct if the read that derives it cannot beat the
    /// collection that produces it.
    #[test]
    fn the_then_half_runs_after_the_lines_on_both_paths() {
        for enabled in [false, true] {
            let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let (done_tx, done_rx) = std::sync::mpsc::channel::<Vec<String>>();
            let sink_order = std::sync::Arc::clone(&order);
            let after_order = std::sync::Arc::clone(&order);
            DeferredNotices::start(enabled, || vec!["notice".to_string()]).deliver_then(
                move |line| sink_order.lock().unwrap().push(line),
                move || {
                    after_order.lock().unwrap().push("after".to_string());
                    // Off, `deliver_then` is synchronous, so this fires before the receive below
                    // returns either; on, it fires from the printer thread after its join.
                    let _ = done_tx.send(after_order.lock().unwrap().clone());
                },
            );
            let observed = done_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("the then half runs on both paths");
            assert_eq!(
                observed,
                vec!["notice".to_string(), "after".to_string()],
                "enabled={enabled}: the verdict must be read after the pass"
            );
        }
    }
}
