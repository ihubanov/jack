#!/usr/bin/env bash
# PreToolUse(Bash) hard filter — only the supervisor merges MRs labelled `by-jack`.
#
# Operator rule: every by-jack MR is reviewed and merged by the supervisor; lanes
# must not merge them (nor arm auto-merge / MWPS) even on green. This hook denies
# the GitLab merge / auto-merge API call itself, before it executes.
#
# Read-only against GitLab. Credential handling mirrors /tmp/jack-fleet/glapi:
# token goes into a mode-600 curl -K file, never on argv, never echoed.
# Fail-closed only for the Jack project when labels cannot be resolved.
#
# #483 — EVERY SPELLING OF THE PROJECT IS NORMALISED BEFORE MATCHING.
# This guard previously extracted the project with `projects/[0-9]+/…` only, so the
# URL-encoded path form `projects/dreamteam%2Fjack/merge_requests/1152/merge` — the
# same call, spelled differently — did not match, fell through to "cannot resolve",
# and was ALLOWED. A guard that one spelling walks around is not a guard. The
# reference is now decoded and compared against the project's id and path, and the
# label read uses the encoded ref so every spelling reaches the same MR.
#
# `--self-test` proves the guard still DENIES (plan §6.4.1: a check that has only
# ever been seen to pass is a claim, not a gate). It runs the REAL script with a
# stubbed `curl` and a throwaway HOME, so no network and no real token are used.

set -uo pipefail

JACK_PROJECT_ID="${JACK_PROJECT_ID:-13}"
JACK_PROJECT_PATH="${JACK_PROJECT_PATH:-dreamteam/jack}"

deny() {
  local reason="$1"
  python3 - "$reason" <<'PY'
import json, sys
print(json.dumps({
  "hookSpecificOutput": {
    "hookEventName": "PreToolUse",
    "permissionDecision": "deny",
    "permissionDecisionReason": sys.argv[1],
  }
}))
PY
  exit 0
}

# --- Parse the command -------------------------------------------------------
# Extracts MR iid + raw project reference. The reference may be:
#   13                        numeric id
#   dreamteam%2Fjack          URL-encoded path (the #483 bypass)
#   dreamteam/jack            unencoded path
# `merge_trains/` is tolerated because merge-trains address the same MR.
# The shell normalises the command BEFORE curl ever sees it: it removes quotes and
# consumes backslashes. This guard reads raw text, so it must apply the same
# normalisation or a caller walks around it with one character — `-X"PUT"` is `curl -X PUT`,
# `dreamteam%2F\jack` is `dreamteam%2Fjack`. Every match below runs on this normalised
# copy; anything that is not a shell-quote or a shell escape is left untouched.
normalize() {
  python3 - "$1" <<'PY'
import sys
s = sys.argv[1]
out = []
i = 0
while i < len(s):
    c = s[i]
    if c == '\\' and i + 1 < len(s):
        out.append(s[i + 1]); i += 2          # `<backslash>X` -> `X`
    elif c in '"\'':
        i += 1                               # a quote character disappears
    else:
        out.append(c); i += 1
print(''.join(out))
PY
}

parse() {
  python3 - "$1" <<'PY'
import re, sys, urllib.parse
# The command arrives already shell-normalised (see normalize()), so the ref holds no
# quote or backslash characters at this point.
cmd = sys.argv[1]
m = re.search(r'/projects/(.+?)/(?:merge_trains/)?merge_requests/(\d+)', cmd)
if not m:
    sys.exit(0)
raw = m.group(1).strip('/')
decoded = urllib.parse.unquote(raw).strip('/').lower()
# A `.git` suffix is tolerated — but ONLY that exact suffix. `rstrip('.git')` strips any
# trailing run of the characters {.,g,i,t}, which turns `dreamteam/jackit` into
# `dreamteam/jack`: the guard would then read project 13's MR of that number and decide
# on the wrong MR's labels (a false deny for an unrelated project, which is the widening
# this issue must not introduce). removesuffix removes the suffix or nothing.
if decoded.endswith('.git'):
    decoded = decoded[:-4]
enc = urllib.parse.quote(decoded, safe='')
print("%s\t%s\t%s" % (m.group(2), decoded, enc))
PY
}

