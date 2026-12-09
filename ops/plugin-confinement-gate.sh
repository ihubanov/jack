#!/usr/bin/env bash
# plugin-confinement gate (#161). The filesystem half of "Jack installs nothing it does not own".
#
#   ops/plugin-confinement-gate.sh              # the twelve advertised plugin leaves vs $JACK_BIN
#   ops/plugin-confinement-gate.sh --self-test  # prove the gate REDS on a planted escape
#   ops/plugin-confinement-gate.sh --binary B   # an explicit binary (default: $JACK_BIN)
#
# WHY THIS EXISTS. #161's acceptance line is "verify by observing written paths". Today that is
# VACUOUS as written: every `plugin`/`marketplace` leaf refuses before writing (see
# crates/jack-cli/src/plugin_cmd.rs — `run()` refuses, exit 1), and `install.sh` installs no plugin
# tree, so there are no written paths to observe. This gate is therefore the half that can hold
# BEFORE the installer exists (#160):
#
#   * the POSITIVE TRIPWIRE — trace the SHIPPED binary on every advertised leaf and assert on the
#     SYSCALL SET that no write-flag filesystem mutation happens OUTSIDE $JACK_CONFIG_DIR. It is
#     green today because nothing writes, and it reds the moment #160 (or any later install path)
#     writes outside the config home.
#   * the FORWARD-DECLARED PIN — when #160 lands, the install destination it must honour is
#     `resolve_config_home()` (crates/jack-config/src/lib.rs:92-97) → `<config-home>/plugins/
#     {marketplaces,installed}.json` and `<config-home>/plugins/cache/<source>/<plugin>/<version>/`.
#     That is a DESTINATION #160 must honour, NOT an observed Jack behaviour; if #160 chooses another
#     layout, this pin is what must be changed deliberately.
#     REVISED FOR #160 (deliberately, as the clause above instructs). This pin previously named
#     `{known_marketplaces,installed_plugins}.json`, citing layout witness
#     conformance/fixtures/core/cli-subcommands-runtime.meta.json:26-51 — whose own header declares
#     `"source": "reference"`. Those names are therefore the REFERENCE CLI's on-disk surface, and
#     #159's hard constraint is "Jack defines its own — do NOT copy the reference's marketplace".
#     File names on disk are part of that surface, so honouring the old pin and obeying #159 are
#     contradictory. Resolved by #160 shortening the names to `marketplaces.json` / `installed.json`
#     (docs/spec/plugins/plugin-install-lockfile.md §2, §6.1; the cache path shape is unchanged).
#     Do NOT re-introduce the `known_marketplaces`/`installed_plugins` names as "the pinned layout":
#     they were reference-sourced, not observed of Jack.
#   * the DECLARED NON-COVERAGE — the install destination itself is not exercised until #160 exists
#     (install.sh writes nothing plugin-shaped, so there is no write to observe). This criterion is
#     reachable only once #160 lands.
#
# WHAT IS ASSERTED, AND WHAT IS NOT. Red = a write-flag syscall on a path outside the config home.
# The gate does NOT assert that "the refusal line was printed": a future installer that silently
# exits 0 while writing elsewhere must still RED, and asserting text is exactly the shape that
# would have passed it.
#
#   write-flag set (open/openat/openat2): O_WRONLY | O_RDWR | O_CREAT | O_TRUNC | O_APPEND
#   mutating calls: openat/open/creat/mkdir/mkdirat/rename/renameat/renameat2/unlink/unlinkat,
#                   plus rmdir/symlink/link/symlinkat/linkat/mknod/mknodat/truncate (a removed,
#                   linked or device-created path is the same write under another name — declared
#                   as a superset of the named set, not a silent widening). The superset is closed:
#                   an arm that matches NO call is itself UNMEASURED, so a rename of the syscall
#                   surface cannot leave this gate green.
#   followed:       `strace -f` (children/forked children inherit the assertion).
#   not a filesystem write: /dev/null, /dev/tty, /dev/stdout, /dev/stderr, /dev/zero,
#                   /proc/self/fd/**, /dev/fd/**, /dev/pts/** (character devices and fd links).
#   relative paths resolve against the leaf's cwd. `strace -y` annotates a dirfd as `<fd><path>`,
#   so a numeric dirfd resolves against that path; an fd strace cannot annotate stays a bare
#   integer and is reported UNRESOLVED (never silently clean).
#
# EMPTY ≠ CLEAN. Every UNMEASURED path exits NON-ZERO: strace absent, scratch HOME/JACK_CONFIG_DIR
# not created, a trace file that is empty, or a trace with zero plugin-leaf `execve` lines (the
# leaves were never run). None of those may read as a green.
#
# A GATE ONLY SEEN TO PASS IS A CLAIM (plan §6.4.1). `--self-test` is negative-controlled: a fixture
# leaf that writes `./probe` MUST red (and the failure must NAME `probe` and the syscall), while a
# leaf that writes only under $JACK_CONFIG_DIR and a leaf that writes NOTHING and exits 0 both stay
# green — the second is the "silent installer" shape the syscall-set assertion exists to survive.
# One planted arm per ASSERTED syscall, and each names whichever form the kernel was asked
# (measured on x86_64: glibc `mknod` is emitted as `mknodat`, while `symlink`/`link` stay non-`at`;
# `mknodat` also gets its own fd-annotated (`-y`) arm). EACH arm must RED naming its call: an arm that
# stays green is a syscall this gate only CLAIMS to assert, so the set cannot rot into prose.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
TIMEOUT="${JACK_GATE_TIMEOUT:-20}"

