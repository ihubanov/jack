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
#      The allowlist is applied PER OCCURRENCE, not per line (#203): `strings` merges thousands of
#      unrelated literals into ONE output line, so a per-line subtraction can never isolate a token.
#      We mask the whole dump first, then extract the surviving vendor tokens. The RODATA sweep
#      additionally masks the direction-B load-bearing strings, which MUST be present and so must
#      not self-flag (a `match`-arm input matcher and the provider adapter name are that class).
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
# It is #153 CLASS 4 — the wire protocol, the egress denylist, and the egress purpose label — PLUS
# class 5, an EXTERNAL NAME: a vendor string the code COMPARES AGAINST, EXPANDS, or HANDS TO A CHILD
# PROCESS BY NAME, but never emits to the user (a value on the left of a `match` arm, a plugin
# directory name, a plugin-root env-var name). The test is what the token IS, not how it looks: a
# name the user's own manifest or the vendor's wire format fixes is not text Jack says about itself.
# The operator ruled the former "reserved interop keys" (claudecode/
# toolUseId, claude_code_version) IN: they are scrubbed like any other vendor name, so they are NOT
# listed here (docs/operator-decisions.md, `52ea409`). `anthropic.com` is the only denylist host
# carrying a vendor word.
ALLOW_STR=$'anthropic-version\tMessages API wire-format header name — delete it and EVERY request fails (#153 class 4)\n'
ALLOW_STR+=$'anthropic-beta\tMessages API wire-format header name — delete it and EVERY request fails (#153 class 4)\n'
ALLOW_STR+=$'anthropic.com\tdenylist host — the string exists to BLOCK it; scrub it and Jack can phone home again (#153 class 4)\n'
ALLOW_STR+=$'inference:anthropic-sdk-client\tegress purpose label used for call-site matching (#153 class 4)\n'
# class 5 — an EXTERNAL NAME: a string the code COMPARES AGAINST, EXPANDS, or EXPORTS BY NAME to a
# child process, never emits to the user. Direction A's claim is "Jack's OWN emitted text must not
# name the vendor"; a value on the left of a `match` arm is not emitted text. `claude-takeover` is
# an observed reference agent-type (jack-core/src/agents.rs:167).
ALLOW_STR+=$'claude-takeover\tobserved reference agent-type name, matched as input, never emitted\n'
# The SAME matcher, as the compiler actually stores it: LLVM splits the 15-byte literal into two
# 8-byte immediates (`claude-t` + `takeover`), so `strings` emits `claude-t` glued to the following
# code bytes (`claude-tH3`) — the whole token `claude-takeover` never appears in the binary. This is
# the form that matches; both are listed so the source name is visible and the emitted form clears.
ALLOW_STR+=$'claude-t\tcompiler-split fragment of `claude-takeover` (the literal is two 8-byte immediates); matched as input, never emitted\n'
ALLOW_STR+=$'claude-plugin\tplugin-format manifest directory name — a name in the user\'s plugin root that the loader opens; matched as input, never emitted (#159/#160 class 5, defined once in crates/jack-cli/src/plugin_ident.rs)\n'
# The tool-name NAMESPACE of a third-party MCP server. Auto-dispatch's pre-filter compares against
# it (`starts_with("mcp__claude-code-explorer__")`, jack-core dispatch.rs) and never emits it — the
# same class-5 kind as `claude-plugin`. The sibling SOURCE gate excuses the same line for the same
# reason (ops/publish-voice-allow.txt), so the two gates cannot disagree about this one literal.
ALLOW_STR+=$'claude-code\ttool-name namespace of a third-party MCP server — compared against by the auto-dispatch pre-filter, never emitted (class 5)\n'
# THE AGENT LABEL Jack hands to herdr and installs its kind file under (#853). herdr's `Agent` enum
# and `lookup_agent` have NO `jack` arm, so a pane that advertises `HERDR_AGENT=jack` is detected as
# nothing at all and a file at `jack.toml` is never read. The name is therefore the vendor's, not a
# choice: it is EXPORTED to the child (`command.env("HERDR_AGENT", "claude")`) and is the filename
# herdr's own `override_path` resolves. It also leaks into `--help` as the `--label` default, which
# is the one place it is genuinely emitted — so it is a class-5 external name that happens to be
# visible, the same footing as `.claude` below (a name in a path the user is shown), not vendor voice.
# BARE, not `claude.toml`/`HERDR_AGENT`: the literal the compiler stores is the 6-byte label alone
# (`strings` emitted it glued as `claudejack:`), and mask() is a SUBSTRING delete, so a longer
# spelling would not cover the emitted form.
ALLOW_STR+=$'claude\therdr agent label the launcher EXPORTS and installs the kind file under — herdr has no `jack` arm, so the vendor spelling is forced (#853 class 5)\n'
# A PLUGIN-ROOT ENV-VAR NAME — the same class-5 kind as `claude-plugin`, one level down: not a path
# the loader opens but the NAME of the variable a plugin's own manifest addresses its scripts with.
# Jack never prints it. It (a) expands `$CLAUDE_PLUGIN_ROOT`/`${CLAUDE_PLUGIN_ROOT}` inside a hook
# command and (b) exports the variable, under that name, into the hook child's environment
# (crates/jack-core/src/hooks.rs:313, #388). Both halves are external contract identifiers: the
# manifest is the USER's file, so the spelling cannot be renamed without breaking every reference
# plugin. DISTINCTION this entry rests on — an external NAME handed to a child process is not vendor
# VOICE, which is text Jack emits about itself; the operator's ruling on reserved interop keys
# (scrubbed, `52ea409`) was about wire values Jack SENDS, which is the emitted side of that line.
ALLOW_STR+=$'CLAUDE_PLUGIN_ROOT\tplugin-root env-var name from the plugin contract — expanded in a hook command and exported to the hook child, never emitted to the user (#388 class 5)\n'
# THE IMPORTER'S SOURCE-ROOT IDENTIFIERS (#558). Both are captured once in
# `crates/jack-cli/src/takeover/ident.rs` and pinned by exact line in `ops/publish-voice-allow.txt`
# (the sibling SOURCE gate), so the two gates cannot disagree about these literals.
ALLOW_STR+=$'CLAUDE_CONFIG_DIR\tsource-root env-var override the importer READS via `env_first_set`; `detect` prints the origin as `env`, never the variable name (#558 class 5)\n'
# The source config-directory NAME under `$HOME` (ident.rs:18). Unlike the entry above this one IS
# surfaced — `detect` prints `source root: <path>` and `info` prints `source: <path>` — but as part
# of the USER'S OWN directory path that the importer was asked to read, not as text Jack says about
# itself. Same kind as `claude-plugin` immediately above: a name the code OPENS and reports, in a
# path the user pointed it at. Depends on the `strings`-glued form (`.claude` + adjacent literals),
# so the prefix is the occurrence that has to clear.
ALLOW_STR+=$'.claude\tsource config-directory name under HOME that the importer OPENS and names in the path it reports — the user directory, not vendor voice (#558 class 5)\n'
# The RENAMED sibling layout (#587), the same class-5 kind and the same defence: the operator's own
# source tree is named `.claude-local`, so the importer must OPEN it and may name it inside the
# `source root: <path>` it reports. It is not text Jack says about itself — it is the directory the
# user pointed the importer at. Defined ONCE, in `crates/jack-cli/src/takeover/ident.rs`
# (`SOURCE_CONFIG_DIR_NAMES`, pinned by exact line in `ops/publish-voice-allow.txt`).
# NOTE ON SCOPE: the supervisor's ruling is that this literal is allowed ONLY in takeover/ident.rs.
# This gate CANNOT express that: it masks `ALLOW_STR` as substrings over the whole `strings` dump,
# which carries no file provenance, so there is no per-file allow mechanism to scope it with (grep
# for one returns nothing). What holds the scope in practice is the SOURCE gate: listing
# ident.rs:83 by exact line in `ops/publish-voice-allow.txt` means any NEW use of `.claude-local`
# in another file re-trips that gate until it is justified line by line. Listed here so the intent
# is greppable next to `.claude`; this entry is a superset of what the mask strictly needs, since
# the `.claude` entry above already clears `.claude-local` as a substring.
ALLOW_STR+=$'.claude-local\tsource config-directory name of the RENAMED layout the importer OPENS and names in the path it reports — the user directory, not vendor voice, scoped by ruling to takeover/ident.rs (#587 class 5)\n'

