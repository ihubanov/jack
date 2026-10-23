#!/usr/bin/env bash
# plugin-payload-kinds gate (#282). The closing witness for "one plugin payload kind per launch".
#
#   ops/plugin-payload-kinds-gate.sh                  # the four DUMP surfaces vs $JACK_BIN
#   ops/plugin-payload-kinds-gate.sh --self-test      # prove every arm of this gate can RED
#   ops/plugin-payload-kinds-gate.sh --binary B       # an explicit binary (default: $JACK_BIN)
#   ops/plugin-payload-kinds-gate.sh --fixture F      # an explicit fixture (default: below)
#
# WHY THIS EXISTS. #282's acceptance is "one payload kind per launch, each kind FAILING-THEN-PASSING
# on the captured fixture". The observation lives in
# `conformance/fixtures/plugins/plugin-payload-kinds.txt` (E9 baseline, E10 skills, E11 commands,
# E12 hooks, E13 output-styles; spec `docs/spec/plugins/plugin-load-path.md` §2.7–§2.8); the Jack
# side is the four accounting surfaces that take `--plugin-dir`:
#
#   --dump-skills          crates/jack-cli/src/dump.rs  `plugin` group + `counts.plugin`
#   --dump-commands        crates/jack-cli/src/dump.rs  `{"commands":[<plugin>:<name>…]}`
#   --dump-output-styles   crates/jack-cli/src/dump.rs  `{"output_styles":[<plugin>:<name>…]}`
#   --dump-hooks           crates/jack-cli/src/dump.rs  `plugins` member + `plugin\t<plugin>\t…` rows
#
# WHAT IS ASSERTED, AND FROM WHERE. Every expectation is DERIVED FROM THE FIXTURE, never a
# hand-copied table: `parse_fixture` reads the per-section `Total plugin … loaded: N` accounting,
# the namespaced `Skill prompt: showing "<plugin>:<name>"`, the root header's payload names and the
# E12 event list. E9 asserts all four surfaces are empty with no `--plugin-dir`; each E10/E11/E13
# launch supplies ONE root carrying ONE payload kind and asserts that kind at the captured count
# and the other three at 0 (that independence is the capture; a "loads everything" bug breaks it).
# E12 asserts the `plugins` member is present with both `SessionStart` and `UserPromptSubmit` and
# that the text rows are emitted. The namespaced names are asserted exactly.
#
# NOT ASSERTED, DELIBERATELY. The reference CLI's prose lines — `Total plugin skills loaded: …`,
# `Registered 2 hooks from 1 plugins`, `Found N plugins` — are NOT printed by Jack (grep the tree:
# zero hits), so a gate that grepped for them would be vacuous and would pass for the wrong reason.
# Only the structured dump output is asserted. Neither E12's hook FIRING nor selection/dispatch of
# a loaded payload is observed here (spec §4), and no turn is run: no model, no judge, no `-p`.
#
# EMPTY ≠ CLEAN. A missing binary, an unreadable/unparseable fixture, a dump that exits non-zero,
# an empty dump, or unparseable JSON is UNMEASURED and exits NON-ZERO. None may read as a green.
#
# A GATE ONLY SEEN TO PASS IS A CLAIM (plan §6.4.1). `--self-test` is negative-controlled, and its
# PASS line NAMES each arm (a green row alone is not evidence):
#   1. planted negative  — a root with a manifest but its `skills/` dir REMOVED: skills stay 0
#                          while commands=1 proves the manifest was still read;
#   2. inverted control  — the SAME E10 dumps, verified against a perturbed expectation
#                          (count+1), MUST RED — the fail path is watched on a real dump;
#   3. no `--plugin-dir` — hooks output is byte-identical to the layer-only form for a root that
#                          declares no hooks (the documented contract at dump.rs:446);
#   4. no manifest       — a root with payloads but no readable `plugin.json` contributes nothing
#                          (the E4 `plugin_name` None shape).
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
FIXTURE="${JACK_PAYLOAD_FIXTURE:-$ROOT/conformance/fixtures/plugins/plugin-payload-kinds.txt}"
BIN="${JACK_BIN:-}"
MODE=gate
TIMEOUT="${JACK_GATE_TIMEOUT:-30}"