# Is a decoded project reference the Jack project?
is_jack() { # decoded-ref
  local ref="$1"
  [ -n "$ref" ] || return 1
  [ "$ref" = "$JACK_PROJECT_ID" ] && return 0
  [ "$ref" = "$JACK_PROJECT_PATH" ] && return 0
  case "$ref" in
    */"$JACK_PROJECT_PATH") return 0 ;;   # any namespace prefix that still names it
  esac
  return 1
}

# Does a whole COMMAND name the Jack project, in any spelling? Used by the arms that have
# no parsed ref to work from (an unpinnable MR id, unreadable labels). Shares the same
# decode-and-compare as is_jack, so those arms cannot drift from the main one.
refs_jack() { # command (already shell-normalised)
  local cmd="$1" m
  m="$(python3 - "$cmd" "$JACK_PROJECT_ID" "$JACK_PROJECT_PATH" <<'PY'
import re, sys, urllib.parse
cmd, pid, path = sys.argv[1], sys.argv[2], sys.argv[3]
# Collect every /projects/<ref>/ occurrence, including a trailing-slash variant.
for raw in re.findall(r'/projects/([^/]+?)(?=/|$)', cmd):
    d = urllib.parse.unquote(raw).strip('/').lower()
    if d.endswith('.git'):
        d = d[:-4]
    if d == pid or d == path or d.endswith('/' + path):
        print(d); break
PY
)"
  [ -n "$m" ]
}

if [ "${1:-}" = "--self-test" ]; then
  HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
  mkdir -p "$TMP/home" "$TMP/bin"
  # A throwaway credential so the guard's label read runs; the token is fake and the
  # host is a placeholder, because `curl` below is a stub that never leaves the box.
  printf 'https://lane:%s@%s\n' "faketoken" "gl-dcnf-rwn.example" > "$TMP/home/.git-credentials"
  chmod 600 "$TMP/home/.git-credentials"
  # Stub curl: serves the MR-label GET from a fixture file, and records the URL it was
  # asked for. Label answers are chosen from the URL's PROJECT, not from the MR number:
  # project 13 / dreamteam%2Fjack is the `by-jack` MR, every other project is not. That
  # makes the lookalike cases load-bearing — if normalisation collapses `jackit` onto
  # `jack`, the guard reads project 13 and sees `by-jack`, so the case goes red instead
  # of passing on a coincidence.
  cat > "$TMP/bin/curl" <<'STUB'
