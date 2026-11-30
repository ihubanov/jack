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

# Every OFF arm is the control in at least one pair, and carries no treatment key.
off_arms = {a for pairs in arms.PAIRS.values() for a, _ in pairs}
for set_name, off in (("711", "off"), ("640", "off")):
    if off not in arms.ARMS[set_name]:
        bad.append(f"{set_name}: no {off} arm")
    if arms.ARMS[set_name][off]:
        bad.append(f"{set_name}: the {off} arm sets {sorted(arms.ARMS[set_name][off])}")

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
      f"{sum(len(v) for v in arms.PAIRS.values())} judged pairs")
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
echo "== analysis self-test: repeats aggregate, invalid is excluded, absence is not zero"
if python3 analysis.py --self-test >/dev/null; then
  ok "analysis reductions and validity rule"
else
  fail "analysis reductions are wrong (run: python3 analysis.py --self-test)"
fi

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
  if python3 render_jobs.py --prefix "$stub_prefix" --jobs-dir /tmp/jobs --out "$d" \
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
  if [ "$n" -lt 5 ]; then
    fail "expected 5 rendered yamls (2 for #711, 3 for #640), found $n"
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