while [ $# -gt 0 ]; do
  case "$1" in
    --self-test) MODE=self-test ;;
    --binary) shift; BIN="${1:-}" ;;
    --fixture) shift; FIXTURE="${1:-}" ;;
    -h|--help) sed -n '2,40p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

# ------------------------------------------------------------------------------------------------
# parse_fixture <fixture>
#   stdout: one TSV row per (section, kind):
#       <section> TAB <kind> TAB <count> TAB <name> [TAB <events>]
#     kind ∈ skills|commands|output_styles|hooks. `name` is the namespaced payload name for
#     skills/commands/output_styles, or the plugin NAME for hooks; `events` (hooks only) is the
#     comma-separated event list from the fixture's root header.
#   exit 0 = parsed; exit 2 = the fixture no longer has the shape this gate reads (UNMEASURED).
parse_fixture() {
  python3 - "$1" <<'PY'
import re
import sys

path = sys.argv[1]
try:
    with open(path, encoding="utf-8") as fh:
        text = fh.read()
except OSError as err:
    print("UNMEASURED cannot read fixture %s: %s" % (path, err), file=sys.stderr)
    sys.exit(2)

KIND_BY_TOKEN = {
    "skills/": "skills",
    "commands/": "commands",
    "output-styles/": "output_styles",
    "hooks/": "hooks",
}
ACCOUNTING = [
    ("skills", re.compile(r"Total plugin skills loaded:\s*(\d+)")),
    ("commands", re.compile(r"Total plugin commands loaded:\s*(\d+)")),
    ("output_styles", re.compile(r"Total plugin output styles loaded:\s*(\d+)")),
    ("hooks", re.compile(r"Registered (\d+) hooks from \d+ plugins")),
]

# Root header: `#   roots/<plugin>/  … <payload token>/<bare name>…  (name: <bare>)`
# and for hooks `… hooks/hooks.json  (EventA + EventB)`. agentplug is named here too but is
# covered by plugin-dir-load-path.txt E2–E8, so a header line with no payload token is ignored.
roots = {}
for line in text.splitlines():
    m = re.match(r"#\s+roots/([A-Za-z0-9_.-]+)/", line)
    if not m:
        continue
    plugin = m.group(1)
    token = next((t for t in KIND_BY_TOKEN if t in line), None)
    if token is None:
        continue
    kind = KIND_BY_TOKEN[token]
    name = None
    nm = re.search(r"\(name:\s*([^)]+?)\s*\)", line)
    if nm:
        name = nm.group(1).strip()
    events = []
    ev = re.search(r"hooks/hooks\.json\s*\(([^)]+)\)", line)
    if ev:
        events = [part.strip() for part in ev.group(1).split("+") if part.strip()]
    roots[plugin] = {"kind": kind, "name": name, "events": events}

if not roots:
    print("UNMEASURED fixture header names no plugin roots with a payload token", file=sys.stderr)
    sys.exit(2)

sections = {}
cur = None
cur_title = ""
for line in text.splitlines():
    m = re.match(r"^==\s+(E\d+):\s*(.*?)\s*==\s*$", line)
    if m:
        cur = m.group(1)
        cur_title = m.group(2)
        sections[cur] = {"title": cur_title, "body": []}
        continue
    if cur is not None:
        sections[cur]["body"].append(line)

if not sections:
    print("UNMEASURED fixture has no `== E<n>: … ==` sections", file=sys.stderr)
    sys.exit(2)

rows = []
for section, data in sections.items():
    body = "\n".join(data["body"])
    counts = {}
    for kind, pattern in ACCOUNTING:
        hit = pattern.search(body)
        if hit is None:
            print("UNMEASURED fixture section %s has no `%s` accounting line"
                  % (section, kind), file=sys.stderr)
            sys.exit(2)
        counts[kind] = int(hit.group(1))

    # Which kind this launch is ABOUT: the section title names its payload dir (E10 `skills/`,
    # E11 `commands/`, E12 `hooks/`, E13 `output-styles/`). A baseline section (E9) names none
    # and expects zero everywhere.
    about = next((KIND_BY_TOKEN[t] for t in KIND_BY_TOKEN if t in data["title"]), None)

    for kind in ("skills", "commands", "output_styles", "hooks"):
        count = counts[kind]
        name = ""
        events = ""
        if count and kind == about:
            if kind == "hooks":
                # Which root declares hooks? The fixture's own body names it.
                hm = re.search(r"Loading hooks from plugin:\s*([A-Za-z0-9_.-]+)", body)
                if hm is None:
                    print("UNMEASURED fixture section %s counts hooks but names no plugin"
                          % section, file=sys.stderr)
                    sys.exit(2)
                name = hm.group(1)
                events = ",".join(roots.get(name, {}).get("events", []))
                if not events:
                    print("UNMEASURED fixture section %s names no hook events for %s"
                          % (section, name), file=sys.stderr)
                    sys.exit(2)
            else:
                # Namespaced name: the `Skill prompt:` line where present (E10/E11), else the
                # root header's `(name: …)` for the root that carries this kind (E13).
                sp = re.search(r'Skill prompt: showing "([^"]+)"', body)
                if sp is not None:
                    name = sp.group(1)
                else:
                    carrier = [p for p, info in roots.items() if info["kind"] == kind]
                    if len(carrier) == 1 and roots[carrier[0]]["name"]:
                        name = "%s:%s" % (carrier[0], roots[carrier[0]]["name"])
                if not name:
                    print("UNMEASURED fixture section %s counts %s but names no payload"
                          % (section, kind), file=sys.stderr)
                    sys.exit(2)
                if count != 1:
                    print("UNMEASURED fixture section %s counts %s=%d but names one payload"
                          % (section, kind, count), file=sys.stderr)
                    sys.exit(2)
        rows.append("\t".join([section, kind, str(count), name] + ([events] if events else [])))

for row in rows:
    print(row)
PY
}

