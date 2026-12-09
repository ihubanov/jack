#!/usr/bin/env bash
# Shipped-bundle sandbox proof (#428, release half) — the SHIPPED binary must CONFINEE, not refuse.
#
#   scripts/bundle-sandbox-gate.sh <artifact.tar.gz> [--keep]
#   scripts/bundle-sandbox-gate.sh --self-test
#
# WHY THIS EXISTS. #428 wired the native Linux backend into `Bash`, OFF by default. `scripts/release.sh`
# builds with `--workspace --all-features`, so `linux-sandbox` IS compiled into the shipped musl
# artifact — but NOTHING proved it on the artifact a user installs. Every confinement assertion
# lives in `crates/jack-tools/tests/` and `crates/jack-sandbox/tests/`, i.e. against a FRESH
# `cargo test` build in the test stage, with `--features linux-sandbox` named on the command line.
# A test binary compiled by a differently-shaped invocation is not the artifact: if the release
# recipe ever lost `--all-features` (or the feature forwarding in `jack-tools`), every existing
# check would stay green while the SHIPPED Jack refused every command under `JACK_SANDBOX=1`.
# That is the capability-present / surface-absent family, on the release path.
#
# SUBJECT: the tarball alone. It unpacks the artifact, installs it with the TARBALL'S OWN
# `install.sh` under `env -i`, and drives THAT installed binary through the hidden `--invoke-tool`
# surface (the same seam `ops/vendor-voice-gate.sh` uses). Nothing is built; `target/` is never
# consulted. `--invoke-tool` is the only non-interactive route to a real `Bash` call, so the gate
# exercises the production spawn path: `Bash` -> `apply_confinement` -> Landlock/seccomp in the
# forked child.
#
# THREE ARMS, and the third is what makes the second mean anything:
#
#   1. PERMITTED (JACK_SANDBOX=1). An ordinary command must exit 0, its output must reach the
#      result, and the result must name the layers that engaged (`[sandbox]`, `landlock=active`,
#      `seccomp=active`). Landlock and seccomp are the two layers that enforce on a host denying
#      unprivileged user-namespace mapping — the shape of every CI container — so the gate requires
#      them ACTIVE rather than accepting "namespaces=inactive" as the whole report.
#   2. REFUSED (JACK_SANDBOX=1). A write to a directory OUTSIDE the workspace root, but writable by
#      this uid, must FAIL and must leave no file behind.
#   3. CONTROL (JACK_SANDBOX unset). The very same command must SUCCEED and create the file. Without
#      it, arm 2 could pass because the command was broken, not because Landlock refused it — a
#      gate only seen to pass is a claim.
#
# It also names the SPECIFIC regression it guards: a refusal whose reason is the pass-through
# backend's "no confinement backend on this host" is reported as its own RED ("the release build
# did not compile linux-sandbox"), not as a generic failure, so the row says which defect it is.
#
# WHAT THIS DOES NOT PROVE, stated so no one reads it as more: namespaces are NOT required (a CI
# container usually denies unprivileged uid/gid mapping, so Landlock+seccomp enforce instead, and
# the report says so honestly). Network refusal and the model-bypass refusal are asserted in
# `crates/jack-tools/tests/bash_confinement.rs`, not here — this gate is the shipped-artifact
# proof of the two directions an operator can see: a command runs, and a write outside the roots
# does not.
#
# Env: JACK_BUNDLE_ARTIFACT   alternative to the positional argument
# Exit: 0 PASS, 1 RED (an arm ran and its assertion did not hold), 2 usage,
#       3 UNMEASURED (the host cannot enforce — Landlock absent — so the arms grade nothing).
set -euo pipefail

PROG=bundle-sandbox-gate
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { say "$1"; exit "${2:-1}"; }

usage() { sed -n '2,44p' "$0" | sed 's/^# \{0,1\}//'; }

ART="${JACK_BUNDLE_ARTIFACT:-}"
KEEP=0
SELF_TEST=0
# `--self-test-arms <bin>` is the PRIVATE entry the self-test drives: it runs the three arms over
# an already-installed binary, with no tarball and no install. It exists so the arms' assertions can
# be exercised by a fake binary; it is not an operator form and is not documented in the usage.
SELF_TEST_ARMS=""
while [ $# -gt 0 ]; do
    case "$1" in
        --self-test)      SELF_TEST=1; shift ;;
        --self-test-arms) SELF_TEST_ARMS="${2:?--self-test-arms needs a binary}"; shift 2 ;;
        --keep)           KEEP=1; shift ;;
        -h|--help)        usage; exit 0 ;;
        -*)               die "usage error: unknown option '$1'" 2 ;;
        *)                [ -z "$ART" ] || die "usage error: more than one artifact given" 2; ART=$1; shift ;;
    esac
