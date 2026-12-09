#!/usr/bin/env bash
# Build the bundled Hunch judge as a single, offline, prebuilt zipapp (#271, #269/A2).
#
#   scripts/build-hunch-zipapp.sh [--out PATH] [--source DIR]
#
# Pinned source (immutable — NEVER main head, NEVER a floating branch):
#   the pin is read from `bundle.lock` (HUNCH_TAG / HUNCH_SHA) — the SAME file `build` and
#   `scripts/bundle-pin-check.sh` verify against, so what is BUILT and what is CHECKED cannot disagree.
#   Before #562 this script carried its own hardcoded `v2.2.0` fallback while `bundle.lock` said
#   v2.3.0; the zipapp was built at v2.2.0, `hunch-zipapp` still exited 0 (nothing compared it to
#   the lock), and the mismatch only surfaced two stages later in `build`.
# HUNCH_TAG / HUNCH_SHA may still override the pair, but the script refuses unless the tag actually
# resolves to that commit in the source repository, AND (when the lock is present) the pin agrees
# with the lock.
#
# HUNCH_SOURCE may name an existing checkout of github.com/ihubanov/hunch. Without it the script
# clones that URL into a temp dir and fetches the exact commit (build-time network only; the
# produced archive needs none at run time).
#
# Dependencies: vendored from the pin's own requirements.lock, exact versions, into `_vendor/`
# inside the archive. The shipped modes (--version, --selftest, --config stdio child, mcp, judge)
# are pure Python, so the archive runs on any CPython >= 3.10 (linux x86_64 first, #269/S1).
# The ASGI server stack (fastapi/uvicorn/pydantic-core and their binary wheels) is deliberately
# NOT bundled: the bundle ships the stdio child, not a daemon (#269/A3). `serve` exits 2 saying so.
# tomli/exceptiongroup are marker-selected deps for Python 3.10; the lock was compiled on >= 3.11
# and therefore omits them, so they are pinned here explicitly.
#
# Output members guaranteed at the archive root: __main__.py, hunch/, _vendor/, _hunch_build.py,
# hunch-version.txt (HUNCH_TAG= / HUNCH_SHA=), LICENSE (MIT, from the pin).
#
# Deterministic: entries are sorted and stamped with a fixed DOS timestamp, so the same inputs
# produce the same sha256.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
# The pin comes from bundle.lock — the single source of truth `build` also verifies against.
# The env still overrides (a local experiment, a pre-release check), but a hardcoded fallback is
# what let the lock and the built artifact disagree silently (#562), so there is none: with no
# lock and no env override the script refuses rather than guessing a version.
LOCK="$ROOT/bundle.lock"
read_pin() { # read_pin <file> <KEY> — same convention as scripts/bundle-pin-check.sh
    sed -n "s/^$2=//p" "$1" | head -1
}
lock_tag=""; lock_sha=""
[ -f "$LOCK" ] && { lock_tag="$(read_pin "$LOCK" HUNCH_TAG)"; lock_sha="$(read_pin "$LOCK" HUNCH_SHA)"; }
TAG=${HUNCH_TAG:-$lock_tag}
SHA=${HUNCH_SHA:-$lock_sha}
if [ -z "$TAG" ] || [ -z "$SHA" ]; then
    echo "build-hunch-zipapp: no Hunch pin — $LOCK names no HUNCH_TAG/HUNCH_SHA" \
         "and neither HUNCH_TAG nor HUNCH_SHA was given. Refusing to guess a version." >&2
    exit 2
fi
# An env override that disagrees with the lock is a pin the build cannot honour: `build` checks
# against the lock, so the artifact would be built at one version and rejected at another.
if [ -n "$lock_tag" ] && [ -n "$lock_sha" ]; then
    if [ "$TAG" != "$lock_tag" ] || [ "$SHA" != "$lock_sha" ]; then
        echo "build-hunch-zipapp: pin $TAG ($SHA) disagrees with bundle.lock's $lock_tag ($lock_sha);" \
             "update the lock or drop the override. Refusing." >&2
        exit 2
    fi
fi
SOURCE=${HUNCH_SOURCE:-}
GIT_URL=${HUNCH_GIT_URL:-https://github.com/ihubanov/hunch.git}
OUT="$ROOT/dist/hunch.pyz"

while [ $# -gt 0 ]; do
    case "$1" in
        --out) OUT=$2; shift 2 ;;
        --out=*) OUT=${1#*=}; shift ;;
        --source) SOURCE=$2; shift 2 ;;
        --source=*) SOURCE=${1#*=}; shift ;;
        --tag) TAG=$2; shift 2 ;;
        --sha) SHA=$2; shift 2 ;;
        -h|--help) sed -n '2,28p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "build-hunch-zipapp: unknown argument '$1'" >&2; exit 2 ;;
    esac
done

command -v python3 >/dev/null || { echo "build-hunch-zipapp: python3 is required" >&2; exit 2; }
command -v git >/dev/null || { echo "build-hunch-zipapp: git is required" >&2; exit 2; }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/hunch-zipapp.XXXXXX")
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

# ---------------------------------------------------------------- source at the exact pin
if [ -z "$SOURCE" ]; then
    SOURCE="$WORK/source"
    mkdir -p "$SOURCE"
    git -C "$SOURCE" init -q
    git -C "$SOURCE" remote add origin "$GIT_URL"
    # Fetch the TAG (so tag -> commit is verified, not assumed) and materialise it locally.
    if git -C "$SOURCE" fetch -q --depth=1 origin "refs/tags/$TAG" 2>/dev/null; then
        git -C "$SOURCE" tag "$TAG" FETCH_HEAD
    elif git -C "$SOURCE" fetch -q --depth=1 origin "$SHA" 2>/dev/null; then
        git -C "$SOURCE" tag "$TAG" FETCH_HEAD
    else
        echo "build-hunch-zipapp: cannot fetch $TAG / $SHA from $GIT_URL" >&2
        exit 2
    fi
    git -C "$SOURCE" checkout -q FETCH_HEAD