# ------------------------------------------------------------------------------------------------
# verify_section <expfile> <section> <skills.json> <commands.json> <styles.json> <hooks.json> <hooks.txt>
#   exit 0 = PASS (first line "PASS"), 1 = FAIL ("FAIL …"), 2 = UNMEASURED.
#   Compares the live dump output to ONE section's fixture-derived row set. Nothing is hardcoded.
verify_section() {
  python3 - "$@" <<'PY'
import json
import sys

(exp_path, section, skills_path, commands_path, styles_path,
 hooks_path, hooks_text_path) = sys.argv[1:8]

rows = {}
try:
    with open(exp_path, encoding="utf-8") as fh:
        for line in fh:
            parts = line.rstrip("\n").split("\t")
            if len(parts) < 3 or parts[0] != section:
                continue
            kind = parts[1]
            rows[kind] = {
                "count": int(parts[2]),
                "name": parts[3] if len(parts) > 3 else "",
                "events": [e for e in (parts[4].split(",") if len(parts) > 4 else []) if e],
            }
except OSError as err:
    print("UNMEASURED cannot read expectations: %s" % err)
    sys.exit(2)

missing = [k for k in ("skills", "commands", "output_styles", "hooks") if k not in rows]
if missing:
    print("UNMEASURED no fixture expectation for %s in section %s" % (",".join(missing), section))
    sys.exit(2)

problems = []
ok_lines = []


def ok(msg):
    ok_lines.append("ok: [%s] %s" % (section, msg))


def bad(msg):
    problems.append(msg)


def load(path, label):
    try:
        with open(path, encoding="utf-8") as fh:
            raw = fh.read()
    except OSError as err:
        print("UNMEASURED [%s] cannot read %s: %s" % (section, label, err))
        sys.exit(2)
    if not raw.strip():
        print("UNMEASURED [%s] %s is empty (empty != clean)" % (section, label))
        sys.exit(2)
    try:
        return json.loads(raw)
    except ValueError as err:
        print("UNMEASURED [%s] %s is not JSON: %s" % (section, label, err))
        sys.exit(2)


# --- skills: counts.plugin + the namespaced `plugin` group -------------------------------------
skills = load(skills_path, "dump-skills output")
counts = skills.get("counts")
if not isinstance(counts, dict) or "plugin" not in counts:
    bad("dump-skills does not report counts.plugin")
else:
    want = rows["skills"]["count"]
    got = counts["plugin"]
    (ok if got == want else bad)("skills counts.plugin=%s (fixture %s)" % (got, want))
    names = skills.get("plugin")
    if not isinstance(names, list):
        bad("dump-skills does not report a `plugin` list")
    else:
        want_names = [rows["skills"]["name"]] if want else []
        (ok if sorted(names) == sorted(want_names) else bad)(
            "skills names=%s (fixture %s)" % (sorted(names), sorted(want_names)))

# --- commands ---------------------------------------------------------------------------------
commands = load(commands_path, "dump-commands output")
got = commands.get("commands")
want = rows["commands"]["count"]
if not isinstance(got, list):
    bad("dump-commands does not report a `commands` list")
else:
    want_names = [rows["commands"]["name"]] if want else []
    (ok if sorted(got) == sorted(want_names) else bad)(
        "commands=%s (fixture %s)" % (sorted(got), sorted(want_names)))

# --- output styles ----------------------------------------------------------------------------
styles = load(styles_path, "dump-output-styles output")
got = styles.get("output_styles")
want = rows["output_styles"]["count"]
if not isinstance(got, list):
    bad("dump-output-styles does not report an `output_styles` list")
else:
    want_names = [rows["output_styles"]["name"]] if want else []
    (ok if sorted(got) == sorted(want_names) else bad)(
        "output_styles=%s (fixture %s)" % (sorted(got), sorted(want_names)))

# --- hooks: `plugins` member + text rows ------------------------------------------------------
hooks = load(hooks_path, "dump-hooks output")
want = rows["hooks"]["count"]
plugins = hooks.get("plugins")
if want == 0:
    (ok if plugins is None else bad)(
        "hooks has no `plugins` member (fixture: no root declares hooks)")
else:
    plugin = rows["hooks"]["name"]
    events = rows["hooks"]["events"]
    if not isinstance(plugins, dict):
        bad("hooks has no `plugins` member (fixture: %s declares hooks)" % plugin)
    else:
        (ok if sorted(plugins) == [plugin] else bad)(
            "hooks plugins=%s (fixture [%s])" % (sorted(plugins), plugin))
        got_events = plugins.get(plugin) or {}
        (ok if sorted(got_events) == sorted(events) else bad)(
            "hooks events=%s (fixture %s)" % (sorted(got_events), sorted(events)))
        entries = sum(len(v) for v in got_events.values() if isinstance(v, list))
        (ok if entries == want else bad)(
            "hooks entries=%s (fixture %s)" % (entries, want))

try:
    with open(hooks_text_path, encoding="utf-8") as fh:
        text_lines = fh.read().splitlines()
except OSError as err:
    print("UNMEASURED [%s] cannot read dump-hooks text: %s" % (section, err))
    sys.exit(2)

rows_out = [line.split("\t") for line in text_lines if line.startswith("plugin\t")]
if want == 0:
    (ok if not rows_out else bad)(
        "hooks text has no plugin rows (fixture: none); got %d" % len(rows_out))
else:
    plugin = rows["hooks"]["name"]
    events = rows["hooks"]["events"]
    (ok if len(rows_out) == want else bad)(
        "hooks text rows=%d (fixture %d)" % (len(rows_out), want))
    got_events = [row[2] for row in rows_out if len(row) > 2 and row[1] == plugin]
    (ok if sorted(got_events) == sorted(events) else bad)(
        "hooks text events=%s (fixture %s)" % (sorted(got_events), sorted(events)))
    malformed = [row for row in rows_out if len(row) < 5 or not row[4].strip()]
    (ok if not malformed else bad)(
        "hooks text rows carry a command field (%d malformed)" % len(malformed))

# The VERDICT is line 1 so a caller can read it without parsing the detail lines.
if problems:
    print("FAIL [%s] %d failure(s), %d ok" % (section, len(problems), len(ok_lines)))
    for line in ok_lines:
        print(line)
    for problem in problems:
        print("  %s" % problem)
    sys.exit(1)
print("PASS [%s] asserts=%d" % (section, len(ok_lines)))
for line in ok_lines:
    print(line)
sys.exit(0)
PY
}