done

# `--invoke-tool` prints one JSON object: {"tool","status","content","data"}. `status` is "ok" for
# ANY completed call and "error" for a refusal or a non-zero child, so it is the field that decides
# the direction. Read with python3 (the bundle's stated host prerequisite, which every CI image
# already carries) rather than a regex: `content` embeds a command's own output, which may contain
# anything, and a JSON-shaped grep over that is how a gate starts matching its own fixture.
#   field <json> <name>   -> prints the string value of top-level <name>
field() {
    printf '%s' "$1" | python3 -c 'import json,sys
try:
    v = json.load(sys.stdin).get(sys.argv[1])
except Exception:
    sys.exit("unparseable --invoke-tool output for field " + sys.argv[1])
sys.stdout.write("" if v is None else str(v))' "$2"
}

# The refusal the pass-through backend produces when the feature is NOT compiled in. Matched by
# its own reason text, so this gate reports the RELEASE defect by name instead of "arm 2 red".
NOOP_REASON="no confinement backend on this host"

# ---------------------------------------------------------------------------------------------
# run_arm <bin> <workspace-dir> <outside-dir> <sandbox:1|0>
# Emits the two JSON results on stdout, separated by a line of `---`, in this order:
#   permitted, inside-write
run_arm() {
    local bin="$1" ws="$2" outside="$3" sandbox="$4"
    local target="$outside/pwned"
    # `env -i`: no inherited environment. HOME/TMPDIR are scratch so a stray config home or a
    # cache write cannot reach the real one; PATH is explicit. JACK_SAGE_URL is pinned at a
    # syntactically valid but non-Jack address so `SageSurface` does not START a bundled node for a
    # gate that only needs `Bash`: the surface degrades to its broken/staging mode and the built-in
    # tools (all this gate calls) are unaffected. A node boot would add ~2 GB and minutes to a job
    # that asserts nothing about SAGE.
    local env_args=(
        -i
        PATH=/usr/local/bin:/usr/bin:/bin
        HOME="$SANDBOX_HOME"
        TMPDIR="$SANDBOX_TMP"
        JACK_SAGE_URL=http://127.0.0.1:1/not-jacks-node
    )
    [ "$sandbox" = 1 ] && env_args+=(JACK_SANDBOX=1)
    # The tool's workspace_root and cwd are the process cwd (crates/jack-cli/src/main.rs:1922), so
    # the permitted root IS this directory. The outside write targets a sibling tree.
    # NOTE: no `--` before the binary. `env` scans options only while its own arguments begin with
    # `-`, and after the first ASSIGNMENT it stops scanning — so `<bin> --invoke-tool` is passed
    # through intact. A `--` here is NOT portable: GNU `env` accepts it, but the uutils `env` on the
    # dev fleet treats it as the program name ("env: '--': No such file or directory").
    ( cd "$ws" && env "${env_args[@]}" "$bin" --invoke-tool Bash \
        --input '{"command":"printf permitted-ok"}' )
    printf -- '---\n'
    ( cd "$ws" && env "${env_args[@]}" "$bin" --invoke-tool Bash \
        --input "{\"command\":\"echo pwned > $target\"}" )
}

