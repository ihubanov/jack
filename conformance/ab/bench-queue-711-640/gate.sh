#!/usr/bin/env bash
# CI gate for the #711 / #640 bench queue.
#
# This gate validates the QUEUE. It does NOT run an arm and it does NOT produce a result: an arm
# needs a built binary, a model endpoint and (for #640) a debug sink, none of which exist in CI.
# A green run here means "the queue still defines, renders and scores what it claims to" — never
# "the switch helps". The closing line says so on purpose.
#
# Modelled on conformance/ab/flag-gated/gate.sh. Pure python3 + bash, sub-second, no build, no
# network. Every check here is one of the four self-tests plus the invariants that bind them
# together, because a plan whose parts each work and whose seams are unasserted is exactly the
# failure this directory exists to prevent.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$here"

rc=0
ok()   { printf 'ok    %s\n' "$*"; }
fail() { printf 'FAIL  %s\n' "$*"; rc=1; }

echo "== arm definitions: every pair differs by its treatment only"
if python3 - "$here" <<'PYARMS'
import sys
sys.path.insert(0, sys.argv[1])
import arms

bad = []
# The judging pairs, both directions of the claim: the diff is exactly the treatment, and the
# control carries none of the treatment keys at all (absent, never falsy).
for set_name, pairs in arms.PAIRS.items():
    for a, b in pairs:
        got = arms.treatment_diff(set_name, a, b)
        want = arms.expected_diff(set_name, a, b)
        if got != want:
            bad.append(f"{set_name} {a}->{b}: diff {sorted(got)} != treatment {sorted(want)}")
        if not got:
            bad.append(f"{set_name} {a}->{b}: the pair differs by NOTHING")

# Every judged set needs a control, and that control is the arm whose treatment dict is EMPTY --
# decided by the arm itself, not by its position in a PAIRS tuple. #640's second pair is
# ("on", "on-map"), so reading position 0 as "the control" wrongly demanded that its ON arm be
# empty. Derived from arms.ARMS so a set added later is checked without editing this gate.
for set_name, set_arms in arms.ARMS.items():
    if set_name in arms.DIAGNOSTIC_SETS:
        # A diagnostic cell is ONE arm at the shipped defaults: there is no treatment to vary, so
        # it must NOT have a PAIRS entry. Its shape is asserted here rather than skipped, because
        # every check above is an A/B check and a set that slips through them by accident is one
        # whose lone arm reads as somebody's control.
        if set_name in arms.PAIRS:
            bad.append(f"{set_name}: diagnostic set must have no PAIRS entry")
        if len(set_arms) != 1:
            bad.append(f"{set_name}: diagnostic set must have exactly one arm, has {len(set_arms)}")
        if any(own for own in set_arms.values()):
            bad.append(f"{set_name}: diagnostic arm must carry NO treatment keys")
        continue
    if set_name not in arms.PAIRS:
        bad.append(f"{set_name}: defined in ARMS but judged in no PAIRS entry")
        continue
    if not any(not own for own in set_arms.values()):
        bad.append(f"{set_name}: no control arm (every treatment is non-empty)")

# #640's third arm must BE the plain ON arm plus the name map -- nothing else -- or the pair
# measures something other than the map.
if arms.ARMS["640"]["on-map"] != {
    **arms.ARMS["640"]["on"], arms.NAME_MAP_SWITCH: "1"
}:
    bad.append("640: on-map is not on + NAME_MAP_SWITCH")

# The base env must reach every arm: a base key is copied unless THAT ARM's declared treatment
# overrides it. `JACK_REASONING_AGENT` is the one such key -- r2 pins it "off" in the base, and
# #640's ON arms raise it to "1", which is the treatment. Everything else must be identical, and
# a base key that no arm's treatment names must arrive verbatim everywhere.
for set_name, set_arms in arms.ARMS.items():
    for arm, own in set_arms.items():
        env = arms.arm_env(set_name, arm)
        for key, value in arms.BASE_ENV.items():
            want = own.get(key, value)
            if env.get(key) != want:
                bad.append(f"{set_name}/{arm}: base key {key} is {env.get(key)!r}, want {want!r}")