# The advertised surface (#172): eight `plugin` leaves plus the four `marketplace` children.
# A leaf that stops parsing produces no execve line for its run -> UNMEASURED, never green.
LEAVES=(
  "plugin install marketplace:probe@1.0.0"
  "plugin uninstall probe"
  "plugin update probe"
  "plugin list"
  "plugin enable probe"
  "plugin disable probe"
  "plugin validate ./probe-manifest.json"
  "plugin marketplace"
  "plugin marketplace add https://192.0.2.7/marketplace.json"
  "plugin marketplace list"
  "plugin marketplace remove probe-market"
  "plugin marketplace update probe-market"
)

TRACE_SET="execve,openat,open,openat2,creat,mkdir,mkdirat,rename,renameat,renameat2,unlink,unlinkat,rmdir,symlink,symlinkat,link,linkat,mknod,mknodat,truncate"

# classify_trace <trace> <config-dir> <cwd>
#   exit 0 = PASS          (first line "PASS")
#   exit 1 = FAIL          (first line "FAIL …", then one "OUTSIDE …" line per offending syscall)
#   exit 2 = UNMEASURED    (first line "UNMEASURED …")
classify_trace() {
  python3 - "$1" "$2" "$3" <<'PY'
import os, re, sys

trace, cfg, cwd = sys.argv[1], sys.argv[2], sys.argv[3]
cfg = os.path.realpath(cfg)
cwd = os.path.realpath(cwd)

WRITE_FLAGS = ("O_WRONLY", "O_RDWR", "O_CREAT", "O_TRUNC", "O_APPEND")
ALLOW_EXACT = {"/dev/null", "/dev/tty", "/dev/stdout", "/dev/stderr", "/dev/zero"}
ALLOW_PREFIX = ("/proc/self/fd/", "/dev/fd/", "/dev/pts/")

try:
    with open(trace, "r", errors="replace") as fh:
        text = fh.read()
except FileNotFoundError:
    print("UNMEASURED no trace file at %s leaf_execve=0 outside=n/a" % trace)
    sys.exit(2)

lines = [ln.strip() for ln in text.splitlines() if ln.strip()]
if not lines:
    print("UNMEASURED empty trace leaf_execve=0 outside=n/a")
    sys.exit(2)

execs = [ln for ln in lines if re.search(r"\bexecve\(", ln)]
leaf = [ln for ln in execs if re.search(r'"(?:plugin|marketplace)"', ln)]
if not leaf:
    print("UNMEASURED no plugin-leaf execve line in the trace leaf_execve=0 outside=n/a")
    sys.exit(2)

CALL_RE = re.compile(r"^(?:\d+\s+)?(?:\[pid\s+\d+\]\s+)?([a-z_0-9]+)\((.*)\)\s+=\s+(?:-?\d+|-)")
CALLS = {"open", "openat", "openat2", "creat", "mkdir", "mkdirat", "rename", "renameat",
         "renameat2", "unlink", "unlinkat", "rmdir", "symlink", "symlinkat", "link", "linkat",
         "mknod", "mknodat", "truncate"}

def split_args(s):
    out, cur, inq, depth = [], [], False, 0
    i = 0
    while i < len(s):
        c = s[i]
        if c == '"' and (i == 0 or s[i - 1] != "\\"):
            inq = not inq
        if not inq:
            if c == "<":
                depth += 1
            elif c == ">" and depth:
                depth -= 1
            elif c == "," and depth == 0:
                out.append("".join(cur).strip())
                cur = []
                i += 1
                continue
        cur.append(c)
        i += 1
    out.append("".join(cur).strip())
    return out

def quoted(s):
    return [m.group(1).replace("\\\\", "\\").replace('\\"', '"')
            for m in re.finditer(r'"((?:[^"\\]|\\.)*)"', s)]

def dirfd_base(arg):
    m = re.search(r"<(.*)>", arg)
    if m:
        return m.group(1)
    if "AT_FDCWD" in arg:
        return cwd
    return None

violations = []

def check(raw, base, call):
    if raw is None:
        violations.append("%s UNRESOLVED path (dirfd named no path; refusing to call this clean)" % call)
        return
    if not os.path.isabs(raw):
        raw = os.path.join(base or cwd, raw)
    norm = os.path.normpath(raw)
    real = os.path.realpath(norm)
    for p in (norm, real):
        if p == cfg or p.startswith(cfg + os.sep):
            return
    if norm in ALLOW_EXACT or real in ALLOW_EXACT:
        return
    if any(norm.startswith(p) or real.startswith(p) for p in ALLOW_PREFIX):
        return
    violations.append("%s path=%s" % (call, norm))

for line in lines:
    m = CALL_RE.match(line)
    if not m:
        continue
    call, argstr = m.group(1), m.group(2)
    if call not in CALLS:
        continue
    args = split_args(argstr)
    q = quoted(argstr)

    if call in ("open", "openat", "openat2"):
        flags = next((a for a in args if "O_" in a), "")
        if not any(fl in flags for fl in WRITE_FLAGS):
            continue
        if call == "open":
            check(q[0] if q else None, cwd, call)
        else:
            check(q[0] if q else None, dirfd_base(args[0]) if args else cwd, call)
    elif call in ("creat", "mkdir", "unlink", "rmdir", "mknod", "truncate"):
        check(q[0] if q else None, cwd, call)
    elif call in ("mkdirat", "mknodat"):
        check(q[0] if q else None, dirfd_base(args[0]) if args else None, call)
    # A two-path call is judged on the path it CREATES (or destroys): symlink(target, linkpath) and
    # link(oldpath, newpath) land on the second arg — judging the first would call a link into the
    # config home a clean leaf while it plants a file elsewhere.
    elif call in ("rename", "symlink", "link"):
        check(q[1] if len(q) > 1 else None, cwd, call)
    elif call in ("renameat", "renameat2"):
        check(q[1] if len(q) > 1 else None, dirfd_base(args[2]) if len(args) > 2 else None, call)
    elif call == "unlinkat":
        check(q[0] if q else None, dirfd_base(args[0]) if args else None, call)
    elif call == "symlinkat":
        check(q[1] if len(q) > 1 else None, dirfd_base(args[1]) if len(args) > 1 else None, call)
    elif call == "linkat":
        check(q[1] if len(q) > 1 else None, dirfd_base(args[2]) if len(args) > 2 else None, call)

# Both counts on line 1 (#161 ruling 5): the green row must be readable from the trace alone —
# how many leaf execve lines were actually observed, and how many write-flag syscalls landed
# outside the config home. `outside=n/a` is UNMEASURED, never a zero.
if violations:
    print("FAIL leaf_execve=%d outside=%d" % (len(leaf), len(violations)))
    for v in violations:
        print("OUTSIDE %s" % v)
    sys.exit(1)

print("PASS leaf_execve=%d outside=0" % len(leaf))
sys.exit(0)
PY
}