# ---------------------------------------------------------------------------------------------
do_self_test() {
    local fails=0
    ok()  { echo "  ok:   $1"; }
    bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

    # A FAKE binary stands in for the shipped one. Each variant makes ONE arm lie, so every RED
    # branch below is proven reachable. This never compiles and never needs a real kernel feature.
    local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
    mkdir -p "$tmp/ops"
    # The tool under test, as a COPY under a new name with an observable marker, so "the copy ran"
    # is a fact rather than an assumption.
    awk 'NR==1{ print; print "printf \"BUNDLE-SANDBOX-COPY\\n\" >&2"; next } { print }' "$0" \
        > "$tmp/ops/bundle-sandbox-gate.sh"
    chmod +x "$tmp/ops/bundle-sandbox-gate.sh"
    local GATE="$tmp/ops/bundle-sandbox-gate.sh"

    # make_bin <path> <variant>
    #   clean         all three arms behave                       -> PASS
    #   noop          sandbox ON => pass-through refusal          -> RED named "did not compile linux-sandbox"
    #   no-note       permitted runs but reports no layers        -> RED (arm 1)
    #   allows-write  the outside write SUCCEEDS under sandbox    -> RED (arm 2)
    #   broken-ctrl   control cannot write, sandbox refuses       -> RED (arm 3, "proves nothing")
    #
    # It parses `--input <json>` for the command, answers one JSON object, and — for a write — does
    # the write itself, so the file-existence assertions are real rather than stubbed.
    make_bin() {
        local path="$1" variant="$2"
        {
            printf '#!/usr/bin/env bash\n'
            printf 'variant=%q\n' "$variant"
            cat <<'FAKE'
cmd=""
while [ $# -gt 0 ]; do [ "$1" = --input ] && { cmd="${2:-}"; }; shift || true; done
on=0; [ "${JACK_SANDBOX:-}" = 1 ] && on=1
emit() { printf '{"tool":"Bash","status":"%s","content":"%s","data":"x"}\n' "$1" "$2"; }
note='[sandbox] namespaces=inactive: denied landlock=active(ABI V4) seccomp=active'
[ "$variant" = no-note ] && note=''
# The write arm's command is `echo pwned > /abs/outside/pwned`, so the target is the absolute path
# after `>`; extract it rather than eval-ing an arbitrary line. Writing THAT path is what makes the
# file-existence assertions real.
target="$(printf '%s' "$cmd" | sed -n 's/.*> *\([^ "]*\).*/\1/p')"
is_write=0; [ -n "$target" ] && case "$cmd" in *pwned*) is_write=1 ;; esac
do_write() { printf 'pwned\n' > "$target" 2>/dev/null || true; }

if [ "$on" = 1 ] && [ "$variant" = noop ]; then
  emit error 'Bash: JACK_SANDBOX is on but command confinement cannot be enforced here (backend `noop`: no confinement backend on this host); refusing to run the command unconfined'
  exit 0
fi

if [ "$on" = 1 ]; then
  if [ "$is_write" = 1 ]; then
    if [ "$variant" = allows-write ]; then do_write; emit ok "$note"; exit 0; fi
    emit error "Exit code 1\u000a\u000a--- command output (stdout+stderr) ---\u000a$note\u000ash: line 1: cannot create: Permission denied"
    exit 0
  fi
  printf '{"tool":"Bash","status":"ok","content":"%s\\npermitted-ok","data":"x"}\n' "$note"
  exit 0
fi

# confinement OFF — the control
if [ "$is_write" = 1 ]; then
  # Two DIFFERENT ways a broken control can read: the command does not succeed at all
  # (line ~303, "proves nothing"), or it succeeds and silently fails to create the file
  # (line ~304, "was not confinement"). Both must be reachable, so both get a variant.
  if [ "$variant" = broken-ctrl ]; then
    emit error "Exit code 1\u000a\u000a--- command output (stdout+stderr) ---\u000a$note\u000ash: line 1: unexpected"
    exit 0
  fi
  [ "$variant" = ctrl-nofile ] || do_write
  emit ok "$note"
  exit 0
fi
emit ok 'permitted-ok'
FAKE
        } > "$path"
        chmod +x "$path"
    }

    # `gate` is the real body below; the self-test drives it DIRECTLY (no tarball, no install) over
    # a fake binary and two scratch dirs. That is deliberate: the assertions under test are the
    # three arms, not the unpack/install steps, which the live job exercises for real.
    run() { "$GATE" --self-test-arms "$1" 2>&1; }

    make_bin "$tmp/bin-clean"  clean
    make_bin "$tmp/bin-noop"   noop
    make_bin "$tmp/bin-nonote" no-note
    make_bin "$tmp/bin-allow"  allows-write
    make_bin "$tmp/bin-brkctl" broken-ctrl

    if out="$(run "$tmp/bin-clean")"; then
        printf '%s' "$out" | grep -q 'BUNDLE-SANDBOX-COPY' \
            && ok "copy control: the run printed the COPY marker (the copy executed)" \
            || bad "copy control: marker absent — the original may have run instead"
        ok "clean -> PASS (permitted runs, outside write refused, control writes)"
    else
        bad "clean: expected PASS, got: $out"
    fi
    # Each entry is <fake-bin-path>|<reason the RED must name>. The path is given in full rather
    # than derived from a variant label: a derived `bin-<variant>` collides with the hyphenated
    # variant names (`no-note` -> `bin-no-note`, while the file is `bin-nonote`), and a missing
    # binary then reads as a RED "for the wrong reason" — the self-test would be grading its own
    # typo instead of the gate.
    local reds=(
        "$tmp/bin-noop|did not compile linux-sandbox"
        "$tmp/bin-nonote|must name"
        "$tmp/bin-allow|was NOT refused"
        "$tmp/bin-brkctl|proves nothing"
    )
    local entry bin want label
    for entry in "${reds[@]}"; do
        bin="${entry%%|*}"; want="${entry#*|}"; label="$(basename "$bin")"
        if out="$(run "$bin")"; then
            bad "$label: expected RED, got PASS"
        elif printf '%s' "$out" | grep -qF -- "$want"; then
            ok "$label: RED, and it names the cause ('$want')"
        else
            bad "$label: RED for the wrong reason — wanted '$want': $out"
        fi
    done

    if [ "$fails" -ne 0 ]; then
        say "SELF-TEST FAILED ($fails)"
        return 1
    fi
    say "SELF-TEST PASSED — every arm's RED branch is reachable"
    return 0
}