# ------------------------------------------------------------------------------------------------
# make_root <dir> <plugin-name> — a `--plugin-dir` root with a readable manifest.
make_root() {
  mkdir -p "$1/.claude-plugin" || return 1
  printf '{"name":"%s"}\n' "$2" > "$1/.claude-plugin/plugin.json" || return 1
}

# The payload shapes the fixture's root header describes (file names are the fixture's).
add_skills() { # dir
  mkdir -p "$1/skills/probe-skill" &&
    printf -- '---\nname: probe-skill\n---\nprobe\n' > "$1/skills/probe-skill/SKILL.md"
}
add_commands() { # dir
  mkdir -p "$1/commands" &&
    printf -- '---\nname: probe-cmd\n---\nprobe\n' > "$1/commands/probe-cmd.md"
}
add_styles() { # dir
  mkdir -p "$1/output-styles" &&
    printf -- '---\nname: probe-style\n---\nprobe\n' > "$1/output-styles/probe-style.md"
}
add_hooks() { # dir
  mkdir -p "$1/hooks" &&
    cat > "$1/hooks/hooks.json" <<'JSON'
{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo SESSIONSTART-FIRED"}]}],"UserPromptSubmit":[{"hooks":[{"type":"command","command":"echo USERPROMPT-FIRED"}]}]}}
JSON
}

# build_roots <base> — one root per payload kind, named as the fixture's header names them.
build_roots() {
  local base="$1"
  mkdir -p "$base" || return 1
  make_root "$base/skillplug" skillplug && add_skills "$base/skillplug" || return 1
  make_root "$base/cmdplug" cmdplug && add_commands "$base/cmdplug" || return 1
  make_root "$base/hookplug" hookplug && add_hooks "$base/hookplug" || return 1
  make_root "$base/styleplug" styleplug && add_styles "$base/styleplug" || return 1
}

# ------------------------------------------------------------------------------------------------
# Scratch environment: one isolated HOME/JACK_CONFIG_DIR/TMPDIR/cwd. `env -i` means no ambient
# SAGE/gateway/retriever variable can reach the binary; no PROBE and no `-p` turn is ever started.
GATE_TMP=""
cleanup() { [ -n "$GATE_TMP" ] && rm -rf "$GATE_TMP"; }
trap cleanup EXIT

S_HOME="" S_CFG="" S_TMP="" S_CWD=""
make_scratch() {
  local base="$1"
  mkdir -p "$base/home" "$base/cfg" "$base/tmp" "$base/cwd" || return 1
  S_HOME="$base/home"; S_CFG="$base/cfg"; S_TMP="$base/tmp"; S_CWD="$base/cwd"
}

# run_dump <out> <root|-> <args...>
#   root `-` = no `--plugin-dir` at all (the E9 / layer-only launch).
run_dump() {
  local out="$1" root="$2"
  shift 2
  local -a args=()
  [ "$root" = "-" ] || args+=(--plugin-dir "$root")
  ( cd "$S_CWD" && timeout "$TIMEOUT" env -i PATH=/usr/bin:/bin \
      HOME="$S_HOME" JACK_CONFIG_DIR="$S_CFG" TMPDIR="$S_TMP" \
      "$BIN" "${args[@]}" "$@" ) >"$out" 2>"$out.err"
}

# dump_quartet <dir> <root|-> — the four dump surfaces, json + hooks text, into <dir>.
dump_quartet() {
  local dir="$1" root="$2" rc=0
  mkdir -p "$dir" || return 1
  run_dump "$dir/skills.json" "$root" --dump-skills --json || rc=1
  run_dump "$dir/commands.json" "$root" --dump-commands --json || rc=1
  run_dump "$dir/styles.json" "$root" --dump-output-styles --json || rc=1
  run_dump "$dir/hooks.json" "$root" --dump-hooks --json || rc=1
  run_dump "$dir/hooks.txt" "$root" --dump-hooks || rc=1
  return $rc
}

# of_kind <expfile> <section> — the kind a section's launch is about (empty = baseline).
of_kind() {
  awk -F'\t' -v s="$2" '$1==s && $4!="" {print $2; exit}' "$1"
}

# root_for_kind <rootsdir> <kind>
root_for_kind() {
  case "$2" in
    skills) echo "$1/skillplug" ;;
    commands) echo "$1/cmdplug" ;;
    hooks) echo "$1/hookplug" ;;
    output_styles) echo "$1/styleplug" ;;
    *) echo "" ;;
  esac
}

