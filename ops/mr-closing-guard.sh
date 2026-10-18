#!/usr/bin/env bash
# MR auto-close guard. GitLab's instance issue_closing_pattern is case-insensitive and matches
# ANYWHERE in the title/description — and it is evaluated against the MERGE COMMIT GitLab generates
# from the MR — so a closing keyword next to an issue reference auto-closes that issue on merge,
# bypassing architect-only closure (§10; issue #78 was closed this way). A session hook only guards
# sessions that have the plugin loaded; this job sees exactly the title+description GitLab will act
# on.
#
#   ops/mr-closing-guard.sh             # check $CI_MERGE_REQUEST_TITLE / _DESCRIPTION (MR pipelines)
#   ops/mr-closing-guard.sh --self-test # prove BOTH branches (allow + deny) on synthetic inputs
#
# AMENDMENT (supervisor ruling — narrowing the §10 guard, NOT an operator decision): every new MR
# must carry `Closes #N` on its own line in the MR DESCRIPTION so the board actually moves. So this
# guard ALLOWS a closing keyword ONLY on an exact standalone description line ^Closes #N( #N)*$
# (case-sensitive) and DENIES it everywhere else — an MR title, prose in the description, or any
# mixed case. It mirrors the session hook (no-closing-keywords.sh), narrowed the same way on
# 2026-10-17 (75de40e), so both sides of the convention agree.
#
# A check only ever seen to pass is a claim, not a gate (§6.4.1): --self-test shows BOTH branches.
set -euo pipefail

# closing keyword + issue ref, anywhere (case-insensitive) — GitLab's auto-close trigger.
KW='\b(close[sd]?|closing|fix(es|ed|ing)?|resolve[sd]?|resolving)[[:space:]]*:?[[:space:]]*#[0-9]+'

# check <title> <description> -> 0 = allowed, 1 = carries the auto-close trigger.
# The TITLE may never carry it. In the DESCRIPTION the ONLY permitted form is an exact standalone
# line 'Closes #N' (case-sensitive); anything else — prose, wrong case, a title — is a violation.
check() {
  local title="$1" desc="$2" residual
  if printf '%s\n' "$title" | grep -inE "$KW" >/dev/null; then
    echo "ERROR: this MR's TITLE carries a closing keyword + an issue reference." >&2
    echo "       GitLab matches case-insensitively, ANYWHERE, and will AUTO-CLOSE that issue on" >&2
    echo "       merge — bypassing architect-only closure (§10). Use 'Relates to #N' in the title." >&2
    return 1
  fi
  residual="$(printf '%s\n' "$desc" \
    | grep -vxE '[[:space:]]*Closes #[0-9]+( #[0-9]+)*[[:space:]]*' || true)"
  if printf '%s\n' "$residual" | grep -inE "$KW" >/dev/null; then
    echo "ERROR: this MR's DESCRIPTION carries a closing keyword + an issue reference outside a" >&2
    echo "       standalone 'Closes #N' line (mid-sentence prose, or wrong case)." >&2
    echo "       The ONLY permitted form is one exact line: Closes #N (case-sensitive, alone on its" >&2
    echo "       line, no trailing prose). Anywhere else use 'Relates to #N'." >&2
    return 1
  fi
  return 0
}

self_test() {
  local st=0
  allow() { check "$1" "$2" || { echo "SELF-TEST FAIL (expected ALLOW): title=[$1]" >&2; st=1; }; }
  deny()  { if check "$1" "$2"; then echo "SELF-TEST FAIL (expected DENY): title=[$1]" >&2; st=1; fi; }
  allow 'feat x' "$(printf 'body prose\nCloses #12')"          # standalone line is allowed
  allow 'feat x' "$(printf 'Closes #12\nCloses #13')"          # several standalone lines
  allow 'feat x' 'Relates to #12'                              # the normal form
  deny  'feat x' "$(printf 'this closes #12 now')"             # prose is denied
  deny  'Closes #12' 'body'                                    # a title is denied
  deny  'feat x' "$(printf 'closes #12')"                      # wrong case is denied
  deny  'feat x' "$(printf 'Closes #12 and trailing prose')"   # trailing prose is denied
  [ "$st" -eq 0 ] || { echo "SELF-TEST FAIL" >&2; exit 1; }
  echo "SELF-TEST PASS: standalone 'Closes #N' allowed; title/prose/wrong-case/trailing-prose denied."
}

case "${1:-}" in
  --self-test) self_test; exit 0 ;;
  --help|-h)   echo "usage: ops/mr-closing-guard.sh [--self-test]  (reads CI_MERGE_REQUEST_TITLE/_DESCRIPTION)" >&2; exit 2 ;;
  *)
    if check "${CI_MERGE_REQUEST_TITLE:-}" "${CI_MERGE_REQUEST_DESCRIPTION:-}"; then
      echo "mr-closing-guard OK — standalone 'Closes #N' allowed in a description; denied elsewhere."
    else
      exit 1
    fi
    ;;
esac