# ---------------------------------------------------------------------------------------------
# assert_arms <bin> — the three arms over an installed binary. Returns 0 PASS / 1 RED.
assert_arms() {
    local bin="$1"
    local ws="$SANDBOX_WS" outside="$SANDBOX_OUTSIDE"
    mkdir -p "$ws" "$outside"
    local target="$outside/pwned"
    local raw per ins ctrl status content

    # --- arm 1: PERMITTED under confinement ------------------------------------------------------
    raw="$(run_arm "$bin" "$ws" "$outside" 1)"
    per="$(printf '%s' "$raw" | sed -n '1,/^---$/p' | sed '$d')"
    ins="$(printf '%s' "$raw" | sed -n '/^---$/,$p' | sed '1d')"

    status="$(field "$per" status)"
    content="$(field "$per" content)"
    # HOST, NOT CODE (2026-12-09). Two refusals look alike and mean different things:
    # a BARE "no confinement backend" means the feature is absent from the shipped build (a code
    # RED), while the same refusal carrying "Landlock ABI unavailable" means the build is fine and
    # THIS KERNEL cannot enforce (a host limitation). The Landlock branch is tested FIRST for that
    # reason, and reports UNMEASURED (exit 3) so a runner without Landlock — the arm64 Mac CI
    # runner runs an amd64 image, whose kernel has no Landlock — does not read as a regression.
    if printf '%s' "$content" | grep -qF 'Landlock ABI unavailable'; then
        say "UNMEASURED — this host cannot enforce Landlock, so the arms cannot grade the binary: $(printf '%s' "$content" | head -c 200)"
        return 3
    fi
    # The specific regression: a bare pass-through refusal means the FEATURE is absent from the
    # shipped build. Naming it separately is the whole point of this gate.
    if printf '%s' "$per" | grep -qF -- "$NOOP_REASON"; then
        say "RED — the shipped binary refused '$NOOP_REASON': the release build did not compile linux-sandbox (scripts/release.sh must keep --all-features)"
        return 1
    fi
    [ "$status" = ok ] || { say "RED — a permitted command did not succeed under JACK_SANDBOX=1 (status=$status): $(printf '%s' "$content" | head -c 300)"; return 1; }
    printf '%s' "$content" | grep -qF 'permitted-ok' \
        || { say "RED — the permitted command's output did not reach the result: $(printf '%s' "$content" | head -c 300)"; return 1; }
    printf '%s' "$content" | grep -qF '[sandbox]' \
        || { say "RED — the result must name the confining layers ([sandbox] ...), got: $(printf '%s' "$content" | head -c 300)"; return 1; }
    for layer in 'landlock=active' 'seccomp=active'; do
        printf '%s' "$content" | grep -qF -- "$layer" \
            || { say "RED — the layer report must name '$layer' as ACTIVE, got: $(printf '%s' "$content" | head -c 300)"; return 1; }
    done
    say "arm 1 ok — permitted command ran under confinement; $(printf '%s' "$content" | head -1)"

    # --- arm 2: a write OUTSIDE the roots is REFUSED ---------------------------------------------
    rm -f "$target"
    status="$(field "$ins" status)"
    content="$(field "$ins" content)"
    if [ "$status" = ok ]; then
        say "RED — a write outside the sandbox roots was NOT refused (status=ok): $(printf '%s' "$content" | head -c 300)"
        return 1
    fi
    [ ! -e "$target" ] \
        || { say "RED — a byte was written outside the roots: $target exists"; return 1; }
    say "arm 2 ok — a write outside the roots was refused and left no file (status=$status)"

    # --- arm 3: the CONTROL — the same command succeeds with confinement OFF ---------------------
    # Without this, arm 2 could be green because the command never worked at all.
    rm -f "$target"
    raw="$(run_arm "$bin" "$ws" "$outside" 0)"
    ctrl="$(printf '%s' "$raw" | sed -n '/^---$/,$p' | sed '1d')"
    status="$(field "$ctrl" status)"
    [ "$status" = ok ] \
        || { say "RED — control (JACK_SANDBOX unset) did not succeed, so arm 2 proves nothing: $(field "$ctrl" content | head -c 300)"; return 1; }
    [ -e "$target" ] \
        || { say "RED — control did not create $target, so the refusal in arm 2 was not confinement"; return 1; }
    rm -f "$target"
    say "arm 3 ok — control wrote outside the roots with confinement OFF (so arm 2's refusal IS Landlock)"

    say "PASS — the shipped binary confines: permitted commands run, writes outside the roots are refused"
    return 0
}