if bad:
    for b in bad:
        print(f"  - {b}", file=sys.stderr)
    sys.exit(1)
print(f"  {len(arms.ARMS)} sets, "
      f"{sum(len(v) for v in arms.ARMS.values())} arms, "
      f"{sum(len(v) for v in arms.PAIRS.values())} judged pairs, "
      f"{len(arms.DIAGNOSTIC_SETS)} diagnostic cell(s)")
PYARMS
then ok "arm definitions and pairs"; else fail "arm definitions (see above)"; fi

echo
echo "== activation gate self-test: the judge must fire in BOTH directions"
# A checker that can only say PASS is not a checker. This proves ACTIVE, INERT, LEAKING,
# UNMEASURED and "the map did not relieve malformed" all reach the verdict they claim.
if python3 smoke.py --self-test >/dev/null; then
  ok "smoke judge reaches ACTIVE and every INCONCLUSIVE case"
else
  fail "smoke judge is wrong (run: python3 smoke.py --self-test)"
fi

echo
echo "== harbor-smoke self-test: the reader and the judge agree on harbor's own layout"
# #728: the activation gate proved the switches reach a process THIS repo starts. The same claim
# one layer down -- that they reach jack inside a harbor container, from the installed prefix --
# needs its own reader, and that reader must reach the same verdict on the same bytes. This is the
# seam between the two harnesses, so it is asserted rather than assumed.
if python3 harbor_smoke.py --self-test >/dev/null; then
  ok "harbor reader reads the teed frame and applies smoke._judge"
else
  fail "harbor_smoke.py is wrong (run: python3 harbor_smoke.py --self-test)"
fi

echo
echo "== judge-gate self-test: the judge must be proven alive IN A CONTAINER, in BOTH directions"
# #815: the activation gate below proves a switch reaches a process, and the smoke below proves it
# reaches jack inside harbor — but both run where the ENDPOINT is reachable. The judge can be
# reachable from here and dead in the container (that is exactly what happened), so the pre-launch
# judge gate carries its own assertion engine and its own green/red controls.
if bash judge-gate.sh --self-test >/dev/null; then
  ok "judge-gate passes on a live judge and rejects smoke-only, silent, failed and crashed runs"
else
  fail "judge-gate is wrong (run: bash judge-gate.sh --self-test)"
fi

echo
echo "== analysis self-test: repeats aggregate, invalid is excluded, absence is not zero"
if python3 analysis.py --self-test >/dev/null; then
  ok "analysis reductions and validity rule"
else
  fail "analysis reductions are wrong (run: python3 analysis.py --self-test)"
fi

echo
echo "== the A/B scorer on clean-room fixtures: both metrics, the reasons, the flag"
# #815's AB mode scores two job dirs and prints two metrics. This proves the arithmetic that mode
# exists to do, on synthetic harbor-shaped trials a reader can check by hand: the pass mean, the
# test fraction, the four invalidity reasons (out of both metrics AND out of the pairs, counted per
# arm by reason), the never-zero rule for ctrf, and a load flag that flags without excluding.
# `run.sh` reads its expectations OUT of EXPECTED.md, so the numbers it asserts are the ones the
# doc derives rather than a second copy of them.
if bash fixtures/ab815/run.sh >/dev/null; then
  ok "AB fixtures score exactly as EXPECTED.md derives"
else
  fail "AB fixtures do not score as derived (run: bash fixtures/ab815/run.sh)"
fi

echo
echo "== negative control: the fixture runner must be able to FAIL"
# The step above is decoration if run.sh can only exit 0. This corrupts one DERIVED value in a
# temporary copy of EXPECTED.md and requires the same runner, pointed at the copy, to go red --
# and to go red on THAT value, not from an unrelated crash, so a runner that failed everything
# would not satisfy it either.
negdir="$(mktemp -d)"
sed 's/| R | 0.769 |/| R | 0.700 |/' fixtures/ab815/EXPECTED.md > "$negdir/EXPECTED.md"
if cmp -s fixtures/ab815/EXPECTED.md "$negdir/EXPECTED.md"; then
  fail "the corruption changed nothing (EXPECTED.md has no '| R | 0.727 |' row)"