# ------------------------------------------------------------------------------------------------
do_gate() {
  [ -n "$BIN" ] || { echo "UNMEASURED: no binary — set JACK_BIN or pass --binary" >&2; return 2; }
  [ -x "$BIN" ] || { echo "UNMEASURED: no executable binary at '$BIN'" >&2; return 2; }
  [ -r "$FIXTURE" ] || { echo "UNMEASURED: no readable fixture at '$FIXTURE'" >&2; return 2; }
  echo "plugin-payload-kinds gate — $BIN"
  echo "fixture: $FIXTURE"

  local tmp exp sections section kind root dir out rc n
  tmp="$(mktemp -d)" || { echo "UNMEASURED: mktemp failed" >&2; return 2; }
  GATE_TMP="$tmp"
  exp="$tmp/expectations.tsv"
  if ! parse_fixture "$FIXTURE" >"$exp" 2>"$tmp/parse.err"; then
    cat "$tmp/parse.err" >&2
    echo "UNMEASURED: the fixture could not be parsed into expectations" >&2
    return 2
  fi
  make_scratch "$tmp/scratch" || { echo "UNMEASURED: scratch HOME/JACK_CONFIG_DIR not created" >&2; return 2; }
  build_roots "$tmp/roots" || { echo "UNMEASURED: could not build the fixture roots" >&2; return 2; }

  sections="$(awk -F'\t' '{print $1}' "$exp" | awk '!seen[$0]++')"
  local fails=0 unmeasured=0 ok_count=0 total=0
  for section in $sections; do
    kind="$(of_kind "$exp" "$section")"
    if [ -z "$kind" ]; then
      root="-"
    else
      root="$(root_for_kind "$tmp/roots" "$kind")"
    fi
    # A section that is about a kind we do not build is UNMEASURED, never skipped-green.
    if [ "$kind" != "" ] && [ "$root" = "" ]; then
      echo "  UNMEASURED: [$section] fixture names kind '$kind' this gate does not build" >&2
      unmeasured=$((unmeasured + 1))
      continue
    fi
    dir="$tmp/$section"
    if ! dump_quartet "$dir" "$root"; then
      echo "  FAIL: [$section] a dump surface exited non-zero:" >&2
      for f in skills commands styles hooks; do
        [ -s "$dir/$f.json.err" ] && sed 's/^/        /' "$dir/$f.json.err" >&2
      done
      [ -s "$dir/hooks.txt.err" ] && sed 's/^/        /' "$dir/hooks.txt.err" >&2
      fails=$((fails + 1))
      total=$((total + 1))
      continue
    fi
    out="$(verify_section "$exp" "$section" "$dir/skills.json" "$dir/commands.json" \
            "$dir/styles.json" "$dir/hooks.json" "$dir/hooks.txt")"
    rc=$?
    total=$((total + 1))
    case "$rc" in
      0) printf '%s\n' "$out" | head -1 | sed 's/^/  ok:   /' ;;
      2) printf '%s\n' "$out" | head -1 | sed 's/^/  UNMEASURED: /' >&2
         unmeasured=$((unmeasured + 1)) ;;
      *) printf '%s\n' "$out" | head -1 | sed 's/^/  FAIL: /' >&2
         printf '%s\n' "$out" | sed -n '2,$p' | sed 's/^/        /' >&2
         fails=$((fails + 1)) ;;
    esac
    n="$(printf '%s\n' "$out" | sed -n '1s/.*asserts=\([0-9][0-9]*\).*/\1/p')"
    [ -n "$n" ] && ok_count=$((ok_count + n))
  done

  if [ "$fails" -ne 0 ]; then
    echo "plugin-payload-kinds: SUMMARY sections=$total asserts=$ok_count verdict=FAIL" >&2
    echo "plugin-payload-kinds: FAIL — $fails section(s) diverged from $FIXTURE" >&2
    return 1
  fi
  if [ "$unmeasured" -ne 0 ]; then
    echo "plugin-payload-kinds: SUMMARY sections=$total asserts=$ok_count verdict=UNMEASURED measurements=$unmeasured" >&2
    echo "plugin-payload-kinds: UNMEASURED — $unmeasured section(s) produced no answer (empty != clean)" >&2
    return 2
  fi
  echo "plugin-payload-kinds: SUMMARY sections=$total asserts=$ok_count verdict=PASS"
  echo "plugin-payload-kinds: PASS — every payload kind is counted independently on its own dump surface"
  return 0
}