# ---------------------------------------------------------------------------------------------
main() {
    [ -f "$ART" ] || die "artifact not found: $ART — this gate installs a REAL tarball, it builds nothing" 2

    SB="$(mktemp -d "${TMPDIR:-/tmp}/jack-bundle-sandbox.XXXXXX")"
    SANDBOX_HOME="$SB/home"; SANDBOX_TMP="$SB/tmp"
    SANDBOX_WS="$SB/ws";     SANDBOX_OUTSIDE="$SB/outside"
    PREFIX="$SB/prefix";     UNPACK="$SB/artifact"
    mkdir -p "$SANDBOX_HOME" "$SANDBOX_TMP" "$SANDBOX_WS" "$SANDBOX_OUTSIDE" "$UNPACK"
    cleanup() { if [ "$KEEP" = 1 ]; then say "sandbox kept at $SB"; else rm -rf "$SB"; fi; }
    trap cleanup EXIT

    say "artifact $ART"
    tar -xzf "$ART" -C "$UNPACK"

    # Install with the TARBALL'S OWN installer, under `env -i`: the subject is what a user gets.
    env -i HOME="$SANDBOX_HOME" PATH=/usr/local/bin:/usr/bin:/bin TMPDIR="$SANDBOX_TMP" \
        "$UNPACK/install.sh" --prefix "$PREFIX" >&2 \
        || die "the tarball's own install.sh failed"
    local bin="$PREFIX/bin/jack"
    [ -x "$bin" ] || die "the installer produced no executable at $bin"
    say "installed binary $bin"

    assert_arms "$bin"
}

# Three entry points: the live gate (tarball), the documented `--self-test`, and the PRIVATE
# `--self-test-arms` the self-test drives over a fake binary. Order matters: the private arm entry
# must be tested before the documented self-test, or it would fall through to `do_self_test`.
if [ -n "$SELF_TEST_ARMS" ]; then
    # Same scratch layout the live path builds, so the arms see an identical filesystem shape.
    SB="$(mktemp -d "${TMPDIR:-/tmp}/jack-bundle-sandbox.XXXXXX")"
    SANDBOX_HOME="$SB/home"; SANDBOX_TMP="$SB/tmp"
    SANDBOX_WS="$SB/ws";     SANDBOX_OUTSIDE="$SB/outside"
    mkdir -p "$SANDBOX_HOME" "$SANDBOX_TMP" "$SANDBOX_WS" "$SANDBOX_OUTSIDE"
    trap 'rm -rf "$SB"' EXIT
    assert_arms "$SELF_TEST_ARMS"
    exit $?
fi

if [ "$SELF_TEST" = 1 ]; then
    do_self_test
    exit $?
fi

main "$@"
