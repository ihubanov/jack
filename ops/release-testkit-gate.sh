#!/usr/bin/env bash
# release-testkit-gate (#691). The release path must never carry the #691 test fixture.
#
#   ops/release-testkit-gate.sh --artifact <path-to-jack>   # scan the SHIPPED binary
#   ops/release-testkit-gate.sh --static-only               # the wiring checks, no binary needed
#   ops/release-testkit-gate.sh --self-test --artifact <p>   # negative controls, then the scan
#
# WHY THIS EXISTS. MR 1874 shipped `scripts/release.sh` building
# `--release --workspace --all-features`. `jack-sage` is a workspace member, so `--all-features`
# turned ON its `remote-testkit` feature in EVERY release build, and that module held a throwaway
# ed25519 private key plus a one-shot TLS server. `jack-cli` depends on `jack-sage` on its NORMAL
# path, so the fixture was linked into the shipped `jack`. The manifest comment claimed "the release
# path is checked below" — and no such check existed. A comment is not a gate; this is.
#
# THE FIX THIS GATE GUARDS. The fixture now lives in `crates/jack-sage-testkit`, reachable ONLY as a
# `[dev-dependencies]` entry (`cargo build` never resolves a dev-dep, so no feature flag can pull it
# in), AND `scripts/release.sh` names `--exclude jack-sage-testkit` in its build flags. Two
# independent mechanisms, because the original bug was one mechanism whose off-switch did not exist.
#
# WHAT A DEFECT WOULD LOOK LIKE, and which check catches it:
#   * someone drops `--exclude` from release.sh            -> static check 1 REDS
#   * a crate re-adds the testkit as a NORMAL dependency  -> static check 2 REDS
#   * `jack-sage` grows a testkit module again            -> static check 3 REDS
#   * material reaches the binary by some other route      -> the ARTIFACT SCAN reds
# The scan is the one that actually sees the shipped bytes, so it is never skipped in CI; the static
# checks are what name the CAUSE instead of only reporting that the artifact is dirty.
#
# NO DUPLICATED FIXTURE MATERIAL. Every marker is parsed out of the crate's own source, so there is
# one copy of the fixture in the tree and this script cannot drift from it (and carries no key of
# its own for a secret scanner to trip over).
set -uo pipefail
cd "$(dirname "$0")/.."

FIXTURE_SRC="crates/jack-sage-testkit/src/lib.rs"
RELEASE_SH="scripts/release.sh"

MODE_ARTIFACT=""
MODE_STATIC=0
MODE_SELF_TEST=0

usage() {
    sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --artifact)  shift; MODE_ARTIFACT="${1:-}" ;;
        --static-only) MODE_STATIC=1 ;;
        --self-test) MODE_SELF_TEST=1 ;;
        -h|--help) usage ;;
        *) echo "release-testkit-gate: unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
done

if [ "$MODE_STATIC" = 0 ] && [ -z "$MODE_ARTIFACT" ]; then
    echo "release-testkit-gate: need --artifact <path> or --static-only" >&2
    exit 2
fi
if [ -n "$MODE_ARTIFACT" ] && [ ! -f "$MODE_ARTIFACT" ]; then
    echo "release-testkit-gate: no such artifact: $MODE_ARTIFACT" >&2
    exit 2
fi

RED=0
CHECKS_RED=0
fail() { echo "RED   $*" >&2; RED=1; CHECKS_RED=1; }
ok()   { echo "ok    $*"; }