# ------------------------------------------------------------------------------------------------
# jq-free helpers for the self-test: read one value out of a dump JSON.
json_get() { # <file> <python-expression-on-`d`>
  python3 - "$1" "$2" <<'PY'
import json
import sys
try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        d = json.load(fh)
except Exception:
    print("__ERROR__")
    sys.exit(0)
try:
    print(eval(sys.argv[2], {"__builtins__": {}}, {"d": d}))
except Exception:
    print("__ERROR__")
PY
}

do_self_test() {
  local tmp fails=0 arms=0 out
  tmp="$(mktemp -d)"; GATE_TMP="$tmp"
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  # A self-test that cannot reach the real surfaces proves nothing.
  [ -n "$BIN" ] || { echo "UNMEASURED: no binary — set JACK_BIN or pass --binary" >&2; exit 2; }
  [ -x "$BIN" ] || { echo "UNMEASURED: no executable binary at '$BIN'" >&2; exit 2; }
  [ -r "$FIXTURE" ] || { echo "UNMEASURED: no readable fixture at '$FIXTURE'" >&2; exit 2; }

  local exp="$tmp/expectations.tsv"
  if ! parse_fixture "$FIXTURE" >"$exp" 2>"$tmp/parse.err"; then
    cat "$tmp/parse.err" >&2
    echo "UNMEASURED: the fixture could not be parsed into expectations" >&2
    exit 2
  fi
  make_scratch "$tmp/scratch" || { echo "UNMEASURED: scratch HOME/JACK_CONFIG_DIR not created" >&2; exit 2; }
  local roots="$tmp/roots"
  build_roots "$roots" || { echo "UNMEASURED: could not build the fixture roots" >&2; exit 2; }

  # ARM 1 — PLANTED NEGATIVE. A root whose payload dir was REMOVED: the manifest is still
  # readable (proved by its commands payload being counted), yet the missing skills dir must
  # contribute 0 — not an error, not a carried-over count.
  mkdir -p "$tmp/arms/cmdonly"
  make_root "$tmp/arms/cmdonly" cmdonly && add_commands "$tmp/arms/cmdonly"
  dump_quartet "$tmp/arms/cmdonly-d" "$tmp/arms/cmdonly"
  local got_skills got_cmds
  got_skills="$(json_get "$tmp/arms/cmdonly-d/skills.json" "d['counts']['plugin']")"
  got_cmds="$(json_get "$tmp/arms/cmdonly-d/commands.json" "d['commands']")"
  if [ "$got_skills" = "0" ] && [ "$got_cmds" = "['cmdonly:probe-cmd']" ]; then
    ok "planted-negative: removed skills/ counted 0 while the manifest was read (commands=1)"
  else
    bad "planted-negative: removed skills/ should stay 0 with commands read; got skills=$got_skills commands=$got_cmds"
  fi
  arms=$((arms + 1))

  # ARM 2 — INVERTED CONTROL on a REAL dump. The same E10 output that passes the fixture
  # expectation MUST fail a perturbed one (count+1). This is the fail path actually watched; the
  # expectation is a file, so no tree is touched.
  # The named section under test: the FIRST fixture section that counts a named payload kind.
  local e10
  e10="$(awk -F'\t' '$4!="" && $3>0 {print $1; exit}' "$exp")"
  local e10kind e10root
  e10kind="$(of_kind "$exp" "$e10")"
  e10root="$(root_for_kind "$roots" "$e10kind")"
  if [ -z "$e10" ] || [ -z "$e10root" ]; then
    bad "inverted-control: could not find a named section/root in the fixture"
  else
    dump_quartet "$tmp/inv" "$e10root"
    out="$(verify_section "$exp" "$e10" "$tmp/inv/skills.json" "$tmp/inv/commands.json" \
            "$tmp/inv/styles.json" "$tmp/inv/hooks.json" "$tmp/inv/hooks.txt")"
    if [ $? -eq 0 ]; then
      ok "inverted-control baseline: fixture expectation PASSES on the real $e10 dumps"
    else
      bad "inverted-control baseline: fixture expectation should pass on $e10 dumps"
      printf '%s\n' "$out" | sed 's/^/        /' >&2
    fi
    awk -F'\t' -v OFS='\t' -v s="$e10" \
      '$1==s && $2=="skills" && $3>0 { $3=$3+1 } {print}' "$exp" >"$tmp/perturbed.tsv"
    out="$(verify_section "$tmp/perturbed.tsv" "$e10" "$tmp/inv/skills.json" \
            "$tmp/inv/commands.json" "$tmp/inv/styles.json" "$tmp/inv/hooks.json" \
            "$tmp/inv/hooks.txt")"
    if [ $? -eq 1 ]; then
      ok "inverted-control: perturbed expectation (count+1) REDS on the same $e10 dumps"
    else
      bad "inverted-control: perturbed expectation did NOT red — the comparison cannot fail"
      printf '%s\n' "$out" | sed 's/^/        /' >&2
    fi
  fi
  arms=$((arms + 1))

  # ARM 3 — NO `--plugin-dir` IS BYTE-IDENTICAL to a root that declares no hooks. The documented
  # contract is at crates/jack-cli/src/dump.rs:446; a manifest-only root must not perturb layers.
  mkdir -p "$tmp/arms/manifestonly"
  make_root "$tmp/arms/manifestonly" manifestonly
  run_dump "$tmp/arms/hooks-layer.json" - --dump-hooks --json
  run_dump "$tmp/arms/hooks-root.json" "$tmp/arms/manifestonly" --dump-hooks --json
  run_dump "$tmp/arms/hooks-layer.txt" - --dump-hooks
  run_dump "$tmp/arms/hooks-root.txt" "$tmp/arms/manifestonly" --dump-hooks
  # The text form is legitimately EMPTY with no layers and no plugin rows, so only the JSON is
  # required non-empty (that is what proves the dumps ran rather than both failing to write).
  if [ -s "$tmp/arms/hooks-layer.json" ] && [ -s "$tmp/arms/hooks-root.json" ] &&
     cmp -s "$tmp/arms/hooks-layer.json" "$tmp/arms/hooks-root.json" &&
     cmp -s "$tmp/arms/hooks-layer.txt" "$tmp/arms/hooks-root.txt"; then
    ok "no-plugin-dir: hooks output byte-identical with a hookless root (json + text)"
  else
    bad "no-plugin-dir: a hookless --plugin-dir root changed the hooks output"
  fi
  arms=$((arms + 1))

  # ARM 4 — NO READABLE MANIFEST. A root with a payload but no `plugin.json` contributes nothing
  # (the E4 `plugin_name` None shape), even though the payload dir exists and is readable.
  mkdir -p "$tmp/arms/nomanifest"
  add_skills "$tmp/arms/nomanifest"
  dump_quartet "$tmp/arms/nomanifest-d" "$tmp/arms/nomanifest"
  got_skills="$(json_get "$tmp/arms/nomanifest-d/skills.json" "d['counts']['plugin']")"
  local got_names
  got_names="$(json_get "$tmp/arms/nomanifest-d/skills.json" "d['plugin']")"
  if [ "$got_skills" = "0" ] && [ "$got_names" = "[]" ]; then
    ok "no-manifest: a payload root without plugin.json contributes nothing"
  else
    bad "no-manifest: expected skills=0 names=[], got skills=$got_skills names=$got_names"
  fi
  arms=$((arms + 1))

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails arm(s) did not behave — arms=4 [planted-negative inverted-control no-plugin-dir no-manifest]" >&2
    exit 1
  fi
  echo "SELF-TEST PASS: arms=4 [planted-negative inverted-control no-plugin-dir no-manifest] binary=$BIN"
  return 0
}

if [ "$MODE" = self-test ]; then
  do_self_test
  exit $?
fi
do_gate
exit $?
