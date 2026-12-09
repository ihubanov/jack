#!/usr/bin/env bash
# The ONE way a Jack lane opens an MR. Every sub-agent calls this; nothing calls `glab mr create`
# directly.
#
# WHY THIS EXISTS (supervisor ruling, 2026-11-18). MRs kept going up without the `by-jack` label.
# The rule was never wrong — it lived as prose in a lane note that each sub-agent had to remember
# and routinely did not. The failure is silent: the MR looks completely normal, it simply drops out
# of the supervisor's review/merge path, and nobody notices until the supervisor does. A convention
# that must be re-remembered on every dispatch is not a convention, it is a hope.
#
# So the rule is executable now. The label goes into the create POST, and then this script GETs the
# MR back from GitLab and REFUSES TO REPORT SUCCESS unless GitLab actually stored it. `glab mr
# create --fill` and the `-o merge_request.create` push form both exit 0 in silence while sending
# no label — which is exactly why the check is a read-back and not an exit code.
#
# Usage:
#   ops/mr-create.sh --source-branch BR --title "Relates to #N: what changed" \
#                    --description-file /tmp/body.md
#   ops/mr-create.sh --source-branch BR --title "..." --description "one-liner"
#   ops/mr-create.sh --self-test
#
# Options: --target-branch (default main), --dry-run (print the command, create nothing),
#          --project (default $JACK_PROJECT or 13).
#
# Exit codes: 0 the MR exists AND carries by-jack; 1 create failed; 3 could not read the MR back;
#             4 no open MR for that branch after create (or more than one — refuses to guess);
#             5 the MR exists but the label is missing.
set -euo pipefail

PROJECT="${JACK_PROJECT:-13}"
LABEL="by-jack"

die() { echo "mr-create: $*" >&2; exit "${2:-1}"; }
warn() { echo "mr-create: WARNING: $*" >&2; }

# verify — assert exactly one open MR for $2 carries the label in $1, from the JSON in the FILE $3.
# Split out from main so --self-test can drive it with synthetic JSON (a check only ever seen to
# pass is a claim, not a gate).
#
# The JSON arrives as a FILE PATH, not as argv (#857). It cannot come on stdin: the parser below is
# itself delivered on stdin by the heredoc, so a pipe would be silently swallowed and parse as
# empty. Argv then looked like the answer, but `per_page=100` of real MRs is well past a comfortable
# argument and the read-back died with `python3: Argument list too long` — AFTER the create had
# already succeeded, so the MR went up unverified and the script reported a bare shell error instead
# of the label verdict it exists to give. A file has no such ceiling.
verify() {
  python3 - "$1" "$2" "$3" <<'PY'
import json, sys

label, src = sys.argv[1], sys.argv[2]
path = sys.argv[3]
try:
    with open(path, "r", encoding="utf-8", errors="replace") as handle:
        raw = handle.read()
except OSError as exc:
    sys.stderr.write("mr-create: could not read back the MR list from %r (%s)\n" % (path, exc))
    sys.exit(3)


def bad(code, msg):
    """Print to stderr and exit with a DISTINCT code, so the caller can tell the failures apart."""
    sys.stderr.write(msg + "\n")
    sys.exit(code)


try:
    data = json.loads(raw)
except Exception as exc:
    bad(3, "mr-create: GitLab returned something that is not JSON (%s): %r" % (exc, raw[:200]))

# `glab api` returns an array, but a single-object read returns an object; accept both.
rows = data if isinstance(data, list) else [data]
rows = [m for m in rows if m.get("source_branch") == src and m.get("state") == "opened"]

if not rows:
    bad(4, "mr-create: no OPEN MR found for source branch %r — the create did not land." % src)
if len(rows) > 1:
    bad(4, "mr-create: %d open MRs for %r; refusing to guess which one I created: %s"
           % (len(rows), src, [m.get("iid") for m in rows]))

mr = rows[0]
labels = mr.get("labels") or []
if label not in labels:
    bad(5, "mr-create: MR !%s went up WITHOUT the %r label (labels=%s). The label was dropped "
           "between the create and GitLab — fix it before you report the MR as open."
           % (mr.get("iid"), label, labels))

print("mr-create: ok — !%s carries %r (labels=%s)" % (mr.get("iid"), label, labels))
if mr.get("web_url"):
    print(mr["web_url"])
PY
}

