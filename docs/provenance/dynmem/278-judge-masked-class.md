# Provenance — why the stop-axis judge reported `class=none outcome=unreachable ms=7` (#278)

**Established by reading the tree and the operator's log, not by live calls.** #278 is not a question
about a service; it is a question about where a client returns. The answer below comes from the
shipped source and one captured production trace, and each row names which.

Trace: `kai-agentic-fleet` log, pid 1048906, build `0.2.3477`. Of 21 stop-axis calls, **3 answered and
18 reported `unreachable`, every one in about 7 ms** (e.g. `22:04:03.178Z jack-judge: site=stop-axis
class=none outcome=unreachable ms=7`, 12 ms after `done-check … answered=false`). The main model's TTFB
in the same window was 2382 ms. The operator's session did **not** end: the gate held and the turn kept
running.

| Behavior | Established by | Where |
|---|---|---|
| **The 7 ms return is not a network fact.** `CALLER_GRACE_MS` is 250 ms and the axis budget is seconds, so a reply that takes 7 ms cannot have waited on anything. No model request was made. | The trace above, against the constants. | `crates/jack-dynmem/src/thread_judge.rs` |
| **`class=none` is the signature of a masked class, not a distinct endpoint.** `EndpointClass::None` is the `Default`, so any wrapper that does not forward `endpoint_class()` reports `none` no matter what it wraps. | Source: `EndpointClass` is `#[derive(Default)]` and its doc names `None` "a fake, a wrapper, or no judge at all". | same file, `EndpointClass` |
| **Both transport arms wrap in the same counting adapter, and that adapter did not forward `endpoint_class`.** So every production judge line in the fleet was `class=none` — the real class was masked exactly where an operator reads it. | Source: `CountingTransport { inner: shared, .. }` built on both the library arm and the HTTP arm; its `JudgeTransport` impl overrode only `judge`. | `thread_judge.rs`, `SessionJudge::resolve` |
| **A `None` had no reason field.** `JudgeTransport::judge` returns `Option`, collapsing no-runtime, spawn failure, caller budget, refused connection, timeout, unparsed reply and unusable reply into one value; the line reported none of them. | Source: `fn judge(..) -> Option<BTreeMap<String, f64>>` and every `return None` in both transports. | `thread_judge.rs`, `judge_child.rs` |
| **The fastest of those causes sends nothing at all.** `NoTransport` returns `None` in microseconds and reports no class: with no `live-transport` feature, or a judge that resolved to the floor, the shape is exactly the reported one. | Source: `impl JudgeTransport for NoTransport` → `None`. | `thread_judge.rs`, `NoTransport` |
| **Other early returns are equally silent and equally instant**, and each is a different defect: admission refused, poisoned child lock, no provisioned child. | Source: the `return None` arms of `LibraryTransport::judge`. | `judge_child.rs` |
| **The held wording and the retry already existed.** `judge_unreachable_held_reason` says "Still working — this did not end the turn"; `JUDGE_RETRY_BACKOFF_MS` retries the unrefused case. So the operator's correction ("the session kept running") is consistent with shipped behaviour, and `JudgeUnreachable → Error` is not the live path. | Source, and the trace's `(held)` marker. | `crates/jack-core/src/verify.rs` |

**What changed.** Three things, each closing one row above. `endpoint_class`, `reply_was_unusable` and
a new `failure_reason()` are now forwarded by both wrappers on the path (`CountingTransport`,
`SharedTransport`), so a class can no longer be masked by a layer. `failure_reason`
is a new trait method with an honest `unknown` default, and both transports answer it with the branch
they actually took (`no_runtime`, `spawn_failed`, `caller_budget`, `no_answer`, `unusable_reply`;
`admission_refused`, `lock_poisoned`, `no_child`, `timeout`, `desync`, `child_error`), `NoTransport`
answering `no_transport`, and an answered call recording `answered` so a line after a recovery does
not still name the earlier failure. The judge line gained an optional trailing `reason=` token — last,
so the four existing fields keep their order, and absent when unset, so no line grows an empty field.