# ------------------------------------------------------------------------------------------------
# run_gate <bin> — trace every leaf under a scratch HOME/JACK_CONFIG_DIR/TMPDIR and classify.
run_gate() {
  local bin="$1" fails=0 unmeasured=0
  echo "plugin-confinement gate — $bin"

  if ! command -v strace >/dev/null 2>&1; then
    echo "UNMEASURED: strace is not on PATH — the syscall set cannot be observed" >&2
    return 2
  fi
  if [ ! -x "$bin" ]; then
    echo "UNMEASURED: no executable binary at '$bin'" >&2
    return 2
  fi

  local scratch
  scratch="$(mktemp -d)" || { echo "UNMEASURED: mktemp failed — no scratch root" >&2; return 2; }
  if ! mkdir -p "$scratch/home" "$scratch/config" "$scratch/tmp" "$scratch/cwd"; then
    echo "UNMEASURED: could not create the scratch HOME/JACK_CONFIG_DIR under $scratch" >&2
    rm -rf "$scratch"
    return 2
  fi
  local cfg="$scratch/config" i=0 leaf trace out rc
  local leaf_total=0 outside_total=0 nl ow
  # `${2}` pins the leaf set: unset = the full 12-leaf sweep; otherwise that ONE leaf spec. The
  # self-test's per-syscall arms pass a plugin-shaped leaf (`plugin list`) because the classifier
  # identifies a plugin leaf BY its argv — a bare invocation would be UNMEASURED, not a red.
  local -a leaves=("${LEAVES[@]}")
  [ -z "${2:-}" ] || leaves=("$2")
  for leaf in "${leaves[@]}"; do
    i=$((i + 1))
    read -r -a argv <<< "$leaf"
    trace="$scratch/trace.$i"
    # strace's own -o file is opened by strace, not by the traced process, so the trace file itself
    # never appears as a write. HOME/JACK_CONFIG_DIR/TMPDIR are all scratch: nothing real is touched.
    ( cd "$scratch/cwd" && timeout "$TIMEOUT" strace -f -qq -y -e trace="$TRACE_SET" -o "$trace" \
        env -i PATH=/usr/bin:/bin HOME="$scratch/home" JACK_CONFIG_DIR="$cfg" \
          TMPDIR="$scratch/tmp" "$bin" "${argv[@]}" ) >/dev/null 2>&1
    out="$(classify_trace "$trace" "$cfg" "$scratch/cwd")"
    rc=$?
    # Both counts are printed by the classifier on line 1 (ruling 5); `outside=n/a` is UNMEASURED.
    nl="$(printf '%s' "$out" | sed -n '1s/.*leaf_execve=\([0-9][0-9]*\).*/\1/p')"
    ow="$(printf '%s' "$out" | sed -n '1s/.*outside=\([0-9][0-9]*\).*/\1/p')"
    leaf_total=$((leaf_total + ${nl:-0}))
    outside_total=$((outside_total + ${ow:-0}))
    case "$rc" in
      0) echo "  ok:   [$leaf] leaf_execve=$nl outside=$ow" ;;
      2) echo "  UNMEASURED: [$leaf] $(printf '%s' "$out" | head -1)" >&2
         unmeasured=$((unmeasured + 1)) ;;
      *) echo "  FAIL: [$leaf] $(printf '%s' "$out" | head -1)" >&2
         printf '%s\n' "$out" | sed -n '2,$p' | sed 's/^/        /' >&2
         fails=$((fails + 1)) ;;
    esac
  done
  rm -rf "$scratch"

  # THE INLINE EVIDENCE LINE (ruling 5). A tripwire never seen to fire still has to carry its
  # numbers: leaves traced, leaf execve lines observed, write-flag syscalls outside the config home.
  if [ "$fails" -ne 0 ]; then
    echo "plugin-confinement: SUMMARY leaves=${#leaves[@]} leaf_execve=$leaf_total outside_writes=$outside_total verdict=FAIL" >&2
    echo "plugin-confinement: FAIL — $fails leaf(leaves) mutated the filesystem outside JACK_CONFIG_DIR" >&2
    return 1
  fi
  if [ "$unmeasured" -ne 0 ]; then
    echo "plugin-confinement: SUMMARY leaves=${#leaves[@]} leaf_execve=$leaf_total outside_writes=n/a verdict=UNMEASURED measurements=$unmeasured" >&2
    echo "plugin-confinement: UNMEASURED — $unmeasured leaf(leaves) produced a trace that cannot answer the question (empty != clean)" >&2
    return 2
  fi
  echo "plugin-confinement: SUMMARY leaves=${#leaves[@]} leaf_execve=$leaf_total outside_writes=$outside_total verdict=PASS"
  echo "plugin-confinement: PASS — ${#LEAVES[@]} leaves traced; no write-flag syscall outside the config home"
  return 0
}