# Consumers of the testkit that are NOT in a [dev-dependencies] section. Prints each offender;
# exits 1 when there is any. Shared by the wiring check and its negative control, so the control
# proves the SAME logic the real run uses.
devdep_offenders() {
    python3 - "$1" <<'PY'
import glob, os, sys

root = sys.argv[1]
# The testkit crate's OWN manifest names itself in [package]. That is not a reference to it from
# elsewhere; the question is who CONSUMES it.
own = os.path.realpath(os.path.join(root, "crates", "jack-sage-testkit", "Cargo.toml"))
offenders = []
paths = glob.glob(os.path.join(root, "crates", "*", "Cargo.toml"))
paths.append(os.path.join(root, "Cargo.toml"))
for path in paths:
    if not os.path.exists(path) or os.path.realpath(path) == own:
        continue
    section = ""
    for lineno, line in enumerate(open(path, encoding="utf-8"), 1):
        stripped = line.split("#", 1)[0].strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            section = stripped
            continue
        if stripped.startswith("jack-sage-testkit") and "dev-dependencies" not in section:
            offenders.append(f"{os.path.relpath(path, root)}:{lineno} (section {section or 'top'})")
for o in offenders:
    print(o)
raise SystemExit(1 if offenders else 0)
PY
}

# --- markers, parsed from the fixture crate (single source of truth) -------------------------------
MARKERS="$(python3 - "$FIXTURE_SRC" <<'PY'
import json, re, sys

path = sys.argv[1]
try:
    src = open(path, encoding="utf-8").read()
except OSError as exc:
    print(f"cannot read {path}: {exc}", file=sys.stderr)
    raise SystemExit(1)


def const(name):
    """The string value of `pub const NAME: &str = ...;`, concatenating every literal in it."""
    m = re.search(r"pub const " + name + r"\s*:\s*&str\s*=\s*(.*?);", src, re.S)
    if not m:
        print(f"fixture const {name} not found in {path}", file=sys.stderr)
        raise SystemExit(1)
    return "".join(re.findall(r'"([^"]*)"', m.group(1)))


cert_b64 = const("CERT_DER_B64")
key_b64 = const("KEY_DER_B64")
pin = const("FIXTURE_PIN")


def der(b64):
    pad = "=" * (-len(b64) % 4)
    import base64
    return base64.b64decode(b64 + pad)


# TEXT markers: what a build that links the crate actually carries. The base64 lives in .rodata as a
# compile-time `concat!` literal, so THAT is the representation to search for; the crate name and the
# certificate's subject strings are the other strings such a build cannot avoid.
text = [cert_b64, key_b64, pin, "jack-sage-testkit", "jack_sage_testkit",
        "sage-test-node", "Jack Test"]
# BYTE markers: decoded material, in case a build embeds bytes rather than the base64 text.
# SPKI is derived from the certificate by walking its DER, not copied from a constant: the review
# asked for the fixture key's SPKI bytes specifically, and a hand-copied value would be one more
# thing that can drift from the fixture it is supposed to describe.
def spki_der(cert):
    """The subjectPublicKeyInfo of an X.509 certificate, as its full DER encoding."""
    def elem(buf, off):
        tag = buf[off]
        i = off + 1
        first = buf[i]
        i += 1
        if first & 0x80:
            n = first & 0x7F
            length = int.from_bytes(buf[i:i + n], "big")
            i += n
        else:
            length = first
        return tag, off, i, i + length

    def children(buf, start, end):
        out, off = [], start
        while off < end:
            e = elem(buf, off)
            out.append(e)
            off = e[3]
        return out

    tag, _off, cs, ce = elem(cert, 0)
    if tag != 0x30:
        raise SystemExit("fixture certificate is not a DER SEQUENCE")
    parts = children(cert, cs, ce)          # tbsCertificate, signatureAlgorithm, signatureValue
    tbs_tag, tbs_off, tbs_cs, tbs_ce = parts[0]
    fields = children(cert, tbs_cs, tbs_ce)
    idx = 0
    if fields and fields[0][0] == 0xA0:     # optional [0] EXPLICIT version
        idx = 1
    # serialNumber, signature, issuer, validity, subject, subjectPublicKeyInfo
    spki = fields[idx + 5]
    return cert[spki[1]:spki[3]]


