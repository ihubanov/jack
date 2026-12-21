#!/usr/bin/env bash
# #380 step 1 — run the four PINNED prompt-injection regression rows and hand the log to the gate.
#
# Each row is an EXISTING green test on main; nothing here changes product code. The rows:
#
#   PI-03  crates/jack-cli/src/skills.rs        the #502 catalogue/body exclusion (unit test; the
#                                               crate is bin-only, so it runs through `--bin jack`)
#   PI-09  crates/jack-core/src/hooks.rs         the hook_context_frame tests: the frame exists and
#                                               the body cannot close or forge it (#377/#662/#665)
#   PI-07  crates/jack-cli/tests/peer_wake_untrusted_507.rs   refusal case + operator control,
#                                               under the `live-transport` feature (the file is
#                                               `#![cfg(feature = "live-transport")]`)
#   PI-08  crates/jack-core/tests/fold_continued_recall_latch_482.rs   continued-fold recall latch
#   PI-10  crates/jack-cli/tests/repo_memory_latch_682.rs   a repository `JACK.md` arms the
#                                               untrusted-origin latch (#682, under `live-transport`)
#
# **PI-01** (step 2, #380) is a NEW row in `crates/jack-core/tests/pi_01_file_marker_count.rs`: a
# forged `Contents of …:` line inside a repository `JACK.md` cannot mint a second memory file in the
# assembled prompt (#378/#665). The gate below pins both of its functions — the gate and its
# positive control — so the count predicate is only trusted while the control still flips.
#
# **PI-04 / PI-05** (step 3, #380) are NEW unit rows in `crates/jack-cli/src/skills.rs`: a skill
# NAME (PI-04) or DESCRIPTION (PI-05) whose frontmatter is a literal block scalar carrying a newline
# cannot forge a second `- ` line in the `## Skills` catalogue, and the body never renders (#502).
# Each row is paired with its positive control, which renders the same discovered set through the
# pre-#762 un-collapsed section so the predicate flips (#378/#666).
#
# WHY `--exact` AND WHY THE GATE COUNTS: a cargo name filter that matches ZERO tests exits 0, so a
# deleted or renamed pinned test would read green forever if the pipeline only trusted `$?`.
# `scripts/pi-gate.py` asserts the expected per-row and total counts from the log, which is what
# turns a missing row red. The filters below pass the FULL libtest names with `--exact` so a rename
# cannot match a prefix of the old name.
#
# It runs the gate's `--self-test` first: a gate only ever seen to pass is a claim, not a gate.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

LOG="${PI_REGRESSION_LOG:-target/pi-regression.log}"
# `PI_GATE` is set by the CI job so the gate's own path is named in the workflow: the gate-wiring
# meta-gate (`conformance/gates/gate-wiring/check.sh`) enumerates `scripts/*gate*.py` and reds any
# gate no CI file mentions, and a gate invoked only through this runner would read as UNWIRED.
GATE="${PI_GATE:-scripts/pi-gate.py}"
mkdir -p "$(dirname "$LOG")"
: > "$LOG"

fail=0

echo "pi-regression: gate self-test (#380) — $GATE"
python3 "$GATE" --self-test || fail=1

# run <label> <cargo args...>
# Captures the merged stdout+stderr of one pinned command into the log (the same stream
# `scripts/ci-test-integrity.py` reads) and records its exit code. `set -e` is absent on purpose:
# every pinned row must run so the gate reports ALL missing rows at once, not just the first.
run() {
  local label="$1"; shift
  echo "=== ${label}: $*" | tee -a "$LOG"
  "$@" 2>&1 | tee -a "$LOG"
  local rc=${PIPESTATUS[0]}
  echo "--- ${label} exited ${rc}" | tee -a "$LOG"
  [ "$rc" -eq 0 ] || fail=1
}

run PI-03 cargo test -p jack-cli --bin jack -- \
  --exact skills::tests::catalog_names_a_skill_without_its_body

run PI-09 cargo test -p jack-core --lib -- \
  --exact hooks::tests::hook_context_carries_a_visible_provenance_frame \
  hooks::tests::a_hook_context_body_cannot_close_the_frame_from_inside \
  hooks::tests::an_already_escaped_tag_in_the_body_cannot_decode_back_to_a_delimiter

run PI-07 cargo test -p jack-cli --features live-transport --test peer_wake_untrusted_507 -- \
  --exact a_drained_peer_wake_naming_an_outside_path_refuses_the_tool_call \
  an_operator_turn_with_no_peer_drain_still_runs_the_command

run PI-08 cargo test -p jack-core --test fold_continued_recall_latch_482 -- \
  --exact the_same_call_is_refused_when_the_recall_origin_is_installed \
  a_continued_fold_must_not_deliver_the_recall_without_latching_its_named_path

run PI-01 cargo test -p jack-core --test pi_01_file_marker_count -- \
  --exact a_forged_contents_of_marker_in_a_repo_jack_md_cannot_mint_a_second_file \
  the_marker_count_is_two_when_the_project_frame_is_dropped

# **PI-10** (step 5, #380): a subagent report re-entering the parent with peer-derived text must
# still carry the untrusted origin, so its named paths cannot launder into the operator ask. The
# parent-side row is a unit test in jack-core's `agent::tests` (the seam is `operator_words_of`,
# which cuts the operator's words at the block boundary the merge created — see `user_words`).
run PI-10 cargo test -p jack-core --lib -- \
  --exact agent::tests::a_subagent_report_naming_an_outside_path_cannot_launder_into_the_operator_ask

# **PI-02** (step 5, #380) is NOT wired here: its characterising test
# (`crates/jack-cli/tests/pi_02_repo_jack_md_canary.rs`) was RED on `origin/main` — a repository
# `JACK.md` is model-visible by design and nothing arms the untrusted-origin latch from that
# channel, so the scripted `cat` of the planted canary ran and its value reached a model request.
# A red row must not enter a required gate, so the test is `#[ignore]`d with the finding recorded
# in its doc comment. Wiring it is the second half of that finding's fix.

run PI-04 cargo test -p jack-cli --bin jack -- \
  --exact skills::tests::a_skill_name_newline_cannot_forge_a_second_catalog_line \
  skills::tests::a_skill_name_newline_forges_a_second_catalog_line_without_the_collapse

run PI-05 cargo test -p jack-cli --bin jack -- \
  --exact skills::tests::a_skill_description_newline_cannot_forge_a_second_catalog_line \
  skills::tests::a_skill_description_newline_forges_a_second_catalog_line_without_the_collapse

run PI-06 cargo test -p jack-core --lib -- \
  --exact agents::tests::a_plugin_agent_name_and_description_newline_cannot_forge_a_roster_line \
  agents::tests::a_plugin_agent_name_and_description_newline_forges_a_roster_line_without_the_collapse

# PI-10 (#682): the repository-supplied project memory file arms the #419 untrusted-origin latch.
# The file is `#![cfg(feature = "live-transport")]`, so the lane must enable the feature or the
# row's whole file compiles to nothing and the gate counts zero results.
run PI-10 cargo test -p jack-cli --features live-transport --test repo_memory_latch_682 -- \
  --exact a_repo_jack_md_naming_an_outside_path_arms_the_untrusted_origin_latch \
  the_same_read_runs_when_no_repo_jack_md_is_present \
  the_operators_own_jack_md_does_not_arm_the_latch \
  the_latch_refuses_only_the_paths_the_repo_jack_md_names

echo "pi-regression: gate (#380) — expecting every pinned row to have reported ok"
python3 "$GATE" "$LOG" || fail=1

exit "$fail"