fi
[ -d "$SOURCE/.git" ] || { echo "build-hunch-zipapp: $SOURCE is not a git checkout" >&2; exit 2; }

RESOLVED=$(git -C "$SOURCE" rev-parse --verify -q "refs/tags/${TAG}^{commit}" || true)
if [ "$RESOLVED" != "$SHA" ]; then
    echo "build-hunch-zipapp: $TAG resolves to '$RESOLVED', pinned commit is '$SHA'; refusing" >&2
    exit 2
fi
# The worktree state is deliberately irrelevant below: `git archive "$SHA"` reads the commit.

STAGE="$WORK/stage"
mkdir -p "$STAGE"

# Exact pin content only: git archive reads the commit, not the worktree.
git -C "$SOURCE" archive --format=tar "$SHA" hunch LICENSE requirements.lock pyproject.toml \
    | tar -x -C "$STAGE"

VERSION=$(sed -n 's/^__version__ = "\(.*\)"/\1/p' "$STAGE/hunch/__init__.py" | head -1)
EXPECTED=${TAG#v}
if [ "$VERSION" != "$EXPECTED" ]; then
    echo "build-hunch-zipapp: package version '$VERSION' does not match tag '$TAG'" >&2
    exit 2
fi

# ---------------------------------------------------------------- vendored dependencies
# Derive the pins from the pin's own lock; no floating resolution.
pin() {
    local name=$1
    local value
    value=$(sed -n "s/^${name}==\([^[:space:]]*\).*/\1/p" "$STAGE/requirements.lock" | head -1)
    [ -n "$value" ] || { echo "build-hunch-zipapp: $name missing from requirements.lock" >&2; exit 2; }
    printf '%s==%s\n' "$name" "$value"
}

REQS="$WORK/vendor-requirements.txt"
{
    pin httpx
    pin httpcore
    pin h11
    pin anyio
    pin certifi
    pin idna
    pin typing-extensions
    # marker-selected for Python 3.10; absent from a >= 3.11 lock (see header)
    echo 'tomli==2.5.0'
    echo 'exceptiongroup==1.3.1'
} > "$REQS"

# Prefer an isolated venv; fall back to the plain interpreter's pip. Either way pip only writes
# into the staging directory (--target), never into the system environment.
if python3 -m venv "$WORK/venv" 2>/dev/null; then
    PIP_PY="$WORK/venv/bin/python"
elif python3 -m pip --version >/dev/null 2>&1; then
    PIP_PY=python3
else
    echo "build-hunch-zipapp: python3 has neither venv nor pip; cannot vendor dependencies" >&2
    exit 2
fi
"$PIP_PY" -m pip install --quiet --disable-pip-version-check \
    --no-compile --no-deps --target "$STAGE/_vendor" -r "$REQS"
rm -rf "$STAGE/_vendor/bin"
# pip records the console scripts it wrote under _vendor/bin (now removed); their hashes embed the
# build temp path via the shebang, which would make the archive non-reproducible. Drop those lines.
python3 - "$STAGE/_vendor" <<'PY'
import glob
import os
import sys

for record in glob.glob(os.path.join(sys.argv[1], "*.dist-info", "RECORD")):
    with open(record, encoding="utf-8") as handle:
        lines = [line for line in handle if not line.startswith("../../bin/")]
    with open(record, "w", encoding="utf-8") as handle:
        handle.writelines(lines)
PY

# ---------------------------------------------------------------- generated members
cat > "$STAGE/_hunch_build.py" <<EOF
"""Generated by scripts/build-hunch-zipapp.sh — do not edit."""
TAG = "$TAG"
SHA = "$SHA"
EOF
printf 'HUNCH_TAG=%s\nHUNCH_SHA=%s\n' "$TAG" "$SHA" > "$STAGE/hunch-version.txt"

cp "$ROOT/scripts/hunch-zipapp-main.py" "$STAGE/__main__.py"

# ---------------------------------------------------------------- deterministic zipapp
mkdir -p "$(dirname "$OUT")"
PYTHONPATH= python3 - "$STAGE" "$OUT" <<'PY'
import os
import sys
import zipfile

stage, out = sys.argv[1], sys.argv[2]
entries = []
for dirpath, dirnames, filenames in os.walk(stage):
    dirnames[:] = sorted(d for d in dirnames if d != "__pycache__")
    for name in sorted(filenames):
        if name.endswith((".pyc", ".pyo")):
            continue
        path = os.path.join(dirpath, name)
        entries.append((os.path.relpath(path, stage).replace(os.sep, "/"), path))
entries.sort()
tmp = out + ".tmp"
with open(tmp, "wb") as handle:
    handle.write(b"#!/usr/bin/env python3\n")
with zipfile.ZipFile(tmp, "a", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
    for arcname, path in entries:
        info = zipfile.ZipInfo(arcname, date_time=(1980, 1, 1, 0, 0, 0))
        info.compress_type = zipfile.ZIP_DEFLATED
        info.external_attr = 0o644 << 16
        with open(path, "rb") as source:
            archive.writestr(info, source.read())
os.chmod(tmp, 0o755)
os.replace(tmp, out)
print(f"wrote {out} ({os.path.getsize(out)} bytes, {len(entries)} members)")
PY

sha256sum "$OUT"
