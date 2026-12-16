# Provenance — session — a turn result shorter than the history it began from records without panicking

**Jack's own design, established from Jack's own code and the reported panic.** The reference
source is not consulted.

**The observation.** A long session (history index 4104) died at the turn-end recorder with
`min > max. min = 4105, max = 2` from `usize::clamp(start + 1, result.messages.len())`. A
bookkeeping mismatch killed the process outright.

**Why the result can be shorter.** The turn loop does not promise that `result.messages` is a
superset of the history it was given. Two recovery paths deliberately REPLACE the running list
with a small one — `empty_recover_reseed` (`agent.rs`) rebuilds the transcript as the original
task plus one note — so a session with `start = 4104` hands the recorder a two-message result.

**The fix.** `turn_record_from(lower, high_water, result_len, skip)` computes the recording start
without `clamp`'s panic: when the result is shorter than the turn's opening index it is not a
suffix of the history, so recording starts at the result's own head (`skip`, one message, on a
user turn — its prompt was already written by `record_prompt`; zero on an autonomous turn, #306
S1). Otherwise the observer's high-water mark is clamped to `[lower, result_len]` exactly as
before. The non-stream replay slice uses the same function, so it cannot panic either. The
mismatch is logged at debug; the recording itself moved into `record_turn_messages`, where a
write failure surfaces through the notice sink instead of escaping (#746).

**The test.** `a_short_turn_result_is_recorded_once_and_never_panics` drives the shipped recorder
against a real `SessionStore` with a two-message reseed at `start = 4104`: it witnesses that the
old expression panics, then asserts the transcript carries the prompt plus the turn's assistant
message exactly once (user and autonomous arms), and that a normal long result still resumes at
the high-water mark.