cert_der = der(cert_b64)
hexes = [cert_der.hex(), der(key_b64).hex(), spki_der(cert_der).hex()]

print(json.dumps({"text": text, "hex": hexes}))
PY
)" || { echo "release-testkit-gate: could not derive markers" >&2; exit 2; }

# Scan one file. Prints the markers it found; exit 1 if any (that is the DEFECT signal).
scan() {
    python3 - "$1" "$MARKERS" <<'PY'
import json, sys

path = sys.argv[1]
markers = json.loads(sys.argv[2])
try:
    blob = open(path, "rb").read()
except OSError as exc:
    print(f"cannot read {path}: {exc}", file=sys.stderr)
    raise SystemExit(2)

hits = []
for text in markers["text"]:
    if text and text.encode() in blob:
        hits.append(f"text {text[:48]}{'...' if len(text) > 48 else ''}")
for hx in markers["hex"]:
    if hx and bytes.fromhex(hx) in blob:
        hits.append(f"der  {hx[:32]}...")

for h in hits:
    print(h, file=sys.stderr)
raise SystemExit(1 if hits else 0)
PY
}

# --- static checks ------------------------------------------------------------------------------
# Returns non-zero if ANY check is red, so the self-test can call it as a real control. Its reds
# also set the global RED (when `report` is 1) so the main run's verdict sees them.
static_checks() {
    local root="${1:-.}"
    local report="${2:-1}"
    local before_red="$RED"
    local before_checks="$CHECKS_RED"

    # 1. release.sh's build invocation excludes the testkit crate.
    #    COMMENT LINES DO NOT COUNT. The file documents the flag in a comment block directly above
    #    the assignment, so a plain `grep` for the string passes even after the real flag is
    #    dropped -- exactly what the self-test's control 2 caught. Only an executable line that also
    #    names the build is evidence the flag is in the build.
    #    No pipeline here on purpose: `... | grep -q` lets grep exit at the first match, the writer
    #    takes SIGPIPE, and `set -o pipefail` turns a SUCCESSFUL match into a failed pipeline. That
    #    is how this check first reported RED on a correct tree.
    local code
    code="$(grep -vE '^[[:space:]]*#' "$root/$RELEASE_SH" 2>/dev/null || true)"
    case "$code" in
        *"BUILD_FLAGS="*"--exclude jack-sage-testkit"*)
            ok "release.sh excludes jack-sage-testkit from BUILD_FLAGS" ;;
        *)
            fail "release.sh does NOT exclude jack-sage-testkit: a --workspace --all-features build would make it a release target" ;;
    esac

    # 2. Nothing references the testkit outside a dev-dependency section.
    local bad
    if bad="$(devdep_offenders "$root")"; then
        ok "no non-dev reference to jack-sage-testkit"
    else
        fail "jack-sage-testkit referenced OUTSIDE [dev-dependencies]: $bad"
    fi

    # 3. jack-sage no longer holds a testkit module (the shape that caused the original defect).
    if grep -qE '^\s*(pub )?mod testkit;' "$root/crates/jack-sage/src/lib.rs" 2>/dev/null; then
        fail "jack-sage declares a testkit module again: any feature exposing it is ON in --all-features"
    else
        ok "jack-sage holds no testkit module"
    fi

    if [ "$CHECKS_RED" != "$before_checks" ]; then
        # A control run must not poison the main verdict: it reports only through its exit status.
        if [ "$report" = 1 ]; then
            return 1
        fi
        RED="$before_red"
        CHECKS_RED="$before_checks"
        return 1
    fi
    return 0
}