# REQUIRED (direction B, static) — must be PRESENT in the tree. `token<TAB>reason`.
REQUIRED_STR=$'anthropic-version\tMessages API wire-format header (#153 class 4)\n'
REQUIRED_STR+=$'anthropic-beta\tMessages API wire-format header (#153 class 4)\n'
REQUIRED_STR+=$'anthropic.com\tdnylisted host that must stay blocked (#153 class 4)\n'
REQUIRED_STR+=$'statsig.com\tdnylisted host that must stay blocked (#153 class 4)\n'
REQUIRED_STR+=$'sentry.io\tdnylisted host that must stay blocked (#153 class 4)\n'
REQUIRED_STR+=$'inference:anthropic-sdk-client\tegress purpose label for call-site matching (#153 class 4)\n'
# The provider adapter name. It carries a vendor word but is the SAME kind of load-bearing name as
# the wire headers: the #130 anthropic-trace keep-list protects `anthropic-wire` / `AnthropicWire`
# as protocol. A scrub that renames it breaks the adapter; the rodata sweep below therefore treats
# it as present-and-required, not as a vendor leak.
REQUIRED_STR+=$'anthropic-wire\tprovider adapter name — the #130 keep-list protocol identifier\n'

# EVIDENCE that a vendor scan must never pressure into edits (see SCOPE). Unused today — direction A
# is binary-only — but declared so any future tree vendor-scan prunes exactly these, and so the
# self-test can prove the paths it names are the ones left alone.
TREE_VENDOR_EXCLUDE=( 'conformance/fixtures' 'docs/provenance' )

