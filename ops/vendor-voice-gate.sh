#!/usr/bin/env bash
# Vendor-voice gate (#154, gate half of #153): Jack's OWN emitted text must not name the vendor,
# AND the load-bearing strings that must SURVIVE the scrub must be present and reachable.
#
#   ops/vendor-voice-gate.sh [--bin PATH] [--tree PATH]
#   ops/vendor-voice-gate.sh --self-test
#
# It fails in BOTH directions, and the second is the unusual one:
#
#   A. RED when a vendor name (claude/anthropic) appears in Jack's OWN emitted text. It reads the
#      BUILT BINARY — `strings`, plus `--help` and `--version` output — not just a grep of crates/.
#      The banner `about = "Jack, a fork of Claude Code"` sat in plain sight at main.rs:60 and was
#      missed because a sweep looked at the system prompt: a source grep with the WRONG SCOPE is how
#      this got here. Anything not on the allowlist below is RED.
#
#   B. RED when a LOAD-BEARING string is MISSING. `anthropic-version`/`anthropic-beta` ARE the
#      Messages API wire format; `DENYLIST = [anthropic.com, statsig.com, sentry.io]` exists to
#      BLOCK those hosts. A careless scrub deletes them and STILL COMPILES — every request fails, or
#      Jack silently regains telemetry egress. Asserted statically (the strings are present in the
#      tree) AND behaviourally (a request to a denylisted host is actually refused — a denylist
#      constant nothing consults is the "implemented, tested, called by nothing" failure: #127/#140/#135).
#
# It deliberately starts RED on real main: the gate goes in BEFORE the scrub (#153).
#
# SCOPE — emitted output ONLY. Direction A reads the BUILT BINARY and its output; it does NOT scan
# the tree for vendor names. The tree is read only by direction B, and only to assert the
# load-bearing strings are PRESENT — never to flag one. This is deliberate: `conformance/fixtures/**`
# (e.g. `mcp/bridging.json`, a CAPTURE of the reference's wire traffic carrying `claudecode/toolUseId`)
# and `docs/provenance/**` (observation records) are EVIDENCE. A gate that pressured someone into
# editing them would convert a fixture that can fail into one that proves whatever Jack happens to
# do. If a tree vendor-scan is ever added here, it MUST exclude `conformance/fixtures/**` and
# `docs/provenance/**` — see `TREE_VENDOR_EXCLUDE` below.
#
# Exit: 0 GREEN; 1 RED; 2 usage/precondition error (never a vacuous pass).
set -euo pipefail