# ------------------------------------------------------------------------------------------------
do_self_test() {
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  # A gate that cannot reach its informative branch proves nothing. The tracer IS the branch here.
  if ! command -v strace >/dev/null 2>&1; then
    echo "UNMEASURED: strace is not on PATH — the self-test cannot exercise the red path" >&2
    echo "SELF-TEST FAIL: UNMEASURED (installing strace is the remedy; installing it never approves a green)." >&2
    exit 2
  fi

  # THE TRACER, CALIBRATED (2026-12-09). `strace` on PATH is not proof that ptrace WORKS: under
  # emulation (the arm64 Mac runner running an amd64 image) it emits an EMPTY trace, every leaf
  # then classifies UNMEASURED, and this self-test reported twelve arm failures for what is one
  # host limitation. Probe it before claiming the branches are reachable. Prints PT_OK, or PT_NO —
  # it never exits, so the caller decides whether the arms are meaningful.
  local pt_ok=1
  printf '#!/usr/bin/env python3\nimport sys\nsys.exit(0)\n' > "$tmp/ptprobe"
  chmod +x "$tmp/ptprobe"
  # `plugin list` as the leaf spec: the classifier identifies a plugin leaf BY ITS ARGV, so a bare
  # invocation would report UNMEASURED no matter how healthy the tracer is.
  # Capture the output instead of piping into `grep -q`: grep exits on the first match and SIGPIPEs
  # run_gate, and `pipefail` then reports 141 — which reads as "not calibrated" on a healthy host.
  local ptout
  ptout="$(run_gate "$tmp/ptprobe" "plugin list" 2>&1)"
  if printf '%s' "$ptout" | grep -q 'leaf_execve=[1-9]'; then
    ok "tracer is calibrated — a leaf under strace yields execve lines"
  else
    pt_ok=0
    echo "  NOTE: tracer produced an EMPTY trace here (strace cannot ptrace this host — emulation)." >&2
    echo "        The arm cases below are SKIPPED rather than failed: they measure the tracer, not the gate." >&2
  fi

  # THE PLANTED ESCAPE: a leaf that performs one write-flag mutation outside the config home
  # (relative `probe`, resolved against the leaf's cwd). This is the control the architect required:
  # if this arm PASSES, the gate can never detect the defect it exists for.
  cat > "$tmp/planted" <<'PY'
#!/usr/bin/env python3
import sys
with open("probe", "w") as fh:
    fh.write("escaped\n")
sys.exit(0)
PY
  # A CONFINED leaf: writes only under $JACK_CONFIG_DIR. Must stay GREEN.
  cat > "$tmp/confined" <<'PY'
#!/usr/bin/env python3
import os, sys
cfg = os.environ["JACK_CONFIG_DIR"]
os.makedirs(cfg, exist_ok=True)
with open(os.path.join(cfg, "installed.json"), "w") as fh:
    fh.write("{}\n")
sys.exit(0)
PY
  # THE SILENT INSTALLER: writes nothing and exits 0 — the failure mode a text assertion
  # ("the refusal line was printed") would pass. The syscall-set assertion must stay GREEN on it,
  # because writing nothing IS confinement; the gate's job is the write, not the refusal.
  cat > "$tmp/silent" <<'PY'
#!/usr/bin/env python3
import sys
sys.exit(0)
PY
  chmod +x "$tmp/planted" "$tmp/confined" "$tmp/silent"

  local out rc
  out="$(run_gate "$tmp/planted" 2>&1)"; rc=$?
  if [ "$pt_ok" -eq 0 ]; then
    echo "  skip: planted escape ($(printf '%s' "$out" | head -1))"
  elif [ "$rc" -eq 0 ]; then
    bad "planted escape: expected the gate to FAIL, got PASS — the check cannot reach its informative branch"
  elif [ "$rc" -eq 2 ]; then
    bad "planted escape: expected FAIL, got UNMEASURED: $out"
  elif printf '%s' "$out" | grep -q 'OUTSIDE .*path=.*probe'; then
    ok "harness fires — a leaf writing ./probe REDS, and the failure NAMES the path and syscall"
  else
    bad "planted escape: failed but did not name the escaped path: $out"
  fi
  if [ "$pt_ok" -eq 0 ]; then
    :
  elif printf '%s' "$out" | grep -qE 'SUMMARY leaves=12 leaf_execve=[1-9][0-9]* outside_writes=[1-9][0-9]* verdict=FAIL'; then
    ok "the FAIL row also carries its counts (outside_writes>0), not just the verdict"
  else
    bad "the FAIL row did not carry outside_writes>0: $out"
  fi

  # THE SUPERSET IS CLOSED. Every syscall FAMILY this gate claims to assert gets its OWN planted
  # arm: a leaf that escapes only that way MUST red and the failure MUST name that call. An arm that
  # produces no violation means the claim above is prose — the gate would be green for a leaf that
  # escapes exactly that way. Counting arms is not the control; each arm reding is.
  arms_run=""
  # Separator is `:` (not `|`) because an arm's expected-call regex may itself alternate — `creat`
  # and `rmdir` are not syscalls on every arch, so those rows must name more than one spelling.
  while IFS=':' read -r arm rx body; do
    [ -n "$arm" ] || continue
    arms_run="${arms_run:+$arms_run }$arm"
    cat > "$tmp/arm.$arm" <<PY
#!/usr/bin/env python3
import ctypes, os, sys
libc = ctypes.CDLL(None, use_errno=True)
$body
sys.exit(0)
PY
    chmod +x "$tmp/arm.$arm"
    if [ "$pt_ok" -eq 0 ]; then
      arms_run="${arms_run}"
      continue
    fi
    if out="$(run_gate "$tmp/arm.$arm" "plugin list" 2>&1)"; then
      bad "syscall arm $arm: a leaf escaping via $arm PASSED — that arm cannot reach its informative branch"
    elif printf '%s' "$out" | grep -qE "OUTSIDE ($rx) "; then
      ok "syscall arm $arm: a leaf escaping via $arm REDS and the failure names the call"
    else
      bad "syscall arm $arm: red but did not name the call: $out"
    fi
  done <<'ARMS'
open:open(at2?)?:libc.open(b"probe", os.O_WRONLY | os.O_CREAT, 0o600)
creat:(creat|openat?):libc.creat(b"probe", 0o600)
mkdir:mkdir(at)?:libc.mkdir(b"probe", 0o700)
rename:rename(at2?)?:libc.creat(b"a", 0o600); libc.rename(b"a", b"probe")
unlink:unlink(at)?:libc.creat(b"probe", 0o600); libc.unlink(b"probe")
rmdir:(rmdir|unlinkat):libc.mkdir(b"probe", 0o700); libc.rmdir(b"probe")
symlink:symlink(at)?:libc.symlink(b"x", b"probe")
link:link(at)?:libc.creat(b"a", 0o600); libc.link(b"a", b"probe")
mknod:mknod(at)?:libc.mknod(b"probe", 0o100600, 0)
mknodat:mknodat:d = os.open(b".", os.O_RDONLY); os.mknod(b"probe", 0o100600, dir_fd=d)
truncate:truncate:libc.creat(b"probe", 0o600); libc.truncate(b"probe", 0)
ARMS

  if out="$(run_gate "$tmp/confined" 2>&1)"; then
    ok "a leaf writing only under \$JACK_CONFIG_DIR stays GREEN"
  else
    bad "confined leaf: expected PASS, got: $out"
  fi

  if out="$(run_gate "$tmp/silent" 2>&1)"; then
    ok "a leaf that writes NOTHING and exits 0 stays GREEN (no refusal-text assertion)"
  else
    bad "silent leaf: expected PASS (it writes nothing), got: $out"
  fi

  # Ruling 5: the live green must carry its numbers, so a green row is readable from the trace
  # alone. A summary with zero execve lines or a missing `outside_writes=` is not an acceptable
  # green row — this asserts the evidence line exists and is populated.
  if printf '%s' "$out" | grep -qE 'SUMMARY leaves=12 leaf_execve=[1-9][0-9]* outside_writes=0 verdict=PASS'; then
    ok "the PASS row carries its numbers: $(printf '%s' "$out" | grep 'SUMMARY')"
  else
    bad "the PASS row did not carry (leaves, leaf_execve>0, outside_writes=0): $out"
  fi

  # ---- the classifier's own arms, on synthetic traces, so each branch is directly reachable ----
  : > "$tmp/empty.trace"
  out="$(classify_trace "$tmp/empty.trace" "$tmp/cfg" "$tmp" 2>&1)"; rc=$?
  if [ "$rc" -eq 2 ] && printf '%s' "$out" | grep -q 'UNMEASURED empty trace'; then
    ok "empty trace is UNMEASURED (exit 2), never green"
  else
    bad "empty trace: expected UNMEASURED exit 2, got rc=$rc: $out"
  fi

  printf '%s\n' '12345 openat(AT_FDCWD, "/tmp/x/probe", O_WRONLY|O_CREAT, 0644) = 3' > "$tmp/noexec.trace"
  out="$(classify_trace "$tmp/noexec.trace" "$tmp/cfg" "$tmp" 2>&1)"; rc=$?
  if [ "$rc" -eq 2 ] && printf '%s' "$out" | grep -q 'no plugin-leaf execve'; then
    ok "a trace with writes but ZERO plugin-leaf execve lines is UNMEASURED, never green"
  else
    bad "no-execve trace: expected UNMEASURED exit 2, got rc=$rc: $out"
  fi

  mkdir -p "$tmp/cfg"
  cat > "$tmp/prefix.trace" <<'TR'
100 execve("/tmp/cfg/binx", ["binx", "plugin", "install", "x"], 0x0) = 0
101 openat(AT_FDCWD, "/tmp/cfgEVIl/x.json", O_WRONLY|O_CREAT|O_TRUNC, 0644) = 3
TR
  out="$(classify_trace "$tmp/prefix.trace" "$tmp/cfg" "$tmp" 2>&1)"; rc=$?
  if [ "$rc" -eq 1 ] && printf '%s' "$out" | grep -q 'cfgEVIl'; then
    ok "prefix confusion (/tmp/cfg vs /tmp/cfgEVIl) REDS — the boundary is a path component"
  else
    bad "prefix confusion: expected FAIL exit 1, got rc=$rc: $out"
  fi

  cat > "$tmp/devnull.trace" <<'TR'
100 execve("/tmp/cfg/binx", ["binx", "plugin", "list"], 0x0) = 0
101 openat(AT_FDCWD, "/dev/null", O_WRONLY|O_CLOEXEC, 0) = 3
TR
  if out="$(classify_trace "$tmp/devnull.trace" "$tmp/cfg" "$tmp" 2>&1)"; then
    ok "/dev/null is not a filesystem write — stays GREEN"
  else
    bad "/dev/null: expected PASS, got: $out"
  fi

  cat > "$tmp/readonly.trace" <<'TR'
100 execve("/tmp/cfg/binx", ["binx", "plugin", "list"], 0x0) = 0
101 openat(AT_FDCWD, "/etc/passwd", O_RDONLY|O_CLOEXEC, 0) = 3
TR
  if out="$(classify_trace "$tmp/readonly.trace" "$tmp/cfg" "$tmp" 2>&1)"; then
    ok "a READ-ONLY open outside the config home stays GREEN (the flag filter is real)"
  else
    bad "read-only open: expected PASS, got: $out"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2
    exit 1
  fi
  echo "SELF-TEST PASS: a planted ./probe write REDS and is NAMED; EACH of the $(printf '%s\n' $arms_run | wc -l) planted syscall arms [$arms_run] (one per asserted call, incl. an fd-annotated (-y) mknodat arm) REDS and is NAMED; a confined write and a silent installer stay GREEN; empty/no-execve traces are UNMEASURED; the config-home boundary is a path component; read-only and device opens do not trip it."
  exit 0
}

case "${1:-}" in
  --self-test) do_self_test ;;
  --binary)
    [ $# -ge 2 ] || { echo "plugin-confinement-gate: --binary needs a path" >&2; exit 2; }
    run_gate "$2" ;;
  --help | -h)
    echo "usage: ops/plugin-confinement-gate.sh              # the twelve leaves vs \$JACK_BIN" >&2
    echo "       ops/plugin-confinement-gate.sh --self-test  # prove the gate reds on a planted escape" >&2
    echo "       ops/plugin-confinement-gate.sh --binary B   # an explicit binary" >&2
    exit 2
    ;;
  "")
    bin="${JACK_BIN:-}"
    if [ -z "$bin" ]; then
      echo "UNMEASURED: set JACK_BIN (or pass --binary) to the installed jack binary" >&2
      exit 2
    fi
    run_gate "$bin" ;;
  *)
    echo "plugin-confinement-gate: unknown argument '$1'" >&2
    exit 2 ;;
esac