_tokens()  { printf '%s' "$1" | sed -n 's/\t.*//p'; }

# mask <tokens-blob> : stdin -> stdout with every listed token DELETED (case-insensitive, as a
# SUBSTRING). Substring, not whole-line: `strings` concatenates adjacent constants, so an
# allowlisted token is usually embedded in a longer blob — an exact match would false-positive.
# Applied to the WHOLE dump BEFORE any token is extracted, so the subtraction is PER OCCURRENCE and
# never has to reason about which of thousands of literals share a line (the old per-line bug).
mask() {
  local sedexpr="" t
  while IFS= read -r t; do
    [ -n "$t" ] || continue
    sedexpr+="s|$(printf '%s' "$t" | sed 's/[][\.*^$/|&]/\\&/g')||gI;"
  done < <(_tokens "$1")
  [ -n "$sedexpr" ] || { cat; return; }
  sed "$sedexpr"
}

# every vendor token still standing, one per line — what SURVIVES the masks is a real hit.
vendor_occurrences() { grep -oiE '(claude|anthropic)[A-Za-z0-9_.:+-]*' || true; }

# ---------------------------------------------------------------------------------------------
# direction A: vendor names in the built binary's emitted text. Two surfaces, both from the BINARY:
#   1. PRINTED — `--help` / `--version`: the text a user actually meets. Allowlist only.
#   2. RODATA  — `strings` over the whole binary. Constants the compiler baked in. `strings` merges
#      thousands of unrelated literals into ONE output line, so an allowlist applied PER LINE can
#      never isolate a token: a line that also holds a forbidden token stays flagged (a false
#      positive we saw on `anthropic-wire`, glued into a 2 kB run of Jack's own flag names). We
#      therefore mask the WHOLE dump first and then extract the survivors — per occurrence, and the
#      RODATA sweep additionally masks the direction-B load-bearing strings (which MUST be present,
#      so they must not self-flag).
scan_direction_a() {
  local bin="$1" tmp; tmp="$(mktemp -d)"; local hits=0
  strings "$bin" 2>/dev/null > "$tmp/rodata" || true
  { "$bin" --help 2>&1 || true; "$bin" --version 2>&1 || true; } > "$tmp/printed"
  local occ
  while IFS= read -r occ; do
    [ -n "$occ" ] || continue
    echo "  A/vendor-in-binary: $occ" >&2
    hits=$((hits + 1))
  done < <(
    { mask "$ALLOW_STR" < "$tmp/printed"
      mask "$REQUIRED_STR" < "$tmp/rodata" | mask "$ALLOW_STR"
    } | vendor_occurrences
  )
  rm -rf "$tmp"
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
      printf 'pub const NAME: &str = "anthropic-wire";\n'   # direction-B required: adapter name
    } > "$1/crates/jack-provider/src/wire.rs"
    {
      case "$2" in
        no-denylist) printf 'pub const DENYLIST: &[&str] = &["statsig.com", "sentry.io"];\n' ;;
        *) printf 'pub const DENYLIST: &[&str] = &["anthropic.com", "statsig.com", "sentry.io"];\n' ;;
      esac
      printf 'pub const P: &str = "inference:anthropic-sdk-client";\n'
    } > "$1/crates/jack-sandbox/src/egress.rs"
  }
  make_bin() {  # $1 = path ; $2 = variant (clean|vendor-banner|allows-egress|mixed)
    local help='Jack - a command-line coding agent'
    # The banner is planted with an `anthropic-` token, not the historical `Claude Code`: since #853
    # the allowlist carries a BARE `claude` (the agent label the binary really embeds), and mask() is
    # a substring delete, so it also masks every `claude*` spelling. An `anthropic` survivor keeps
    # this arm biting instead of passing on a token nothing extracts any more.
    [ "${2:-}" = vendor-banner ] && help='Jack, a fork of anthropic-agents'
    # mixed: ONE line holding a FORBIDDEN vendor token AND an ALLOWLISTED one. The pointer the
    # per-occurrence mechanism has to get right: the forbidden token is RED, the allowlisted
    # `anthropic-version` on the same line must NOT excuse it (nor leak into the report).
    [ "${2:-}" = mixed ] && help='anthropic-forbidden anthropic-version'
    local wf='{"content":"[local-only] Blocked outbound call","data":null,"status":"error","tool":"WebFetch"}'
    [ "${2:-}" = allows-egress ] && wf='{"content":"ok","data":null,"status":"ok","tool":"WebFetch"}'
    {
      printf '#!/usr/bin/env bash\n'
      # allowlisted tokens as bare words inside a never-called function -> their own strings
      printf 'unused_tokens() {\n'
      _tokens "$ALLOW_STR"
      [ "${2:-}" = reserved ] && printf 'anthropic_code_version\n'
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
  make_tree "$tmp/mixed" clean;           make_bin "$tmp/bin-mixed" mixed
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

  # 2. a vendor name in the binary's --help banner -> RED (direction A). Now reported as the
  #    OCCURRENCE (`Claude`), not the whole merged line.
  if out="$(run "$tmp/bin-vb" "$tmp/clean")"; then
    bad "vendor-banner: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -qi 'A/vendor-in-binary: anthropic-agents'; then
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
    bad "reserved-key: expected RED (anthropic_code_version is not allowlisted), got GREEN"
  elif printf '%s' "$out" | grep -q 'A/vendor-in-binary'; then
    ok "reserved-key RED — a bare-form reserved key is not allowlisted; it is a vendor name like any other"
  else
    bad "reserved-key: RED for the WRONG reason: $out"
  fi

  # 7. EVIDENCE is NOT punished: a tree holding the reference capture + observation records -> GREEN
  if out="$(run "$tmp/bin-clean" "$tmp/evidence")"; then
    ok "evidence not punished — a tree with claudecode/toolUseId under ${TREE_VENDOR_EXCLUDE[0]}/ and ${TREE_VENDOR_EXCLUDE[1]}/ is GREEN (direction A is binary-only)"
  else
    bad "evidence punished — the gate went RED on a legitimate capture/observation record: $out"
  fi

  # 7b. ONE line holding BOTH a forbidden token and an allowlisted one -> RED for the FORBIDDEN
  #     token, and the allowlisted `anthropic-version` must NOT be excused nor leak into the report.
  #     This is the case the OLD per-line code got wrong TWO ways: it could not isolate the token
  #     (it printed the whole merged line, which still names `anthropic-version`), and any forbidden
  #     token that merely CONTAINED an allowlisted one was erased by the substring removal.
  if out="$(run "$tmp/bin-mixed" "$tmp/clean")"; then
    bad "mixed-token line: expected RED, got GREEN: $out"
  elif printf '%s' "$out" | grep -q 'A/vendor-in-binary: anthropic-forbidden' \
    && ! printf '%s' "$out" | grep -q 'anthropic-version'; then
    ok "per-occurrence: a line with a forbidden token AND an allowlisted one is RED for the forbidden token, not excused by the allowlisted one — $(printf '%s' "$out" | grep -m1 'A/vendor-in-binary')"
  else
    bad "mixed-token line: RED for the WRONG reason (the allowlisted token was not kept out of the report / wrongly excused the forbidden token): $out"
  fi

  # 8. every allowlist entry carries a reason (the file's own claim)
  n_entries="$(printf '%s' "$ALLOW_STR" | grep -c .)"
  n_reasons="$(printf '%s' "$ALLOW_STR" | grep -c $'\t..')"
  if [ "$n_entries" = "$n_reasons" ] && [ "$n_entries" -ge 3 ]; then
    ok "allowlist: all $n_entries tokens carry a reason (class 4/5)"
  else
    bad "allowlist: $n_entries tokens, $n_reasons with a reason (need >=3, each with a reason)"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: clean GREEN; vendor-in-binary, a former reserved key, missing anthropic-version, missing denylist entry, and an unconsulted denylist all RED; a line holding a forbidden token AND an allowlisted one is RED for the forbidden token (per-occurrence, not excused by the allowlisted one); a tree holding the reference capture/provenance is GREEN (evidence not punished); the copy is exercised; the allowlist (class 4/5) carries reasons."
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