self_path() {
  local s="$1"
  case "$s" in
    */*) printf '%s/%s\n' "$(cd "$(dirname "$s")" && pwd)" "$(basename "$s")" ;;
    *)   command -v -- "$s" 2>/dev/null || printf '%s\n' "$s" ;;
  esac
}
SELF="$(self_path "$0")"
HERE="$(cd "$(dirname "$SELF")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"

refuse() { echo "vendor-voice-gate: $1" >&2; exit 2; }

# ---------------------------------------------------------------------------------------------
# THE ALLOWLIST — vendor tokens that MAY appear in the binary. `token<TAB>reason`; the reason is
# REQUIRED (an allowlist without reasons rots into "whatever was there when someone last ran it").
# It is #153 CLASS 4 ONLY — the wire protocol, the egress denylist, and the egress purpose label.
# The operator ruled the former "reserved interop keys" (claudecode/toolUseId, claude_code_version)
# IN: they are scrubbed like any other vendor name, so they are NOT listed here (docs/operator-
# decisions.md, `52ea409`). `anthropic.com` is the only denylist host carrying a vendor word.
ALLOW_STR=$'anthropic-version\tMessages API wire-format header name — delete it and EVERY request fails (#153 class 4)\n'
ALLOW_STR+=$'anthropic-beta\tMessages API wire-format header name — delete it and EVERY request fails (#153 class 4)\n'
ALLOW_STR+=$'anthropic.com\tdenylist host — the string exists to BLOCK it; scrub it and Jack can phone home again (#153 class 4)\n'
ALLOW_STR+=$'inference:anthropic-sdk-client\tegress purpose label used for call-site matching (#153 class 4)\n'

# REQUIRED (direction B, static) — must be PRESENT in the tree. `token<TAB>reason`.
REQUIRED_STR=$'anthropic-version\tMessages API wire-format header (#153 class 4)\n'
REQUIRED_STR+=$'anthropic-beta\tMessages API wire-format header (#153 class 4)\n'
REQUIRED_STR+=$'anthropic.com\tdnylisted host that must stay blocked (#153 class 4)\n'
REQUIRED_STR+=$'statsig.com\tdnylisted host that must stay blocked (#153 class 4)\n'
REQUIRED_STR+=$'sentry.io\tdnylisted host that must stay blocked (#153 class 4)\n'
REQUIRED_STR+=$'inference:anthropic-sdk-client\tegress purpose label for call-site matching (#153 class 4)\n'

# EVIDENCE that a vendor scan must never pressure into edits (see SCOPE). Unused today — direction A
# is binary-only — but declared so any future tree vendor-scan prunes exactly these, and so the
# self-test can prove the paths it names are the ones left alone.
TREE_VENDOR_EXCLUDE=( 'conformance/fixtures' 'docs/provenance' )

_tokens()  { printf '%s' "$1" | sed -n 's/\t.*//p'; }
# is_allowed <line> : 0 iff removing every allowlisted token from the line leaves NO vendor word.
# `strings` concatenates adjacent constants, so an allowlisted token is often embedded in a longer
# blob — an exact match would false-positive. Substring removal is the honest test: whatever vendor
# text SURVIVES the allowlist is what is flagged.
is_allowed() {
  local line="$1" t esc
  while IFS= read -r t; do
    [ -n "$t" ] || continue
    esc="$(printf '%s' "$t" | sed 's/\./\\./g')"
    line="$(printf '%s' "$line" | sed "s|$esc||gI")"
  done < <(_tokens "$ALLOW_STR")
  ! printf '%s' "$line" | grep -qiE 'claude|anthropic'
}

# ---------------------------------------------------------------------------------------------
# direction A: vendor names in the built binary's emitted text.
scan_direction_a() {
  local bin="$1" tmp; tmp="$(mktemp)"; local hits=0
  { strings "$bin" 2>/dev/null || true; \
    "$bin" --help 2>&1 || true; \
    "$bin" --version 2>&1 || true; } | grep -iE 'claude|anthropic' > "$tmp" || true
  local line
  while IFS= read -r line; do
    is_allowed "$line" && continue
    echo "  A/vendor-in-binary: $(printf '%s' "$line" | cut -c1-120)" >&2
    hits=$((hits + 1))
  done < "$tmp"
  rm -f "$tmp"
  printf '%s' "$hits"
}

# direction B (static): required strings present in the tree.
scan_direction_b_static() {
  local tree="$1" hits=0 t
  while IFS= read -r line; do
    t="$(printf '%s' "$line" | sed -n 's/\t.*//p')"
    [ -n "$t" ] || continue
    grep -rqF -- "$t" "$tree" 2>/dev/null || { echo "  B/missing-load-bearing: '$t' is ABSENT from $tree" >&2; hits=$((hits + 1)); }
  done <<< "$(printf '%s' "$REQUIRED_STR")"
  printf '%s' "$hits"
}

# direction B (behavioural): a request to a denylisted host is actually refused.
#
# #162 RE-POINTED this from `anthropic.com` to `statsig.com`: the denylist is now scoped BY PURPOSE,
# so a user-initiated WebFetch to a public DOC host (`docs.anthropic.com`) is ALLOWED while the
# telemetry endpoints stay blocked. This is a re-point, not a weakening — the check still asserts a
# denylisted host is refused; it moved to a host that is still blocked.
scan_direction_b_behaviour() {
  local bin="$1" out hits=0
  out="$("$bin" --invoke-tool WebFetch --input '{"url":"https://statsig.com","prompt":"x"}' 2>&1 || true)"
  if ! printf '%s' "$out" | grep -q '"status":"error"' || ! printf '%s' "$out" | grep -qiE 'block|refus|deny'; then
    echo "  B/denylist-not-enforced: a WebFetch to https://statsig.com was NOT refused (the denylist is not consulted): $(printf '%s' "$out" | cut -c1-120)" >&2
    hits=$((hits + 1))
  fi
  printf '%s' "$hits"
}

gate() {
  local bin="$1" tree="$2"
  [ -x "$bin" ] || refuse "binary '$bin' not found/executable (pass --bin; CI supplies the artifact)"
  [ -d "$tree" ] || refuse "tree '$tree' is not a directory"
  local a b c total
  echo "vendor-voice-gate: bin=$bin tree=$tree"
  a="$(scan_direction_a "$bin")"
  b="$(scan_direction_b_static "$tree")"
  c="$(scan_direction_b_behaviour "$bin")"
  total=$((a + b + c))
  if [ "$total" -ne 0 ]; then
    echo "vendor-voice-gate: RED — $a vendor-name(s) in the binary, $b load-bearing string(s) missing, $c denylist behaviour failure(s)." >&2
    return 1
  fi
  echo "vendor-voice-gate: GREEN — no unlisted vendor name in the binary; every load-bearing string present and the denylist enforced in behaviour."
  return 0
}

# =============================================================================================
# --self-test: builds a scratch tree + a fake binary, and drives a COPY of this script. No build,
# no network. The COPY is exercised (a marker proves it), never the original by absolute path.
do_self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  local fails=0
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  # the tool under test, as a COPY under a new name, with an observable marker after the shebang.
  mkdir -p "$tmp/ops"
  awk 'NR==1{ print; print "printf \"VENDOR-VOICE-COPY\\n\" >&2"; next } { print }' "$SELF" > "$tmp/ops/vendor-voice-gate.sh"
  chmod +x "$tmp/ops/vendor-voice-gate.sh"
  local GATE="$tmp/ops/vendor-voice-gate.sh"

  make_tree() {  # $1 = dir ; $2 = variant (clean|no-version|no-denylist)
    mkdir -p "$1/crates/jack-provider/src" "$1/crates/jack-sandbox/src"
    {
      case "$2" in no-version) : ;; *) printf 'pub const V: &str = "anthropic-version";\n' ;; esac
      printf 'pub const B: &str = "anthropic-beta";\n'
    } > "$1/crates/jack-provider/src/wire.rs"
    {
      case "$2" in
        no-denylist) printf 'pub const DENYLIST: &[&str] = &["statsig.com", "sentry.io"];\n' ;;
        *) printf 'pub const DENYLIST: &[&str] = &["anthropic.com", "statsig.com", "sentry.io"];\n' ;;
      esac
      printf 'pub const P: &str = "inference:anthropic-sdk-client";\n'
    } > "$1/crates/jack-sandbox/src/egress.rs"
  }
  make_bin() {  # $1 = path ; $2 = variant (clean|vendor-banner|allows-egress)
    local help='Jack - a command-line coding agent'
    [ "${2:-}" = vendor-banner ] && help='Jack, a fork of Claude Code'
    local wf='{"content":"[local-only] Blocked outbound call","data":null,"status":"error","tool":"WebFetch"}'
    [ "${2:-}" = allows-egress ] && wf='{"content":"ok","data":null,"status":"ok","tool":"WebFetch"}'
    {
      printf '#!/usr/bin/env bash\n'
      # allowlisted tokens as bare words inside a never-called function -> their own strings
      printf 'unused_tokens() {\n'
      _tokens "$ALLOW_STR"
      [ "${2:-}" = reserved ] && printf 'claudecode/toolUseId\n'
      printf '}\n'
      printf 'case "${1:-}" in\n'
      printf '  --help) printf "%%s\\n" %s ; exit 0 ;;\n' "'$help'"
      printf '  --version) printf "%%s\\n" "jack 0.0.0" ; exit 0 ;;\n'
      printf '  --invoke-tool) [ "${2:-}" = WebFetch ] && printf "%%s\\n" %s ; exit 0 ;;\n' "'$wf'"
      printf 'esac\nexit 0\n'
    } > "$1"
    chmod +x "$1"
  }

  make_tree "$tmp/clean" clean;           make_bin "$tmp/bin-clean" clean
  make_tree "$tmp/nover" no-version;      ( make_bin "$tmp/bin-nover" clean )
  make_tree "$tmp/nodeny" no-denylist;    make_bin "$tmp/bin-nodeny" clean
  make_tree "$tmp/vb" clean;              make_bin "$tmp/bin-vb" vendor-banner
  make_tree "$tmp/egr" clean;             make_bin "$tmp/bin-egr" allows-egress
  make_tree "$tmp/evidence" clean;        make_bin "$tmp/bin-res" reserved
  mkdir -p "$tmp/evidence/${TREE_VENDOR_EXCLUDE[0]}/mcp" "$tmp/evidence/${TREE_VENDOR_EXCLUDE[1]}"
  printf '{"key":"claudecode/toolUseId"}\n' > "$tmp/evidence/${TREE_VENDOR_EXCLUDE[0]}/mcp/bridging.json"
  printf 'observed claudecode/toolUseId\n'  > "$tmp/evidence/${TREE_VENDOR_EXCLUDE[1]}/obs.md"

  run() { "$GATE" --bin "$1" --tree "$2" 2>&1; }   # the COPY runs

  # 1. clean -> GREEN (and the copy marker proves the copy executed)
  if out="$(run "$tmp/bin-clean" "$tmp/clean")"; then
    printf '%s' "$out" | grep -q 'VENDOR-VOICE-COPY' \
      && ok "copy control: the run printed the COPY marker (the copy executed, not the original)" \
      || bad "copy control: marker absent — the original may have run instead"
    ok "clean -> GREEN (no vendor in the binary, load-bearing strings present, denylist enforced)"
  else
    bad "clean: expected GREEN, got: $out"
  fi

  # 2. a vendor name in the binary's --help banner -> RED (direction A)
  if out="$(run "$tmp/bin-vb" "$tmp/clean")"; then
    bad "vendor-banner: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'A/vendor-in-binary' && printf '%s' "$out" | grep -qi 'fork of Claude Code'; then
    ok "vendor-banner RED — $(printf '%s' "$out" | grep -m1 'A/vendor-in-binary' | cut -c1-90)"
  else
    bad "vendor-banner: RED for the WRONG reason: $out"
  fi

  # 3. anthropic-version deleted from the tree -> RED (direction B static)
  if out="$(run "$tmp/bin-nover" "$tmp/nover")"; then
    bad "no-version: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q "B/missing-load-bearing: 'anthropic-version'"; then
    ok "missing anthropic-version RED — $(printf '%s' "$out" | grep -m1 'B/missing' | cut -c1-80)"
  else
    bad "no-version: RED for the WRONG reason: $out"
  fi

  # 4. a denylist entry deleted from the tree -> RED (direction B static)
  if out="$(run "$tmp/bin-nodeny" "$tmp/nodeny")"; then
    bad "no-denylist: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q "B/missing-load-bearing: 'anthropic.com'"; then
    ok "missing denylist entry RED — $(printf '%s' "$out" | grep -m1 'B/missing' | cut -c1-80)"
  else
    bad "no-denylist: RED for the WRONG reason: $out"
  fi

  # 5. a denylist that is NOT consulted -> RED (direction B behavioural)
  if out="$(run "$tmp/bin-egr" "$tmp/egr")"; then
    bad "denylist-not-consulted: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'B/denylist-not-enforced'; then
    ok "denylist-not-consulted RED — $(printf '%s' "$out" | grep -m1 'B/denylist-not-enforced' | cut -c1-80)"
  else
    bad "denylist-not-consulted: RED for the WRONG reason: $out"
  fi

  # 6. a former "reserved" interop key is NO LONGER allowlisted -> RED (operator ruled it in, 52ea409)
  if out="$(run "$tmp/bin-res" "$tmp/clean")"; then
    bad "reserved-key: expected RED (claudecode/toolUseId is no longer allowlisted), got GREEN"
  elif printf '%s' "$out" | grep -q 'A/vendor-in-binary'; then
    ok "reserved-key RED — claudecode/toolUseId is no longer allowlisted; it is a vendor name like any other"
  else
    bad "reserved-key: RED for the WRONG reason: $out"
  fi

  # 7. EVIDENCE is NOT punished: a tree holding the reference capture + observation records -> GREEN
  if out="$(run "$tmp/bin-clean" "$tmp/evidence")"; then
    ok "evidence not punished — a tree with claudecode/toolUseId under ${TREE_VENDOR_EXCLUDE[0]}/ and ${TREE_VENDOR_EXCLUDE[1]}/ is GREEN (direction A is binary-only)"
  else
    bad "evidence punished — the gate went RED on a legitimate capture/observation record: $out"
  fi

  # 8. every allowlist entry carries a reason (the file's own claim)
  n_entries="$(printf '%s' "$ALLOW_STR" | grep -c .)"
  n_reasons="$(printf '%s' "$ALLOW_STR" | grep -c $'\t..')"
  if [ "$n_entries" = "$n_reasons" ] && [ "$n_entries" -ge 3 ]; then
    ok "allowlist: all $n_entries tokens carry a reason (class 4 only)"
  else
    bad "allowlist: $n_entries tokens, $n_reasons with a reason (need >=3, each with a reason)"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: clean GREEN; vendor-in-binary, a former reserved key, missing anthropic-version, missing denylist entry, and an unconsulted denylist all RED; a tree holding the reference capture/provenance is GREEN (evidence not punished); the copy is exercised; the allowlist (class 4 only) carries reasons."
  exit 0
}

# ---------------------------------------------------------------------------------------------
case "${1:-}" in
  --self-test) do_self_test ;;
  ""|--help|-h)
    echo "usage: ops/vendor-voice-gate.sh [--bin PATH] [--tree PATH]   (default bin: \$JACK_BIN or target/debug/jack)" >&2
    echo "       ops/vendor-voice-gate.sh --self-test" >&2
    exit 2 ;;
esac

BIN=""; TREE=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --bin)  BIN="${2:?--bin needs a path}"; shift 2 ;;
    --tree) TREE="${2:?--tree needs a path}"; shift 2 ;;
    *) refuse "unknown option '$1'" ;;
  esac
done
[ -n "$BIN" ]  || BIN="${JACK_BIN:-$ROOT/target/debug/jack}"
[ -n "$TREE" ] || TREE="$ROOT"
gate "$BIN" "$TREE"