self_test() {
  local fail=0 src="jack-dev/self-test"
  check() { # <name> <expect:pass|fail> <json>
    local name="$1" expect="$2" json="$3" rc=0 file
    file="$(mktemp)"
    printf '%s' "$json" > "$file"
    verify "$LABEL" "$src" "$file" >/dev/null 2>&1 || rc=$?
    rm -f "$file"
    if { [ "$expect" = pass ] && [ "$rc" -ne 0 ]; } || { [ "$expect" = fail ] && [ "$rc" -eq 0 ]; }; then
      echo "self-test FAIL: $name (expected $expect, rc=$rc)" >&2
      fail=1
    else
      echo "self-test ok:   $name"
    fi
  }
  check "labelled MR passes"                       pass '{"iid":1,"state":"opened","source_branch":"jack-dev/self-test","labels":["by-jack"]}'
  check "unlabelled MR is refused"                 fail '{"iid":2,"state":"opened","source_branch":"jack-dev/self-test","labels":[]}'
  check "array form passes"                        pass '[{"iid":3,"state":"opened","source_branch":"jack-dev/self-test","labels":["P1","by-jack"]}]'
  check "no open MR is refused"                    fail '[{"iid":4,"state":"merged","source_branch":"jack-dev/self-test","labels":["by-jack"]}]'
  check "ambiguous (two open) is refused"          fail '[{"iid":5,"state":"opened","source_branch":"jack-dev/self-test","labels":["by-jack"]},{"iid":6,"state":"opened","source_branch":"jack-dev/self-test","labels":["by-jack"]}]'
  check "wrong branch is not ours"                 fail '[{"iid":7,"state":"opened","source_branch":"other/branch","labels":["by-jack"]}]'
  check "non-JSON is refused, not trusted"         fail 'error code: 1010'
  exit "$fail"
}

SRC="" TGT="main" TITLE="" DESC="" DESC_FILE="" DRY_RUN=0
while [ $# -gt 0 ]; do
  case "$1" in
    --self-test)       self_test ;;
    --source-branch)   SRC="${2:?--source-branch needs a value}"; shift 2 ;;
    --target-branch)   TGT="${2:?--target-branch needs a value}"; shift 2 ;;
    --title)           TITLE="${2:?--title needs a value}"; shift 2 ;;
    --description)     DESC="${2:?--description needs a value}"; shift 2 ;;
    --description-file) DESC_FILE="${2:?--description-file needs a value}"; shift 2 ;;
    --project)         PROJECT="${2:?--project needs a value}"; shift 2 ;;
    --dry-run)         DRY_RUN=1; shift ;;
    -h|--help)         sed -n '2,30p' "$0"; exit 0 ;;
    *) die "unknown argument: $1" 2 ;;
  esac
done

[ -n "$SRC" ]   || die "--source-branch is required" 2
[ -n "$TITLE" ] || die "--title is required" 2
if [ -n "$DESC_FILE" ]; then
  [ -r "$DESC_FILE" ] || die "--description-file not readable: $DESC_FILE" 2
  DESC="$(cat "$DESC_FILE")"
fi
[ -n "$DESC" ] || die "--description or --description-file is required" 2

# Conventions the board depends on. These WARN rather than refuse: the label is the contract this
# script guarantees, and blocking a real MR over a title prefix would just teach lanes to bypass it.
case "$TITLE" in
  "Relates to #"*) ;;
  *) warn "title does not start with 'Relates to #N:' — the board reads the issue from it" ;;
esac
if printf '%s' "$DESC" | grep -qE '^[[:space:]]*Completes #[0-9]+'; then
  echo "mr-create: the description claims 'Completes #N' — the board-sync job (!1601) will CLOSE that" >&2
  echo "           issue on merge. Only write it if this MR really finishes the issue." >&2
fi

if [ "$DRY_RUN" = 1 ]; then
  echo "would run:" >&2
  echo "  glab mr create --source-branch $SRC --target-branch $TGT --label $LABEL --title <title> --description <description> --yes" >&2
  echo "then GET projects/$PROJECT/merge_requests and assert the label stuck." >&2
  exit 0
fi

# The label goes in the CREATE, not in a follow-up edit: an MR that exists unlabelled for even a
# few seconds is one the supervisor's automerge already skipped.
out="$(glab mr create \
        --source-branch "$SRC" --target-branch "$TGT" \
        --title "$TITLE" --description "$DESC" \
        --label "$LABEL" --yes 2>&1)" || { printf '%s\n' "$out" >&2; die "glab mr create failed" 1; }
printf '%s\n' "$out" | tail -3

# Read it back. The create's exit code proves nothing about the label.
# Into a file, not a shell variable handed on as argv: `per_page=100` of real MRs overruns the
# argument list (#857). Removed on every exit path.
json_file="$(mktemp)"
trap 'rm -f "$json_file"' EXIT
glab api "projects/$PROJECT/merge_requests?state=opened&per_page=100" >"$json_file" 2>/dev/null \
  || die "could not read back the MR list (GET projects/$PROJECT/merge_requests)" 3
verify "$LABEL" "$SRC" "$json_file"