**Observed vs unobserved.** *Observed*: the trace's counts, latencies and class token; every source
fact in the table; that the held wording and the retry pre-date this change. *Unobserved*: **which of
the reasons actually produced the operator's 18 calls** — the trace predates the field, so the reason
tokens are the instrument that answers it on the next occurrence, not a finding about that one. Also
unobserved: whether `JudgeUnreachable → StopReason::Error` is reachable anywhere on `main`; this
change does not touch that path.

**What this fragment does NOT certify.** It does not prove the judge was down, and it does not prove
it was up. It shows that the log could not have said either way, and that the fastest causes never
send a request at all — so any reading that treats `outcome=unreachable` as a network fact about
`:8791` was reading a masked field.

## Where the same block was pasted twice

The reason-token work landed as duplicated source in two places, and both were only visible on a
compile. Recorded because each is the same shape — a block applied once more than it was written —
and because a green test run hid the second one.

| Symptom | Established by | Where |
|---|---|---|
| `E0428: REASON_ADMISSION_REFUSED is defined multiple times` (and the four after it). A second copy of the constants was pasted under the first, pinning `REASON_ANSWERED` back to `0` while the original still declared it. | The compiler, on the first push. | `crates/jack-dynmem/src/judge_child.rs` |
| `E0201: duplicate definitions of failure_reason`. Two identical `fn failure_reason` bodies sat in one `impl JudgeTransport for LiveTransport`, and neither the grep count of the file nor the passing suite revealed a second one — the file has five other `failure_reason` impls, so the count looked normal. | The compiler, on the second push. Counting lines is what misses it; `sort \| uniq -c` on the impl lines is what shows it. | `crates/jack-dynmem/src/thread_judge.rs` |

**Removing the duplicate exposed a real defect behind it**, which is why this is not only a
red-build story. With one `failure_reason` left, `E0425: cannot find value last_reason` appeared at
the two `last_reason.store(..)` sites inside the spawned judgement thread. The closure is `move`,
and only `last_unusable` was `Arc::clone`d into it before the spawn — so the writers inside the
thread referred to the outer field while the reader outside it did not. The duplicate function had
been *masking* that: it also read the field, so the error surface moved but the missing capture
stayed. The fix is `let last_reason = Arc::clone(&self.last_reason);` beside the existing clone.

**Observed vs unobserved.** *Observed*: every error above, at the file and line named, from the
compiler. *Unobserved until the build below*: that no further duplicate remains past the region
grepped by hand — only `cargo clippy --all-targets` over both crates settles that.

**The build then found a third thing the test run had not.** `enum NoAnswer` held a variant
`NoAnswerFromCall`, whose name repeats the enum's, so clippy's `enum_variant_names` fired under
`-D warnings` and the crate would not compile (`thread_judge.rs:774`). Renamed to `NoReply`; the
wire token stays `no_answer`, so no log line changes. This is why the earlier green test suites were
not enough on their own: `-D warnings` over `--all-targets` is a different bar from a test run, and
only it reached this.

**Observed vs unobserved, after the third build.** *Observed*: `CLIPPY-OK` or a fresh `error:` at a
named line, at one exact sha with a clean tree. *Still unobserved*: whether CI agrees — a local
`-D warnings` pass and CI's toolchain are not the same compiler version.

**The fourth build finding is not this issue's code at all, but it still stops this build.**
`--all-targets` compiles integration tests too, and `crates/jack-core/tests/empty_reply_686.rs` (last
touched by `9a16490ac`, Relates to #169 — neither of this branch's commits touches the file) holds
`ENV_LOCK` across two `.await` points:

```
error: this `MutexGuard` is held across an await point
   --> crates/jack-core/tests/empty_reply_686.rs:379:9
error: this `MutexGuard` is held across an await point
   --> crates/jack-core/tests/empty_reply_686.rs:453:9
```

The guard is **deliberately** held: the two env vars it protects must stay ours for the whole run,
not only the setup. The repo already answers this shape with an annotation in three places
(`agent.rs` ×3, `agents.rs`), each carrying that same one-line reason, so both tests got
`#[allow(clippy::await_holding_lock)]` with that comment rather than a restructure — moving the lock
into an async mutex would change what the test pins.

**A note on why this surfaced here and not in CI:** the two tests compile and pass, so neither the
test gates nor a lib-only clippy sees them. Only `--all-targets` reaches them.