#!/usr/bin/env bash
url=""
for a in "$@"; do case "$a" in http://*|https://*) url="$a" ;; esac; done
printf '%s\n' "$url" >> "$STUB_LOG"
case "$url" in
  */api/v4/projects/*/merge_requests/*)
    case "$url" in
      */projects/13/*|*/projects/dreamteam%2Fjack/*|*/projects/dreamteam/jack/*)
        echo '{"iid":1152,"labels":["by-jack"],"state":"opened"}'; exit 0 ;;
      *)
        echo '{"iid":7,"labels":["bug"],"state":"opened"}'; exit 0 ;;
    esac ;;
esac
echo '{"message":"stub curl: unexpected call"}' >&2; exit 1
STUB
  chmod +x "$TMP/bin/curl"
  fails=0
  check() { # name expect mr_json command
    local name="$1" expect="$2" mrjson="$3" cmd="$4" out got
    printf '%s' "$mrjson" > "$TMP/mr.json"
    : > "$TMP/curl.log"
    out="$( printf '%s' "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":$(python3 -c 'import json,sys;print(json.dumps(sys.argv[1]))' "$cmd")}}" \
            | HOME="$TMP/home" PATH="$TMP/bin:$PATH" STUB_MR_JSON="$TMP/mr.json" STUB_LOG="$TMP/curl.log" \
              bash "$HERE/guard-by-jack-merge.sh" 2>/dev/null || true )"
    if printf '%s' "$out" | grep -q '"permissionDecision": "deny"'; then got=deny; else got=allow; fi
    if [ "$got" = "$expect" ]; then
      echo "ok:   $name -> $got"
    else
      echo "FAIL: $name -> $got (expected $expect); output: ${out:-<empty>}; label-read URL: $(cat "$TMP/curl.log" 2>/dev/null | tr '\n' ' ')" >&2
      fails=$((fails+1))
    fi
  }
  BYJACK='{"iid":1152,"labels":["by-jack"],"state":"opened"}'
  PLAIN='{"iid":7,"labels":["bug"],"state":"opened"}'
  API="https://gl-dcnf-rwn.example/api/v4"

  # --- the merge mutation, in every spelling: all DENY -----------------------
  check "numeric id"            deny "$BYJACK" "curl -X PUT $API/projects/13/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "URL-encoded path"      deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2Fjack/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "unencoded path"        deny "$BYJACK" "curl -X PUT $API/projects/dreamteam/jack/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "encoded, --request"    deny "$BYJACK" "curl --request POST $API/projects/dreamteam%2Fjack/merge_requests/1152/merge"
  check "encoded, --request="   deny "$BYJACK" "curl --request=PUT $API/projects/dreamteam%2Fjack/merge_requests/1152/merge"
  check "encoded, -X=PUT"       deny "$BYJACK" "curl -X=PUT $API/projects/dreamteam%2Fjack/merge_requests/1152/merge"
  check "encoded, merge-trains" deny "$BYJACK" "curl -X POST $API/projects/dreamteam%2Fjack/merge_trains/merge_requests/1152/merge"
  check "encoded, .git suffix"  deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2Fjack.git/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "encoded, mixed case"   deny "$BYJACK" "curl -X PUT $API/projects/DreamTeam%2FJack/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  # The shell removes these quotes, so this requests the Jack MR and must be denied.
  check "encoded, quote-split"  deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2F\"jack\"/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  # The shell removes the quotes and consumes the backslash, so each of these requests the
  # Jack MR. Matching raw text let every one of them through.
  check "quoted verb, -X\"PUT\""  deny "$BYJACK" "curl -X\"PUT\" $API/projects/13/merge_requests/1152/merge"
  check "quoted verb, --request=" deny "$BYJACK" "curl --request=PUT $API/projects/13/merge_requests/1152/merge"
  check "quoted verb, -X 'PUT'"  deny "$BYJACK" "curl -X 'PUT' $API/projects/13/merge_requests/1152/merge"
  check "backslash in ref"      deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2F\\jack/merge_requests/1152/merge"
  check "no iid, encoded"       deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2Fjack/merge_requests/merge"

  # --- read-only GETs are allowed, in every spelling -------------------------
  check "GET numeric"           allow "$BYJACK" "curl $API/projects/13/merge_requests/1152"
  check "GET encoded path"      allow "$BYJACK" "curl $API/projects/dreamteam%2Fjack/merge_requests/1152"
  check "GET encoded, grep"     allow "$BYJACK" "curl -s $API/projects/dreamteam%2Fjack/merge_requests/1152 | grep labels"

  # --- nothing else is widened ----------------------------------------------
  check "other project, merge"  allow "$PLAIN"  "curl -X PUT $API/projects/99/merge_requests/7/merge"
  check "other project, enc"    allow "$PLAIN"  "curl -X PUT $API/projects/other%2Fthing/merge_requests/7/merge"
  # A project whose name merely SHARES a prefix with the Jack project is not the Jack
  # project. `rstrip('.git')` used to collapse all of these onto `dreamteam/jack` and then
  # read project 13's MR of the same number — a false deny for an unrelated project.
  for lookalike in jackit jackt jackiiii jack.t; do
    check "lookalike: $lookalike" allow "$PLAIN" "curl -X PUT $API/projects/dreamteam%2F$lookalike/merge_requests/7/merge -d merge_when_pipeline_succeeds=true"
  done
  check "unrelated command"     allow "$BYJACK" "git status --short"

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) wrong" >&2
    exit 1
  fi
  echo "SELF-TEST PASS: the merge mutation is denied in numeric-id, URL-encoded-path and unencoded-path form; read-only GETs are allowed in every spelling; other projects and unrelated commands are untouched."
  exit 0
fi

input="$(cat)"
cmd="$(printf '%s' "$input" | python3 -c '
import json, sys
try:
    print(json.load(sys.stdin).get("tool_input", {}).get("command", ""))
except Exception:
    print("")
' 2>/dev/null)"
[ -n "$cmd" ] || exit 0

# Every match below runs on the SHELL-NORMALISED command, not the raw text: the shell
# removes quotes and consumes backslashes before curl sees the command, so a guard that
# matched raw text would be walked around by `-X"PUT"` or `dreamteam%2F\jack`.
norm="$(normalize "$cmd")"

# --- Is this a GitLab MR merge / auto-merge mutation at all? -----------------
case "$norm" in
  *merge_requests/*|*merge_trains*) : ;;
  *) exit 0 ;;
esac

# A mutation is a write verb in ANY spelling curl accepts. `--request=PUT` (the `=` form) and
# `-X"PUT"` (the quoted form) each slipped through an earlier pattern, which is the same class
# of hole as #483: one spelling of the same call walking around the guard. The alternatives
# cover `-X PUT`, `-XPUT`, `-X=PUT`, `--request PUT`, `--request=PUT`, and the auto-merge
# arming form that needs no verb at all.
if ! printf '%s' "$norm" | grep -Eqi '(-X|--request)[[:space:]]*=?[[:space:]]*-?(PUT|POST|PATCH)|-X=?(PUT|POST|PATCH)|merge_when_pipeline_succeeds'; then
  exit 0
fi

# --- Resolve project reference + MR iid --------------------------------------
parsed="$(parse "$norm")"
iid="$(printf '%s' "$parsed" | cut -f1)"
ref="$(printf '%s' "$parsed" | cut -f2)"
enc="$(printf '%s' "$parsed" | cut -f3)"

if [ -z "$iid" ] || [ -z "$ref" ]; then
  # A merge/merge-train mutation we cannot pin to an MR. Refuse only in the Jack project.
  # The test is normalised and decoded here too — matching the raw text left the encoded
  # spelling outside the refuse arm, so a caller could drop the iid and be allowed.
  if refs_jack "$norm"; then
    deny "by-jack guard: could not resolve the MR id from this merge/auto-merge call in the Jack project. Refusing (fail-closed). Only the supervisor merges Jack's MRs."
  fi
  exit 0
fi

# --- Read the MR's labels ----------------------------------------------------
# The URL-encoded ref is used so every spelling of the project reaches the same MR.
cred="$HOME/.git-credentials"
line="$(grep -m1 'gl-dcnf-rwn' "$cred" 2>/dev/null || true)"
if [ -z "$line" ]; then
  is_jack "$ref" && deny "by-jack guard: no GitLab credential to verify MR !$iid labels. Refusing (fail-closed). Only the supervisor merges Jack's MRs."
  exit 0
fi
rest="${line#*://}"; userpass="${rest%@*}"; host="${rest#*@}"; tok="${userpass#*:}"
cfg="$(mktemp)"; chmod 600 "$cfg"
printf 'header = "PRIVATE-TOKEN: %s"\n' "$tok" > "$cfg"
trap 'rm -f "$cfg"' EXIT

body="$(curl -sk --max-time 10 -K "$cfg" "https://$host/api/v4/projects/$enc/merge_requests/$iid" 2>/dev/null)"

labels="$(printf '%s' "$body" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
    names = d.get("labels") or []
    print(",".join(names) if names else "__NONE__")
except Exception:
    print("__UNRESOLVED__")
' 2>/dev/null)"

if [ -z "$labels" ] || [ "$labels" = "__UNRESOLVED__" ]; then
  is_jack "$ref" && deny "by-jack guard: could not read labels for MR !$iid (API error). Refusing (fail-closed). Only the supervisor merges Jack's MRs."
  exit 0
fi

if printf '%s' "$labels" | tr ',' '\n' | grep -Fxq 'by-jack'; then
  deny "MR !$iid is labelled by-jack. Operator rule: only the supervisor reviews and merges Jack's MRs — lanes must not merge or arm auto-merge (MWPS) on them, even on green. This call was blocked before execution."
fi

exit 0