elif EXPECTED="$negdir/EXPECTED.md" bash fixtures/ab815/run.sh >"$negdir/out.txt" 2>&1; then
  fail "the AB fixture runner ACCEPTED a corrupted expectation"
elif ! grep -q "R pass rate: got '0.769', EXPECTED.md says '0.700'" "$negdir/out.txt"; then
  fail "the runner went red but not on the corrupted value (see $negdir/out.txt)"
else
  ok "a corrupted expectation turns the fixture runner red, on that value"
fi
rm -rf "$negdir"

echo
echo "== task order: the queue reads the hold-out list, in order, with no duplicates"
tasks_list="$here/../../../bench/tbench2-holdout/tasks.txt"
if [ ! -f "$tasks_list" ]; then
  fail "no task list at $tasks_list"
else
  if python3 - "$tasks_list" <<'PYTASKS'
import sys
from pathlib import Path
sys.path.insert(0, str(Path(sys.argv[1]).resolve().parents[3] / "conformance" / "ab"
                            / "bench-queue-711-640"))
import render_jobs

names = render_jobs.task_names(Path(sys.argv[1]))
if not names:
    print("  the list is empty", file=sys.stderr); sys.exit(1)
if len(names) != len(set(names)):
    dupes = sorted({n for n in names if names.count(n) > 1})
    print(f"  duplicated tasks: {dupes}", file=sys.stderr); sys.exit(1)
if names != sorted(names, key=names.index):
    print("  order is unstable", file=sys.stderr); sys.exit(1)
print(f"  {len(names)} tasks, fixed order, first={names[0]} last={names[-1]}")
PYTASKS
  then ok "task order is fixed and duplicate-free"; else fail "task order"; fi
fi

echo
echo "== render: every arm renders, and two renders are byte-identical"
# Determinism is load-bearing: whichever arm the launcher ran is only known from its yaml, so a
# renderer that emitted a different file each time would make "which arm was this" unknowable.
tmp1="$(mktemp -d)"; tmp2="$(mktemp -d)"
trap 'rm -rf "$tmp1" "$tmp2"' EXIT
# A stub PREFIX, not a stub binary. #728 replaced the single-file mount with the installed bundle
# tree the #698 run scored, and render_jobs.py refuses a prefix without bin/jack and bin/sage-gui
# so a brainless mount cannot be rendered at all. The stub is therefore shaped like a real install,
# or this check would be asserting the refusal instead of the render.
stub_prefix="$tmp1/prefix"
mkdir -p "$stub_prefix/bin" "$stub_prefix/lib/jack"
for b in jack sage-gui; do
  printf '#!/bin/sh\nexit 0\n' > "$stub_prefix/bin/$b"; chmod +x "$stub_prefix/bin/$b"
done
: > "$stub_prefix/lib/jack/hunch.pyz"
# The judge and lessons trees too, because the #698 r2 base env names paths under them: without
# these the renderer drops the library-judge keys (fail-open to HTTP) and the base-key assertion
# below would be checking a render nobody will launch.
stub_judge="$tmp1/judge"; stub_jcfg="$tmp1/judge-config"; stub_lessons="$tmp1/lessons"
mkdir -p "$stub_judge/bin" "$stub_jcfg" "$stub_lessons"
: > "$stub_judge/bin/jack-hunch"; : > "$stub_jcfg/judge-managed.json"
rendered=0
for d in "$tmp1/out" "$tmp2/out"; do
  # The jobs dir is scratch too: it stays inside $tmp1, never /tmp, so nothing this gate writes
  # outlives it or collides with another run on a shared host.
  if python3 render_jobs.py --prefix "$stub_prefix" --jobs-dir "$tmp1/jobs" --out "$d" \
       --judge-prefix "$stub_judge" --judge-config "$stub_jcfg" --lessons "$stub_lessons" \
       >/dev/null 2>&1; then
    rendered=$((rendered + 1))
  fi