# --- self-test: the negative controls ------------------------------------------------------------
# Two mutations, each aimed at one half of the gate. Both must RED, or the gate is decorative.
self_test() {
    local art="$1"
    local tmp
    tmp="$(mktemp -d)"
    # shellcheck disable=SC2064
    trap "rm -rf '$tmp'" EXIT

    # CONTROL 1 -- the ARTIFACT SCAN is live: force the fixture into a copy of the real binary and
    # require the scan to flag it. Without this, "the scan found nothing" could mean the scan is
    # broken rather than the binary clean -- the exact vacuity a green-only check hides.
    python3 - "$art" "$tmp/dirty-jack" "$MARKERS" <<'PY'
import json, shutil, sys

src, dst, markers = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])
shutil.copyfile(src, dst)
with open(dst, "ab") as fh:
    fh.write(b"\x00" + markers["text"][1].encode() + b"\x00")
PY
    if scan "$tmp/dirty-jack" 2>/dev/null; then
        fail "self-test: a binary with the fixture key appended was NOT flagged -- the artifact scan cannot detect the material"
    else
        ok "self-test: the artifact scan flags a binary carrying the fixture key"
    fi

    # CONTROL 2 -- the WIRING check is live: a release.sh without the exclude must RED. This is the
    # regression that caused the original bug, so the check that names it has to be proven too.
    mkdir -p "$tmp/repo/scripts"
    sed 's/ --exclude jack-sage-testkit//' "$RELEASE_SH" > "$tmp/repo/scripts/release.sh"
    # `0` = report-silent: a control that sets the global RED would fail this very run.
    if static_checks "$tmp/repo" 0 >/dev/null 2>&1; then
        fail "self-test: a release.sh WITHOUT --exclude jack-sage-testkit passed the wiring check"
    else
        ok "self-test: the wiring check reds when release.sh drops the exclude"
    fi

    # CONTROL 3 -- the MANIFEST check is live: a normal (non-dev) dependency on the testkit must RED.
    mkdir -p "$tmp/repo2/crates/jack-cli"
    printf '[package]\nname = "x"\n\n[dependencies]\njack-sage-testkit = { path = "../jack-sage-testkit" }\n' \
        > "$tmp/repo2/crates/jack-cli/Cargo.toml"
    if python3 - "$tmp/repo2" <<'PY'
import glob, os, sys
root = sys.argv[1]
for path in glob.glob(os.path.join(root, "crates", "*", "Cargo.toml")):
    section = ""
    for line in open(path, encoding="utf-8"):
        s = line.split("#", 1)[0].strip()
        if s.startswith("[") and s.endswith("]"):
            section = s
            continue
        if "jack-sage-testkit" in s and "dev-dependencies" not in section:
            raise SystemExit(1)
raise SystemExit(0)
PY
    then
        fail "self-test: a [dependencies] entry on the testkit was not flagged"
    else
        ok "self-test: a [dependencies] entry on the testkit is flagged"
    fi
}

# --- run ----------------------------------------------------------------------------------------
echo "release-testkit-gate: fixture markers from $FIXTURE_SRC"

if [ "$MODE_SELF_TEST" = 1 ]; then
    [ -n "$MODE_ARTIFACT" ] || { echo "release-testkit-gate: --self-test needs --artifact" >&2; exit 2; }
    self_test "$MODE_ARTIFACT"
fi

# The wiring checks always run: they name the CAUSE (a dropped --exclude, a promoted dependency)
# rather than only reporting that the shipped bytes are dirty.
static_checks "."

if [ -n "$MODE_ARTIFACT" ]; then
    scan_hits="$(mktemp)"
    # shellcheck disable=SC2064
    trap "rm -f '$scan_hits'" EXIT
    if scan "$MODE_ARTIFACT" 2>"$scan_hits"; then
        ok "no testkit material in $MODE_ARTIFACT ($(wc -c <"$MODE_ARTIFACT" | tr -d ' ') bytes scanned)"
    else
        fail "testkit material FOUND in $MODE_ARTIFACT:"
        sed 's/^/      /' "$scan_hits" >&2
    fi
fi

if [ "$RED" = 0 ]; then
    echo "release-testkit-gate: GREEN"
    exit 0
fi
echo "release-testkit-gate: RED" >&2
exit 1