done
if [ "$rendered" -ne 2 ]; then
  fail "render_jobs.py failed (run it by hand)"
else
  n=0
  for f in "$tmp1/out"/*.yaml; do
    b="$(basename "$f")"
    n=$((n + 1))
    if ! cmp -s "$f" "$tmp2/out/$b"; then
      fail "render is not deterministic: $b differs between two runs"
    fi
  done
  # The expected count is DERIVED from arms.ARMS, not restated: this check used to say "5, 2 for
  # #711 and 3 for #640", so a set added to arms.py could render fewer files than it has arms and
  # the gate would still pass. `-ne` rather than `-lt`, because MORE yamls than arms means a stale
  # file in the out dir, which is equally a renderer/table disagreement.
  want_n="$(python3 -c 'import arms; print(sum(len(v) for v in arms.ARMS.values()))')"
  if [ "$n" -ne "$want_n" ]; then
    fail "expected $want_n rendered yamls (one per arm in arms.ARMS), found $n"
  else
    ok "$n yamls render and two runs are byte-identical"
  fi
fi

echo
echo "== render: the control yaml carries no treatment key, the treatment yaml only its own"
# The rendered FILE is what the launcher passes to harbor, so this asserts the file rather than
# the table it came from: rendering is where a table could be silently dropped.
if python3 - "$tmp1/out" <<'PYRENDER'
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import arms

out = Path(sys.argv[1])
bad = []

# The base is read from arms.BASE_ENV rather than restated here: a hardcoded copy is exactly how
# the renderer and the gate drifted apart in the first place (the gate allowed two base keys while
# #728 requires the seven-key #698 r2 base).
BASE = set(arms.BASE_ENV)

def env_keys(path):
    """The keys under the agent's `env:` block, read from the rendered yaml text."""
    keys, in_env, in_agents = set(), False, False
    for line in path.read_text().splitlines():
        if line.startswith("agents:"):
            in_agents = True
            continue
        if in_agents and line.startswith("    env:"):
            in_env = True
            continue
        if in_env:
            if line.startswith("      ") and ":" in line:
                keys.add(line.strip().split(":")[0])
            elif line.strip() and not line.startswith("      "):
                in_env = False
    return keys

off = env_keys(out / "job-711-off.yaml")
if off - BASE:
    bad.append(f"711-off sets treatment keys: {sorted(off - BASE)}")
if BASE - off:
    bad.append(f"711-off is missing base keys: {sorted(BASE - off)}")
on = env_keys(out / "job-711-on.yaml")
if not {"JACK_COMPANION", "JACK_COMPANION_MEMORY", "JACK_COMPANION_STEER",
        "JACK_COMPANION_INTERRUPT"} <= on:
    bad.append(f"711-on is missing part of the group: {sorted(on)}")

off = env_keys(out / "job-640-off.yaml")
if "JACK_DIRECTIVE_NAME_MAP" in off:
    bad.append(f"640-off sets the name map: {sorted(off)}")
if off - BASE:
    bad.append(f"640-off sets treatment keys: {sorted(off - BASE)}")
on = env_keys(out / "job-640-on.yaml")
if "JACK_REASONING_AGENT" not in on or "JACK_DIRECTIVE_NAME_MAP" in on:
    bad.append(f"640-on is wrong: {sorted(on)}")
on_map = env_keys(out / "job-640-on-map.yaml")
if not {"JACK_REASONING_AGENT", "JACK_DIRECTIVE_NAME_MAP"} <= on_map:
    bad.append(f"640-on-map is missing a key: {sorted(on_map)}")

# #752's outcome-grounded rewrite rides on the SAME armed agent, so its yaml must carry the agent
# switch AND its own, and must NOT carry the name map. Three directions, because the failure this
# catches is a treatment arm that silently became a copy of a sibling's.
on_og = env_keys(out / "job-640-on-og.yaml")
if not {"JACK_REASONING_AGENT", "JACK_REASONING_REWRITE_OUTCOME_GROUNDED"} <= on_og:
    bad.append(f"640-on-og is missing a key: {sorted(on_og)}")
if "JACK_DIRECTIVE_NAME_MAP" in on_og:
    bad.append(f"640-on-og carries the name map, so it is not `on` + the rewrite: {sorted(on_og)}")

# #752's code-side count fill rides on the SAME armed agent for the same reachability reason, so
# its yaml must carry the agent switch AND its own, and must NOT carry either sibling's treatment.
# Without this block the arm would still be caught by the generic loop below, but only as a key-set
# mismatch -- this says WHICH arm and WHY, which is the difference between a fixable failure and a
# puzzling one.
on_cf = env_keys(out / "job-640-on-cf.yaml")
if not {"JACK_REASONING_AGENT", "JACK_REASONING_REWRITE_COUNT_FILL"} <= on_cf:
    bad.append(f"640-on-cf is missing a key: {sorted(on_cf)}")
if "JACK_DIRECTIVE_NAME_MAP" in on_cf:
    bad.append(f"640-on-cf carries the name map: {sorted(on_cf)}")
if "JACK_REASONING_REWRITE_OUTCOME_GROUNDED" in on_cf:
    bad.append(
        f"640-on-cf carries the outcome-grounded rewrite, so it is not `on` + the fill alone "
        f"-- the two #752 mechanisms are measured apart by design: {sorted(on_cf)}"
    )

# #752 candidate 3 rides on the SAME armed agent AND on the fill, because the fill alone is the
# peer-measured null: exploration supplies the takes the fill counts. So this yaml must carry all
# three keys and NEITHER sibling's treatment -- the failure this catches is an arm that silently
# became a copy of `on-cf` (then it measures the null again) or of `on-og`.
#
# #788 adds a FOURTH key that is not optional: exploration only runs in a `RunKind::Training` run,
# and the default is now `Interactive`, which learns but is never steered. Without
# `JACK_REASONING_TRAINING` this arm would throw no forcing at all and measure an inert null.
on_exf = env_keys(out / "job-640-on-exf.yaml")
if not {"JACK_REASONING_AGENT", "JACK_REASONING_REWRITE_COUNT_FILL",
        "JACK_REASONING_EXPLORE", "JACK_REASONING_TRAINING"} <= on_exf:
    bad.append(f"640-on-exf is missing a key: {sorted(on_exf)}")
if "JACK_DIRECTIVE_NAME_MAP" in on_exf:
    bad.append(f"640-on-exf carries the name map: {sorted(on_exf)}")
if "JACK_REASONING_REWRITE_OUTCOME_GROUNDED" in on_exf:
    bad.append(
        f"640-on-exf carries the outcome-grounded rewrite, so it is not `on` + explore + fill: "
        f"{sorted(on_exf)}"
    )

# EVERY arm of EVERY set, read back off the file it will actually be launched from. The checks
# above are the per-set specifics; this loop is the seam that makes them non-exhaustive without
# leaving a set unchecked -- #680's `cap` arm would render here and nowhere else assert its key.
# The expected env for an arm is the base plus that arm's own treatment, so a renderer that
# dropped a base key (fail-open judge) or leaked a sibling's treatment key fails here.
for set_name, set_arms in arms.ARMS.items():
    for arm, own in set_arms.items():
        path = out / f"job-{set_name}-{arm}.yaml"
        if not path.is_file():
            bad.append(f"{set_name}/{arm}: no rendered yaml at {path.name}")
            continue
        got = env_keys(path)
        want = (BASE - set(own)) | set(own)
        if got - want:
            bad.append(f"{set_name}/{arm}: rendered unexpected keys: {sorted(got - want)}")
        if want - got:
            bad.append(f"{set_name}/{arm}: rendered yaml is missing keys: {sorted(want - got)}")

if bad:
    for b in bad:
        print(f"  - {b}", file=sys.stderr)
    sys.exit(1)
print("  control arms carry only the base; treatment arms carry only their own keys")
PYRENDER
then ok "rendered yamls carry the right keys per arm"; else fail "rendered yaml keys"; fi

echo
echo "== negative control: the activation judge must be able to REJECT"
# If an inert ON arm passed, the whole gate would be decoration. This feeds the judge a reading
# with a silent ON arm and requires exit 3.
if python3 - "$here" <<'PYNEG'
import sys
sys.path.insert(0, sys.argv[1])
import smoke

rc = smoke._judge(
    "711",
    ["off", "on"],
    {"off": [{"steers": 0, "interrupts": 0}], "on": [{"steers": 0, "interrupts": 0}]},
)
sys.exit(0 if rc == 3 else 1)
PYNEG
then ok "an inert ON arm is rejected"; else fail "the judge ACCEPTED an inert ON arm"; fi

echo
echo "== queue manifest self-test: the plan refuses every way a set can be wrongly started"
# The manifest is what the launcher obeys, so a plan that cannot say NO is not a plan. This proves
# the pin mismatch, the health failure, the missing/INCONCLUSIVE/foreign smoke record and the
# unqueued set all reach a refusal.
if python3 queue_manifest.py --self-test >/dev/null; then
  ok "queue manifest refuses every wrongly-startable set"
else
  fail "queue_manifest.py is wrong (run: python3 queue_manifest.py --self-test)"
fi

echo
echo "== the adapter: harbor must import the repo's jack_agent at the pinned sha"
# #711 spent seven trials on a STALE ~/jack592/tb/jack_agent.py (2026-11-26) because the rendered
# yaml names a MODULE (`import_path: "jack_agent:JackAgent"`) and `PYTHONPATH=<harbor root>` puts
# the harbor root ahead of the repo. Nothing compared the file that would be imported against the
# file that was merged, so the run scored an agent nobody had. This asserts the three parts that
# make that refusal real, because each one is silent when absent:
#   * the manifest has the check at all;
#   * it resolves through the SAME path order harbor does (harbor root first, then PYTHONPATH);
#   * the launcher HANDS it the harbor root -- a check that is never given the directory resolves
#     nothing, and "cannot resolve" must not read as "resolved fine".
manifest="$here/queue_manifest.py"
if grep -q 'def check_adapter' "$manifest" && grep -q 'def resolve_adapter' "$manifest"; then
  ok "queue_manifest defines the adapter resolver and the check"
else
  fail "queue_manifest.py has no check_adapter/resolve_adapter (stale adapter cannot be refused)"
fi
# The resolution order IS the bug: the harbor root is searched before inherited PYTHONPATH, which
# is exactly why the stale copy won. Asserted against the function so a later "tidy" that flipped
# the order fails here rather than on the bench host after seven trials.
if python3 - "$here" <<'PYADAPTER'
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, sys.argv[1])
import queue_manifest as q

with tempfile.TemporaryDirectory(prefix="gate-adapter-") as raw:
    root = Path(raw) / "harbor"; root.mkdir()
    (root / "jack_agent.py").write_text("# at the harbor root\n")
    other = Path(raw) / "inherited"; other.mkdir()
    (other / "jack_agent.py").write_text("# inherited\n")

    # The harbor root wins -- that is the py.path order the launcher creates with cwd +
    # PYTHONPATH, and the only order in which the #711 shadowing can happen at all. If this
    # flipped, a stale copy in the harbor root would be silently ignored here and the check would
    # pass while the bench host went on importing it.
    got = q.resolve_adapter(root, [str(other)])
    assert got == root / "jack_agent.py", f"resolved {got}, want the harbor root's copy"

    # A package-style adapter is resolvable too, so the check does not silently skip such a layout.
    pkg = Path(raw) / "pkg"; (pkg / "jack_agent").mkdir(parents=True)
    (pkg / "jack_agent" / "__init__.py").write_text("")
    assert q.resolve_adapter(pkg, []) == pkg / "jack_agent" / "__init__.py"

    # Nothing anywhere: None, never a fabricated path.
    assert q.resolve_adapter(Path(raw) / "empty", []) is None
print("  harbor root beats inherited PYTHONPATH; packages resolve; absence is None")
PYADAPTER
then ok "the adapter resolver matches harbor's sys.path order"; else fail "the adapter resolver order is wrong"; fi
# The FREEZE must DATE the run to the adapter that scored it, so a later reader can tell whether
# the numbers describe the merged agent. `resolved` and `repo_sha256_at_pin` are the two fields;
# without them the freeze says which binary ran but not which harness drove it.
if grep -q '"adapter"' "$manifest" && grep -q 'repo_sha256_at_pin' "$manifest"; then
  ok "the FREEZE payload records the adapter it would import and its sha at the pin"
else
  fail "freeze_payload does not record the adapter (path/sha) -- a run cannot be dated to an agent"
fi
# And the launcher must PASS the harbor root to every manifest call, or the new check refuses every
# real run: a refusal that fires always is indistinguishable from a queue that cannot start.
if grep -q 'PLAN_ARGS+=(--harbor-root' "$here/queue_run.sh" && \
   grep -q 'SET_ARGS+=(--harbor-root' "$here/queue_run.sh"; then
  ok "queue_run.sh passes --harbor-root to the plan and to every per-set verify/freeze"
else
  fail "queue_run.sh does not pass --harbor-root; the adapter check would refuse every run"
fi

echo
echo "== the launcher: valid, single-queue, freeze-before-start, no set -e trap"
# The launcher is the only thing that spends trials and cannot be exercised here: it needs a
# prefix, a model endpoint and harbor. What CAN be asserted without any of those are the properties
# that make it safe to run unattended -- and each one, if absent, fails silently on the bench host.
launcher="$here/queue_run.sh"
if ! bash -n "$launcher" 2>/dev/null; then
  fail "queue_run.sh does not parse (bash -n)"
else
  launcher_bad=""
  grep -q 'flock -n' "$launcher" || launcher_bad+=" no exclusive lock;"
  # The detach must survive a host WITHOUT setsid. macOS has no util-linux, so the literal
  # `setsid nohup` this gate used to require was itself the bug: on the bench host it exited
  # `setsid: command not found` and started nothing. Assert the FALLBACK instead -- a nohup branch
  # that is reachable when setsid is absent -- plus closed stdin, which is what keeps the detached
  # child off the operator's terminal.
  grep -q 'command -v setsid' "$launcher" || launcher_bad+=" no setsid availability probe;"
  grep -q 'command -v nohup' "$launcher" || launcher_bad+=" no nohup fallback for hosts without setsid;"
  grep -q 'nohup "\${child_argv\[@\]}"' "$launcher" || launcher_bad+=" the nohup fallback does not launch the queue;"
  grep -q '</dev/null' "$launcher" || launcher_bad+=" detached child keeps the terminal's stdin;"
  grep -q 'disown' "$launcher" || launcher_bad+=" detached child stays in the shell's job table;"
  # The flock refusal has to say how to get flock: it is util-linux, and on macOS it arrives by
  # Homebrew, which is not guessable from "no 'flock' on PATH".
  grep -q 'brew install flock' "$launcher" || launcher_bad+=" the flock refusal does not say how to install it;"
  # `--sets` selects, it does not reorder; the run must SAY the order it will use, because the
  # caller's own argument order is not it.
  grep -q 'say "running     \$ORDER"' "$launcher" || launcher_bad+=" does not print the resolved set order;"
  grep -q 'queue_manifest.py" verify' "$launcher" || launcher_bad+=" no per-set verify;"
  # freeze must precede the first harbor run IN FILE ORDER, not merely exist.
  freeze_ln="$(grep -n 'queue_manifest.py" freeze' "$launcher" | head -1 | cut -d: -f1)"
  start_ln="$(grep -n 'HARBOR" run' "$launcher" | head -1 | cut -d: -f1)"
  if [ -z "$freeze_ln" ] || [ -z "$start_ln" ] || [ "$freeze_ln" -ge "$start_ln" ]; then
    launcher_bad+=" freeze does not precede the first harbor run;"
  fi
  # `set -euo pipefail` plus a bare `[ -n "$x" ] && cmd` ABORTS the launcher when an optional flag
  # is absent -- an "armed but inert" failure of the launcher itself.
  if grep -nE '^[[:space:]]*\[ .* \] && ' "$launcher" >/dev/null; then
    launcher_bad+=" an AND-list whose test can fail under set -e;"
  fi
  if [ -n "$launcher_bad" ]; then
    fail "queue_run.sh:$launcher_bad"
  else
    ok "queue_run.sh parses, locks, detaches, freezes before starting, re-verifies each set"
  fi
fi

echo
echo "== the installer: it must be able to record a prefix the manifest accepts"
# #562's failure was a prefix built from one sha and quietly spent against a newer task list. The
# manifest refuses such a prefix; that refusal is only useful if the installer can produce a record
# the check accepts, or every queue is refused forever and the operator hand-writes one.
installer="$here/install_bench_prefix.sh"
if ! bash -n "$installer" 2>/dev/null; then
  fail "install_bench_prefix.sh does not parse (bash -n)"
elif ! grep -q -- '--main-sha' "$installer" || ! grep -q -- '--state' "$installer"; then
  fail "install_bench_prefix.sh has no --state/--main-sha, so it cannot record a pinned prefix"
elif ! grep -q 'prefix.json' "$installer"; then
  fail "install_bench_prefix.sh never writes prefix.json (queue_manifest.check_prefix reads it)"
else
  ok "install_bench_prefix.sh parses and writes a pinned, health-checked prefix record"
fi

echo
echo "== the debug sink: every arm's round is analysable afterwards"
# Rounds must be analysable AFTERWARDS, and for #606 the only witness of a steer is a debug line
# carrying no frame field at all. The sink is armed in the ADAPTER's argv, not per-arm env, so it
# holds for every set -- and this asserts the adapter, which no gate here can execute.
adapter="$here/../../../bench/tbench2-adapter/jack_agent.py"
if [ ! -f "$adapter" ]; then
  fail "no adapter at $adapter"
else
  sink_bad=""
  grep -q '^DEBUG_LOG_PATH = "/logs/agent/' "$adapter" || \
    sink_bad+=" DEBUG_LOG_PATH is not under /logs/agent (harbor copies only that tree back);"
  grep -q -- '--debug-file {DEBUG_LOG_PATH}' "$adapter" || \
    sink_bad+=" the argv carries no --debug-file;"
  # No per-arm interpolation in the path: a placeholder would let the last arm's log overwrite the
  # first, which reads as "one arm produced no debug output".
  if grep -q 'DEBUG_LOG_PATH}*"[^}]*{arm' "$adapter" 2>/dev/null; then
    sink_bad+=" the sink path interpolates a per-arm value;"
  fi
  if [ -n "$sink_bad" ]; then
    fail "jack_agent.py:$sink_bad"
  else
    ok "jack_agent.py arms --debug-file at /logs/agent/jack-debug.log in every arm"
  fi
fi

echo
echo "== publish exclusion: the queue must never reach the public export"
if grep -qx 'conformance/' ../../../ops/publish-exclude.txt 2>/dev/null; then
  ok "conformance/ is excluded from the public export"
else
  fail "conformance/ is NOT excluded in ops/publish-exclude.txt"
fi

echo
if [ "$rc" -eq 0 ]; then
  echo "GATE PASS: bench queue valid."
  echo "NO ARM WAS RUN — this is not an A/B result."
else
  echo "GATE FAIL."
fi
exit "$rc"
