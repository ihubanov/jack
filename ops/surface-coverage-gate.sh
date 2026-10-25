#!/usr/bin/env bash
# Surface-coverage gate (#156): does Jack implement the surface the reference advertises?
#
#   ops/surface-coverage-gate.sh <binary> [--capture FILE] [--declared FILE]
#   ops/surface-coverage-gate.sh --self-test
#
# WHY. The operator discovered Jack has no plugin functionality — 21 of 52 flags, 0 of 8
# subcommands — and everything needed to catch it was committed the whole time:
# `conformance/fixtures/core/cli-help.txt` is a capture of the FULL reference surface (52 flags, 8
# commands). It had only ever been used to diff help-text FORMATTING. Nothing asked it the one
# question that mattered. This gate asks it, every run.
#
# DIMENSIONS. Three, each from a capture of the reference: `flags`/`commands` from the top-level
# `cli-help.txt`; `subcommand`s (level 2, #164-#172) from the sibling `cli-subcommands-help.txt`
# (each `<cmd> --help`); `subsubcommand`s (level 3, #250) from the sibling `cli-subsubcommands-help.txt`
# (each `<cmd> <sub>[ <subsub>] --help`). A missing sibling capture SKIPS its dimension LOUDLY — it
# never silently reads as "no gap".
#
# THE POINT is the declared-gap file, not a count. A count threshold rots the first time someone
# bumps it; requiring the gap to be DECLARED ITEM BY ITEM means adding a feature and dropping one
# both force a visible edit:
#   * RED when an item is missing from Jack and is NOT declared;
#   * RED when a declared item is no longer missing — that declaration is now STALE and must go;
#   * GREEN only when the measured gap and the declared gap agree exactly.
#
# It parses the BINARY's `--help`, not the source: `main.rs` is where flags live, but `--help` is
# what the operator meets — the "Jack, a fork of Claude Code" banner sat in `main.rs:60` and every
# sweep missed it because the sweeps had the wrong scope.
#
# COLLATION. Every set is `LC_ALL=C sort`ed and the sort is ASSERTED (`sort -c`) before any `comm`.
# Without LC_ALL=C, `comm` silently emits a WRONG diff with only a stderr warning — the bug that
# made the first flag list report `--allow-no-guardrails` as missing when it was defined. A gate
# whose diff is quietly wrong is worse than no gate.
#
# Exit: 0 GREEN; 1 RED; 2 usage/precondition error.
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
CAPTURE_DEFAULT="$ROOT/conformance/fixtures/core/cli-help.txt"
DECLARED_DEFAULT="$ROOT/conformance/surface-gaps.txt"

refuse() { echo "surface-coverage-gate: $1" >&2; exit 2; }

# --- surface parsing ---------------------------------------------------------------------------
# flags: every `--long` token in the Options section of a help text.
extract_flags() {
  awk '/^Options:/{o=1;next} o&&/^[A-Za-z].*:$/{o=0} o{print}' "$1" \
    | grep -oE -- '--[A-Za-z][A-Za-z0-9-]*' || true
}
# commands: the leading name (before `|`/space) of each line in the Commands section.
extract_commands() {
  awk '/^Commands:/{c=1;next} c&&/^[A-Za-z].*:$/{c=0} c{print}' "$1" \
    | awk '{print $1}' | sed 's/|.*//' | grep -E '^[A-Za-z]' || true
}
# subcommands (level 2, #164-#172): from the per-command capture (each `<cmd> --help` delimited by
# `===== <cmd> --help =====`), the leading name of each line in that section's Commands block, as
# `cmd/sub`. `help` is excluded — it is the parser's auto-generated help, present in every command
# on BOTH sides, so it is not a gap.
extract_subcommands() {
  awk '
    /^===== / { cmd=$2; subsec=0; next }
    /^Commands:/ { subsec=1; next }
    subsec && /^[A-Za-z].*:$/ { subsec=0 }
    subsec && /^  [A-Za-z]/ { print cmd"/"$1 }
  ' "$1" | sed 's/|.*//' | grep -E '^[A-Za-z][A-Za-z0-9-]*/[A-Za-z][A-Za-z0-9-]*$' \
              | grep -v '/help$' || true
}
# the same, for a single command's help text ($1=cmd, $2=help file). A command line is indented by
# EXACTLY two spaces; example/continuation lines are indented four+ (commander's format).
extract_subcommands_single() {
  awk '/^Commands:/{c=1;next} c&&/^[A-Za-z].*:$/{c=0} c&&/^  [A-Za-z]/{print $1}' "$2" \
    | sed 's/|.*//' | grep -E '^[A-Za-z][A-Za-z0-9-]*$' | grep -v '^help$' \
    | sed "s#^#$1/#" || true
}
# sub-subcommands (level 3, #250): from the level-3 capture (each `<cmd> <sub> --help`, and for a
# two-level group also `<cmd> <sub> <subsub> --help`, delimited by `===== <cmd> <sub>[ <subsub>]
# --help =====`), the slash-joined path `<cmd>/<sub>[/<subsub>]` of the section header itself. The
# section IS the surface here (unlike level-2, which reads a sibling section's Commands block), so no
# Commands parsing is needed. `help` sections are excluded — the parser's auto-generated help exists
# on BOTH sides and is not a gap (same exclusion as level-2).
extract_subsubcommands() {
  sed -n 's/^===== \(.*\) --help =====$/\1/p' "$1" \
    | sed 's/|.*//' | tr ' ' '/' \
    | grep -E '^[A-Za-z][A-Za-z0-9-]*(/[A-Za-z][A-Za-z0-9-]*)+$' \
    | grep -vE '(^|/)help$' || true
}

norm()         { sed '/^[[:space:]]*$/d'; }
csort()        { norm | LC_ALL=C sort -u; }
assert_csorted(){ LC_ALL=C sort -c "$1" 2>/dev/null || refuse "internal: '$1' is not LC_ALL=C sorted — comm would emit a wrong diff"; }

# --- the gate ----------------------------------------------------------------------------------
gate() {
  local bin="$1" capture="$2" declared="$3"
  [ -x "$bin" ]      || refuse "binary '$bin' not found/executable (pass the path; CI supplies the artifact)"
  [ -f "$capture" ]  || refuse "capture '$capture' not found"
  [ -f "$declared" ] || refuse "declared-gap file '$declared' not found (a gate with no declaration is a count threshold)"

  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT

  "$bin" --help > "$tmp/jackhelp" 2>&1 || true
  extract_flags    "$capture"    | csort > "$tmp/ref_f";  assert_csorted "$tmp/ref_f"
  extract_flags    "$tmp/jackhelp" | csort > "$tmp/jk_f"; assert_csorted "$tmp/jk_f"
  extract_commands "$capture"    | csort > "$tmp/ref_c";  assert_csorted "$tmp/ref_c"
  extract_commands "$tmp/jackhelp" | csort > "$tmp/jk_c"; assert_csorted "$tmp/jk_c"

  # subcommands (level 2, the #164-#172 fold): the per-command capture is the sibling of the
  # top-level capture. When it is absent the level-2 dimension is NOT measured — reported LOUDLY,
  # never silently (a missing capture must not read as "no gap", and the declared rows must not
  # read as stale).
  local subcap; subcap="$(dirname "$capture")/cli-subcommands-help.txt"
  : > "$tmp/ref_s"; : > "$tmp/jk_s"
  if [ -f "$subcap" ]; then
    extract_subcommands "$subcap" | csort > "$tmp/ref_s"; assert_csorted "$tmp/ref_s"
    local c
    while IFS= read -r c; do
      [ -n "$c" ] || continue
      "$bin" "$c" --help > "$tmp/jc_help" 2>&1 || true
      # Only a REAL subcommand may contribute level-2 rows. When `$c` is NOT one of Jack's
      # subcommands, `jack $c --help` prints the TOP-LEVEL help (the token is a prompt), whose
      # Commands block would falsely attribute Jack's OWN subcommands to the missing parent — e.g.
      # `jack plugin --help` would report plugin/install (#155 bucket D). A real subcommand's help
      # names `jack $c` in its Usage line; the top-level help does not.
      if grep -qE "^Usage:.*[^A-Za-z-]$c([^A-Za-z-]|$)" "$tmp/jc_help"; then
        extract_subcommands_single "$c" "$tmp/jc_help" >> "$tmp/jk_s"
      fi
    done < "$tmp/ref_c"
    csort < "$tmp/jk_s" > "$tmp/jk_s.2"; mv "$tmp/jk_s.2" "$tmp/jk_s"; assert_csorted "$tmp/jk_s"
  else
    echo "  NOTE: level-2 subcommand pass SKIPPED — no capture at $subcap (declared subcommand rows are NOT checked this run)" >&2
  fi

  # sub-subcommands (level 3, #250): the sibling level-3 capture holds `<cmd> <sub>[ <subsub>] --help`
  # for the leaves the level-2 dimension only lists by NAME. It measures the SAME names one level
  # deeper — the leaf's own `--help` surface must exist, not merely be advertised by its parent — plus
  # the two-level group's children (`plugin/marketplace/add` …). Absent capture => LOUDLY skipped.
  local sscap; sscap="$(dirname "$capture")/cli-subsubcommands-help.txt"
  : > "$tmp/ref_ss"; : > "$tmp/jk_ss"
  if [ -f "$sscap" ]; then
    extract_subsubcommands "$sscap" | csort > "$tmp/ref_ss"; assert_csorted "$tmp/ref_ss"
    local ss parent rest leaf c phf
    # VISIBILITY (same rule level 2 already applies via extract_subcommands_single): a leaf is part
    # of Jack's surface only if its PARENT's visible Commands block advertises it. Without this a
    # hidden refusal stub counts as implemented — `auth login|logout|status` are clap leaves with
    # `hide=true` (#155 bucket D), so `jack auth login --help` prints a Usage line and exits 0 while
    # `jack auth --help` lists nothing. Parsing is not shipping.
    local -A PARENTS=() VISIBLE=()
    while IFS= read -r ss; do
      [ -n "$ss" ] || continue
      parent="${ss%%/*}"; rest="${ss#*/}"; leaf="${rest%%/*}"
      if [ -z "${PARENTS[$parent]:-}" ]; then
        PARENTS[$parent]=1
        phf="$tmp/jp_${parent//[^A-Za-z0-9_]/_}_help"
        "$bin" "$parent" --help > "$phf" 2>&1 || true
        # Only a REAL subcommand's help lists ITS children: on a non-command, `jack <parent> --help`
        # prints the TOP-LEVEL help, whose Commands block would falsely vouch for every leaf.
        if grep -qE "^Usage:.*[^A-Za-z-]${parent}([^A-Za-z-]|$)" "$phf"; then
          while IFS= read -r c; do
            [ -n "$c" ] && VISIBLE[$c]=1
          done < <(extract_subcommands_single "$parent" "$phf")
        fi
      fi
      # shellcheck disable=SC2086
      "$bin" "$parent" ${rest//\// } --help > "$tmp/jss_help" 2>&1 || true
      # Only a REAL sub-subcommand may contribute level-3 rows (same guard as level-2, one level
      # deeper): when the path is not one Jack implements, `jack <parent> <sub> --help` prints an
      # ancestor's help, whose Usage line does NOT name the full `<parent> <sub> …` path. A real
      # leaf's Usage line does — `Usage: jack mcp add [options] …`. BOTH must hold: the leaf parses
      # AND its parent advertises it.
      if grep -qE "^Usage:.*[^A-Za-z-]${parent} ${rest//\// }([^A-Za-z-]|$)" "$tmp/jss_help" \
         && [ -n "${VISIBLE[$parent/$leaf]:-}" ]; then
        printf '%s\n' "$ss" >> "$tmp/jk_ss"
      fi
    done < "$tmp/ref_ss"
    csort < "$tmp/jk_ss" > "$tmp/jk_ss.2"; mv "$tmp/jk_ss.2" "$tmp/jk_ss"; assert_csorted "$tmp/jk_ss"
  else
    echo "  NOTE: level-3 sub-subcommand pass SKIPPED — no capture at $sscap (declared subsubcommand rows are NOT checked this run)" >&2
  fi

  LC_ALL=C comm -12 "$tmp/ref_f" "$tmp/jk_f" > "$tmp/impl_f"
  LC_ALL=C comm -23 "$tmp/ref_f" "$tmp/jk_f" > "$tmp/miss_f"
  LC_ALL=C comm -13 "$tmp/ref_f" "$tmp/jk_f" > "$tmp/extra_f"
  LC_ALL=C comm -12 "$tmp/ref_c" "$tmp/jk_c" > "$tmp/impl_c"
  LC_ALL=C comm -23 "$tmp/ref_c" "$tmp/jk_c" > "$tmp/miss_c"
  LC_ALL=C comm -13 "$tmp/ref_c" "$tmp/jk_c" > "$tmp/extra_c"
  LC_ALL=C comm -12 "$tmp/ref_s" "$tmp/jk_s" > "$tmp/impl_s"
  LC_ALL=C comm -23 "$tmp/ref_s" "$tmp/jk_s" > "$tmp/miss_s"
  LC_ALL=C comm -12 "$tmp/ref_ss" "$tmp/jk_ss" > "$tmp/impl_ss"
  LC_ALL=C comm -23 "$tmp/ref_ss" "$tmp/jk_ss" > "$tmp/miss_ss"

  echo "surface-coverage-gate: bin=$bin"
  # The three counts are printed AFTER the declaration is parsed (below), so `missing` can EXCLUDE
  # declared non-goals and `non-goal` can be its own column (#155).

  # declared gaps: kind|name|status|ref-or-reason
  local -A DECL=()
  local kind name status ref line
  while IFS='|' read -r kind name status ref; do
    [ -n "${kind:-}" ] || continue
    case "$kind" in \#*) continue ;; esac
    [ -n "${name:-}" ] || refuse "declared line has no name: '$kind|$name|...'"
    case "$status" in
      core-planned) [ -n "${ref:-}" ] || refuse "declared '$kind $name' is core-planned but carries no issue ref" ;;
      non-goal)     [ -n "${ref:-}" ] || refuse "declared '$kind $name' is non-goal but carries no reason" ;;
      hidden)       { [ -n "${ref:-}" ] && [ "$kind" = flag ]; } || refuse "declared '$kind $name' is hidden but is not a flag or carries no reason" ;;
      *)            refuse "declared '$kind $name' has unknown status '${status:-<none>}' (core-planned|non-goal|hidden)" ;;
    esac
    DECL["$kind:$name"]="$status|$ref"
  done < "$declared"

  # measured gap as "kind:name" keys
  local -A MEASURED=()
  while IFS= read -r line; do [ -n "$line" ] && MEASURED["flag:$line"]=1; done < "$tmp/miss_f"
  while IFS= read -r line; do [ -n "$line" ] && MEASURED["command:$line"]=1; done < "$tmp/miss_c"
  while IFS= read -r line; do [ -n "$line" ] && MEASURED["subcommand:$line"]=1; done < "$tmp/miss_s"
  while IFS= read -r line; do [ -n "$line" ] && MEASURED["subsubcommand:$line"]=1; done < "$tmp/miss_ss"

  local bad=0 k
  # missing & undeclared -> RED
  for k in "${!MEASURED[@]}"; do
    if [ -z "${DECL[$k]:-}" ]; then
      echo "  UNDECLARED GAP: $k is in the reference surface but not in Jack's --help, and is not declared" >&2
      bad=$((bad + 1))
    fi
  done
  # declared & no longer missing -> RED (stale)
  for k in "${!DECL[@]}"; do
    # A declared NON-GOAL is not stale when its path PARSES: #155 requires it to refuse BY NAME
    # (a real clap leaf that exits non-zero naming JACK_*), which the --help axis measures as
    # "implemented". Its validity is proven below BY EXECUTION, and a genuine implementation is
    # caught there as SILENT NON-GOAL, so the --help axis must not double-count it as stale.
    #
    # A declared HIDDEN item (#312) is not stale either: being absent from `--help` is its whole
    # point, and its ACCEPTANCE is proven below BY EXECUTION. The stale case it must not excuse is
    # a hidden item that no longer parses — that is the `HIDDEN BUT NOT ACCEPTED` RED.
    case "${DECL[$k]%%|*}" in non-goal|hidden) continue ;; esac
    if [ -z "${MEASURED[$k]:-}" ]; then
      echo "  STALE DECLARATION: $k is declared (${DECL[$k]}) but Jack NOW implements it — delete the entry" >&2
      bad=$((bad + 1))
    fi
  done

  # A NON-GOAL must be DEMONSTRATED BY EXECUTION, not merely declared (#155, operator ruling
  # 2026-10-14): run the shipped binary with the absent item and require a NON-ZERO exit AND a
  # message. A non-goal that is absent but SILENT is RED — silence is indistinguishable from an
  # oversight, which is the whole failure mode this file exists to end.
  local nong=0
  local kind name out rc
  local -a args=()
  for k in "${!DECL[@]}"; do
    [ "${DECL[$k]%%|*}" = non-goal ] || continue
    nong=$((nong + 1))
    kind="${k%%:*}"; name="${k#*:}"
    case "$kind" in
      subcommand|subsubcommand) IFS='/' read -r -a args <<< "$name" ;;
      *)                        args=("$name") ;;
    esac
    # `set -e` is on: capture the (EXPECTED) non-zero without aborting.
    if out="$("$bin" "${args[@]}" 2>&1)"; then rc=0; else rc=$?; fi
    # Non-zero AND a message that NAMES what Jack does instead — a pointer to the bring-your-own-
    # endpoint config (`JACK_*`). Silent, or a message that does not say what to use, is RED.
    if [ "$rc" -eq 0 ] || ! printf '%s' "$out" | grep -q 'JACK_'; then
      echo "  SILENT NON-GOAL: $k exits $rc without naming what Jack does instead (JACK_*) — an absent non-goal must REFUSE by name (#155)" >&2
      bad=$((bad + 1))
    fi
  done

  # A HIDDEN flag (#312) is ACCEPTED but deliberately absent from `--help`. Demonstrated BY
  # EXECUTION: the flag must still PARSE. The probe runs it under `--version`, which the CLI
  # short-circuits AFTER parsing every argument — a boolean no-op exits 0, a value-taking flag
  # exits non-zero NAMING the flag (a missing-value diagnostic), and a flag the binary no longer
  # knows is refused as `unexpected argument` (clap) or `unknown option`. Anything else is RED:
  # the declaration would otherwise excuse a flag that silently stopped existing.
  local hid_f=0 hid_f_m=0
  for k in "${!DECL[@]}"; do
    [ "${DECL[$k]%%|*}" = hidden ] || continue
    name="${k#*:}"
    hid_f=$((hid_f + 1))
    if out="$("$bin" "$name" --version 2>&1)"; then rc=0; else rc=$?; fi
    if [ "$rc" -eq 0 ]; then
      :
    elif printf '%s' "$out" | grep -qE 'unknown option|unexpected argument'; then
      echo "  HIDDEN BUT NOT ACCEPTED: $k is declared hidden, but the binary refuses '$name' as an unknown option" >&2
      bad=$((bad + 1))
    elif ! printf '%s' "$out" | grep -qF -- "$name"; then
      echo "  HIDDEN BUT UNPROBED: $k probe exits $rc without naming '$name' — cannot tell acceptance from a crash: $out" >&2
      bad=$((bad + 1))
    fi
    if [ -n "${MEASURED[$k]:-}" ]; then
      hid_f_m=$((hid_f_m + 1))
    elif grep -qxF -- "$name" "$tmp/impl_f"; then
      # The declaration's other premise, also by measurement: a `hidden` row claims the flag is
      # NOT in `--help`. If it is, the row now describes the opposite of the shipped surface
      # (someone dropped `hide = true`) — RED rather than a ledger that quietly lies.
      echo "  HIDDEN BUT ADVERTISED: $k is declared hidden, but Jack's --help lists '$name' — restore hide or drop the declaration" >&2
      bad=$((bad + 1))
    fi
  done
  # THE COUNTS (#155): implemented | missing | non-goal (+ `hidden`, #312, for flags only).
  # `missing` EXCLUDES declared non-goals — a non-goal is a deliberate absence, not a gap — and
  # `non-goal` is its own column, DEMONSTRATED by execution above. `missing` subtracts only the
  # non-goals that ARE missing: a non-goal whose path parses is not a gap at all (it is counted in
  # neither column's numerator, only as non-goal). A hidden flag is likewise not a gap: it is
  # absent by design and its acceptance is demonstrated by execution above.
  nong_f=0; nong_c=0; nong_s=0; nong_ss=0
  nong_f_m=0; nong_c_m=0; nong_s_m=0; nong_ss_m=0
  for k in "${!DECL[@]}"; do
    [ "${DECL[$k]%%|*}" = non-goal ] || continue
    case "${k%%:*}" in
      flag)          nong_f=$((nong_f + 1));   if [ -n "${MEASURED[$k]:-}" ]; then nong_f_m=$((nong_f_m + 1)); fi ;;
      command)       nong_c=$((nong_c + 1));   if [ -n "${MEASURED[$k]:-}" ]; then nong_c_m=$((nong_c_m + 1)); fi ;;
      subcommand)    nong_s=$((nong_s + 1));   if [ -n "${MEASURED[$k]:-}" ]; then nong_s_m=$((nong_s_m + 1)); fi ;;
      subsubcommand) nong_ss=$((nong_ss + 1)); if [ -n "${MEASURED[$k]:-}" ]; then nong_ss_m=$((nong_ss_m + 1)); fi ;;
    esac
  done
  echo "  flags:     implemented $(wc -l < "$tmp/impl_f") | missing $(( $(wc -l < "$tmp/miss_f") - nong_f_m - hid_f_m )) | non-goal $nong_f | hidden $hid_f | extra $(wc -l < "$tmp/extra_f")"
  echo "  commands:  implemented $(wc -l < "$tmp/impl_c") | missing $(( $(wc -l < "$tmp/miss_c") - nong_c_m )) | non-goal $nong_c | extra $(wc -l < "$tmp/extra_c")"
  echo "  subcmds:   implemented $(wc -l < "$tmp/impl_s") | missing $(( $(wc -l < "$tmp/miss_s") - nong_s_m )) | non-goal $nong_s"
  echo "  subsubcmds: implemented $(wc -l < "$tmp/impl_ss") | missing $(( $(wc -l < "$tmp/miss_ss") - nong_ss_m )) | non-goal $nong_ss"

  # extra is informational only — Jack's own flags (--no-guardrails, --dump-config) are legitimate.
  {
    while IFS= read -r line; do [ -n "$line" ] && echo "  extra flag (ok): $line"; done < "$tmp/extra_f"
    while IFS= read -r line; do [ -n "$line" ] && echo "  extra command (ok): $line"; done < "$tmp/extra_c"
  }

  if [ "$bad" -ne 0 ]; then
    echo "surface-coverage-gate: RED — the measured gap and the declared gap disagree ($bad item(s))." >&2
    return 1
  fi
  echo "surface-coverage-gate: GREEN — measured gap and declared gap agree item by item."
  return 0
}

# =============================================================================================
# --self-test: builds a scratch capture, a scratch declared file and a fake binary whose --help
# prints a controlled surface, and drives a COPY of this script. No build, no network.
do_self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  local fails=0
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  mkdir -p "$tmp/ops"
  awk 'NR==1{ print; print "printf \"SURFACE-COVERAGE-COPY\\n\" >&2"; next } { print }' "$SELF" \
    > "$tmp/ops/surface-coverage-gate.sh"
  chmod +x "$tmp/ops/surface-coverage-gate.sh"
  local GATE="$tmp/ops/surface-coverage-gate.sh"

  cat > "$tmp/capture.txt" <<'CAP'
Usage: claude [options] [command] [prompt]

Options:
  --alpha <x>                                       Alpha
  --beta                                            Beta
  --gamma                                           Gamma

Commands:
  mcp                                               MCP servers
  plugin|plugins                                    Plugins
CAP

  make_bin() {  # $1=path ; $2=help body
    {
      printf '#!/usr/bin/env bash\n'
      # `--help` prints the help; a BARE first arg with no --help models a REFUSED non-goal: non-zero
      # exit AND a message naming what Jack does instead (JACK_*). The #155 non-goal-execution check
      # requires exactly that, so the stub must be able to satisfy it (a silent stub is the RED case).
      printf 'case " $* " in *" --help "*) ;; *) if [ -n "$1" ] && [ "${1#-}" = "$1" ]; then echo "jack: \x27$1\x27 is not supported — set JACK_BASE_URL / JACK_API_KEY" >&2; exit 1; fi ;; esac\n'
      printf 'cat <<"HELPEOF"\n'; printf '%s\n' "$2"; printf 'HELPEOF\n'
    } > "$1"
    chmod +x "$1"
  }
  # A SILENT stub: absent-and-silent must be RED (the negative control for the non-goal check).
  make_silent_bin() {  # $1=path ; $2=help body
    { printf '#!/usr/bin/env bash\n'; printf 'cat <<"HELPEOF"\n'; printf '%s\n' "$2"; printf 'HELPEOF\n'; } > "$1"
    chmod +x "$1"
  }
  local FULL='Usage: jack [OPTIONS] [PROMPT]

Options:
      --alpha <x>                                   Alpha
      --beta                                        Beta
      --gamma                                       Gamma

Commands:
  mcp                                               MCP servers
  plugin                                            Plugins'
  local MISSING='Usage: jack [OPTIONS] [PROMPT]

Options:
      --alpha <x>                                   Alpha
      --beta                                        Beta'
  local EXTRA='Usage: jack [OPTIONS] [PROMPT]

Options:
      --alpha <x>                                   Alpha
      --beta                                        Beta
      --gamma                                       Gamma
      --dump-config                                 Jack only

Commands:
  mcp                                               MCP servers
  plugin                                            Plugins'
  make_bin "$tmp/bin-full"    "$FULL"
  make_bin "$tmp/bin-missing" "$MISSING"
  make_bin "$tmp/bin-extra"   "$EXTRA"
  make_silent_bin "$tmp/bin-silent" "$MISSING"   # absent AND silent — the non-goal negative control

  # the declared file: the three gaps --gamma, mcp, plugin
  cat > "$tmp/decl-all.txt" <<'DECL'
# kind|name|status|ref-or-reason
flag|--gamma|core-planned|#155
command|mcp|core-planned|#155
command|plugin|non-goal|plugin management is out of v1 scope
DECL
  grep -v '^flag|--gamma' "$tmp/decl-all.txt" > "$tmp/decl-drop.txt"          # delete one declaration
  cat "$tmp/decl-all.txt" > "$tmp/decl-stale.txt"; echo 'flag|--alpha|core-planned|#155' >> "$tmp/decl-stale.txt"
  : > "$tmp/decl-empty.txt"

  run() { "$GATE" "$1" --capture "$tmp/capture.txt" --declared "$2" 2>&1; }   # the COPY runs

  # 0. copy control
  if out="$(run "$tmp/bin-full" "$tmp/decl-empty.txt")"; then
    printf '%s' "$out" | grep -q 'SURFACE-COVERAGE-COPY' \
      && ok "copy control: the run printed the COPY marker (the copy executed, not the original)" \
      || bad "copy control: marker absent"
    ok "full surface -> GREEN (nothing missing, nothing declared)"
  else
    bad "full: expected GREEN, got: $out"
  fi

  # 1b. a NON-GOAL absent but SILENT -> RED (#155: silence is indistinguishable from an oversight)
  if out="$(run "$tmp/bin-silent" "$tmp/decl-all.txt")"; then
    bad "silent non-goal: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'SILENT NON-GOAL'; then
    ok "silent non-goal RED — $(printf '%s' "$out" | grep -m1 'SILENT NON-GOAL')"
  else
    bad "silent non-goal: RED but not for the silent reason: $out"
  fi

  # 1. missing & undeclared -> RED
  if out="$(run "$tmp/bin-missing" "$tmp/decl-empty.txt")"; then
    bad "undeclared: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'UNDECLARED GAP: flag:--gamma' && printf '%s' "$out" | grep -q 'UNDECLARED GAP: command:mcp'; then
    ok "missing & undeclared RED — $(printf '%s' "$out" | grep -m1 'UNDECLARED GAP')"
  else
    bad "undeclared: RED for the WRONG reason: $out"
  fi

  # 2. every missing item declared -> GREEN
  if out="$(run "$tmp/bin-missing" "$tmp/decl-all.txt")"; then
    ok "all gaps declared -> GREEN (the declared-gap mechanism works)"
  else
    bad "declared-all: expected GREEN, got: $out"
  fi

  # 3. delete one declaration while the item is still missing -> RED
  if out="$(run "$tmp/bin-missing" "$tmp/decl-drop.txt")"; then
    bad "dropped-declaration: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'UNDECLARED GAP: flag:--gamma'; then
    ok "dropped declaration RED — $(printf '%s' "$out" | grep -m1 'UNDECLARED GAP')"
  else
    bad "dropped-declaration: RED for the WRONG reason: $out"
  fi

  # 3b. a HIDDEN flag (#312) is absent from --help BY DESIGN and must still be ACCEPTED: declared
  #     hidden while the stub parses it -> GREEN (the absence is not a gap, the acceptance is real).
  sed 's/^flag|--gamma|core-planned/flag|--gamma|hidden/' "$tmp/decl-all.txt" > "$tmp/decl-hidden.txt"
  if out="$(run "$tmp/bin-missing" "$tmp/decl-hidden.txt")"; then
    ok "hidden flag declared + still accepted -> GREEN (absence from --help is not a gap)"
  else
    bad "hidden-declared: expected GREEN, got: $out"
  fi
  #     ... and the declaration cannot excuse a flag that stopped PARSING: same wording, a stub
  #     that refuses --gamma as unknown -> RED. This is the fail path of the acceptance probe.
  printf '%s\n' "$MISSING" > "$tmp/help-hidden.txt"
  cat > "$tmp/bin-reject" <<REJECT
#!/usr/bin/env bash
case " \$* " in
  *" --help "*) cat "$tmp/help-hidden.txt"; exit 0 ;;
  *) echo "error: unexpected argument '--gamma' found" >&2; exit 1 ;;
esac
REJECT
  chmod +x "$tmp/bin-reject"
  if out="$(run "$tmp/bin-reject" "$tmp/decl-hidden.txt")"; then
    bad "hidden-but-rejected: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'HIDDEN BUT NOT ACCEPTED'; then
    ok "hidden-but-rejected RED — $(printf '%s' "$out" | grep -m1 'HIDDEN BUT NOT ACCEPTED')"
  else
    bad "hidden-but-rejected: RED for the WRONG reason: $out"
  fi
  #     ... and the OTHER premise a `hidden` row asserts is "not in --help": a binary whose help
  #     DOES list it makes the declaration a lie -> RED (the flag went visible again).
  if out="$(run "$tmp/bin-full" "$tmp/decl-hidden.txt")"; then
    bad "hidden-but-advertised: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'HIDDEN BUT ADVERTISED'; then
    ok "hidden-but-advertised RED — $(printf '%s' "$out" | grep -m1 'HIDDEN BUT ADVERTISED')"
  else
    bad "hidden-but-advertised: RED for the WRONG reason: $out"
  fi

  # 4. declare an item Jack DOES implement -> RED (stale)
  if out="$(run "$tmp/bin-full" "$tmp/decl-stale.txt")"; then
    bad "stale-declaration: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'STALE DECLARATION: flag:--alpha'; then
    ok "stale declaration RED — $(printf '%s' "$out" | grep -m1 'STALE DECLARATION')"
  else
    bad "stale-declaration: RED for the WRONG reason: $out"
  fi

  # 5. an extra flag Jack has that the capture lacks -> reported extra, NOT an error
  if out="$(run "$tmp/bin-extra" "$tmp/decl-empty.txt")"; then
    if printf '%s' "$out" | grep -q 'extra flag (ok): --dump-config'; then
      ok "extra flag reported as ok, not an error — $(printf '%s' "$out" | grep -m1 'extra flag')"
    else
      bad "extra: the extra flag was not reported: $out"
    fi
  else
    bad "extra: an extra flag must not be an error, got RED: $out"
  fi

  # 6. collation is ASSERTED, not assumed: a list that is not LC_ALL=C sorted is rejected.
  printf '%s\n' '--B' '--a' > "$tmp/badorder"
  # (--B sorts before --a under LC_ALL=C; under a case-folding locale the reverse. `sort -c` under C
  #  accepts this file only if it really is C-sorted — here it is, so use the reverse to prove it.)
  printf '%s\n' '--a' '--B' > "$tmp/badorder"
  if LC_ALL=C sort -c "$tmp/badorder" 2>/dev/null; then
    bad "collation assert: a non-C-sorted list passed 'LC_ALL=C sort -c'"
  else
    ok "collation asserted — 'LC_ALL=C sort -c' rejects a list a non-C locale would accept"
  fi

  # 7. level-2 subcommand dimension (#164-#172): armed by the SIBLING capture; fires on an
  #    undeclared subcommand and clears when it is declared. Runs last and removes the sibling so
  #    cases 0-6 stay on the top-level dimension only.
  cat > "$tmp/cli-subcommands-help.txt" <<'SUBCAP'
===== mcp --help =====
Usage: claude mcp [options] [command]

Configure and manage MCP servers

Options:
  -h, --help  Display help for command

Commands:
  add [options] <name> <commandOrUrl> [args...]  Add an MCP server to Claude Code.
SUBCAP
  cat > "$tmp/decl-sub.txt" <<'DECL'
flag|--gamma|core-planned|#155
command|mcp|core-planned|#155
command|plugin|core-planned|#155
DECL
  { cat "$tmp/decl-sub.txt"; echo 'subcommand|mcp/add|core-planned|#155'; } > "$tmp/decl-sub-ok.txt"
  if out="$(run "$tmp/bin-missing" "$tmp/decl-sub.txt")"; then
    bad "level-2: expected RED (undeclared subcommand mcp/add), got GREEN: $out"
  elif printf '%s' "$out" | grep -q 'UNDECLARED GAP: subcommand:mcp/add'; then
    ok "level-2 subcommand pass fires — $(printf '%s' "$out" | grep -m1 'UNDECLARED GAP: subcommand')"
  else
    bad "level-2: RED for the WRONG reason: $out"
  fi
  if out="$(run "$tmp/bin-missing" "$tmp/decl-sub-ok.txt")"; then
    printf '%s' "$out" | grep -q 'subcmds:   implemented 0 | missing 1' \
      && ok "level-2 subcommand declared -> GREEN, and the pass measured it (missing 1)" \
      || ok "level-2 subcommand declared -> GREEN"
  else
    bad "level-2 declared: expected GREEN, got: $out"
  fi
  rm -f "$tmp/cli-subcommands-help.txt"

  # 8. level-3 sub-subcommand dimension (#250): armed by the SIBLING level-3 capture; fires on an
  #    undeclared sub-subcommand and clears when it is declared. The section header IS the surface
  #    (`<cmd> <sub>[/ <subsub>]`), so a leaf and a two-level group's child are both measured.
  cat > "$tmp/cli-subsubcommands-help.txt" <<'SSCAP'
===== mcp add --help =====
Usage: claude mcp add [options] <name> <commandOrUrl> [args...]

Add an MCP server to Claude Code.
===== plugin marketplace add --help =====
Usage: claude plugin marketplace add [options] <source>

Add a marketplace from a URL, path, or GitHub repo
SSCAP
  { cat "$tmp/decl-all.txt"; echo 'subsubcommand|mcp/add|core-planned|#170'; echo 'subsubcommand|plugin/marketplace/add|core-planned|#172'; } > "$tmp/decl-ss-ok.txt"
  if out="$(run "$tmp/bin-missing" "$tmp/decl-all.txt")"; then
    bad "level-3: expected RED (undeclared sub-subcommands), got GREEN: $out"
  elif printf '%s' "$out" | grep -q 'UNDECLARED GAP: subsubcommand:mcp/add' && printf '%s' "$out" | grep -q 'UNDECLARED GAP: subsubcommand:plugin/marketplace/add'; then
    ok "level-3 sub-subcommand pass fires — $(printf '%s' "$out" | grep -m1 'UNDECLARED GAP: subsubcommand')"
  else
    bad "level-3: RED for the WRONG reason: $out"
  fi
  if out="$(run "$tmp/bin-missing" "$tmp/decl-ss-ok.txt")"; then
    printf '%s' "$out" | grep -q 'subsubcmds: implemented 0 | missing 2' \
      && ok "level-3 sub-subcommand declared -> GREEN, and the pass measured it (missing 2)" \
      || ok "level-3 sub-subcommand declared -> GREEN"
  else
    bad "level-3 declared: expected GREEN, got: $out"
  fi
  rm -f "$tmp/cli-subsubcommands-help.txt"

  # 9. level-3 VISIBILITY (#250 vs #155): a leaf that PARSES is not surface when its PARENT does not
  #    advertise it. The auth refusal stubs are clap leaves with hide=true — `auth login --help`
  #    prints a Usage line and exits 0 while `auth --help` lists nothing — so the Usage guard ALONE
  #    counted them implemented and a legitimate non-goal declaration read STALE. Both halves of the
  #    new rule are exercised with the SAME leaf behaviour: implemented 0 when the parent hides it,
  #    implemented 1 when the ONLY differing input is the parent's Commands block.
  printf '%s\n' 'Usage: jack auth [options] [command]' '' 'Options:' \
    '  -h, --help  Display help for command' '' 'Commands:' \
    '  status                                            Show status' > "$tmp/parent-hidden.txt"
  printf '%s\n' 'Usage: jack auth [options] [command]' '' 'Options:' \
    '  -h, --help  Display help for command' '' 'Commands:' \
    '  login                                             Log in' \
    '  status                                            Show status' > "$tmp/parent-visible.txt"
  printf '%s\n' '===== auth login --help =====' 'Usage: claude auth login [options]' \
    > "$tmp/cli-subsubcommands-help.txt"
  make_leaf_bin() {  # $1=path ; $2=parent help file ; leaf behaviour is identical for both
    {
      printf '#!/usr/bin/env bash\n'
      printf 'case "$*" in\n'
      printf '  "auth login --help") printf "%%s\\n" "Usage: jack auth login [options]" "" "Options:" "  -h, --help  Display help for command" ;;\n'
      printf '  "auth --help") cat "%s" ;;\n' "$2"
      printf '  "auth login") echo "jack: auth login is not supported; set JACK_BASE_URL" >&2; exit 1 ;;\n'
      # Same refusal as make_bin: a BARE first arg (no --help) must exit non-zero naming JACK_*,
      # or the declared non-goal `plugin` reads SILENT and REDs for an unrelated reason. Any form
      # carrying --help still prints the fallback help, exactly as make_bin does.
      printf '  *) case " $* " in *" --help "*) ;; *) if [ -n "$1" ] && [ "${1#-}" = "$1" ]; then echo "jack: \\x27$1\\x27 is not supported — set JACK_BASE_URL / JACK_API_KEY" >&2; exit 1; fi ;; esac\n'
      printf '     printf "%%s\\n" "%s" ;;\n' "$MISSING"
      printf 'esac\n'
    } > "$1"
    chmod +x "$1"
  }
  make_leaf_bin "$tmp/bin-leaf-hidden"  "$tmp/parent-hidden.txt"
  make_leaf_bin "$tmp/bin-leaf-visible" "$tmp/parent-visible.txt"
  { cat "$tmp/decl-all.txt"; echo 'subsubcommand|auth/login|non-goal|refused by name (JACK_*)'; } > "$tmp/decl-ss-nong.txt"

  if out="$(run "$tmp/bin-leaf-hidden" "$tmp/decl-ss-nong.txt")"; then
    if printf '%s' "$out" | grep -q 'STALE DECLARATION'; then
      bad "level-3 visibility: a parsed leaf the parent does NOT list was read STALE: $out"
    elif printf '%s' "$out" | grep -q 'subsubcmds: implemented 0'; then
      ok "level-3 visibility: parsed-but-hidden leaf -> implemented 0, not stale (parsing is not shipping)"
    else
      bad "level-3 visibility (hidden): expected 'implemented 0', got: $out"
    fi
  else
    bad "level-3 visibility (hidden): expected GREEN, got: $out"
  fi
  if out="$(run "$tmp/bin-leaf-visible" "$tmp/decl-all.txt")"; then
    if printf '%s' "$out" | grep -q 'subsubcmds: implemented 1'; then
      ok "level-3 visibility: the SAME leaf -> implemented 1 once the parent lists it (that block is the deciding input)"
    else
      bad "level-3 visibility (visible): expected 'implemented 1', got: $out"
    fi
  else
    bad "level-3 visibility (visible): expected GREEN, got: $out"
  fi

  # 10. a declared NON-GOAL whose path PARSES is not stale (#155 vs #250): the refusal stubs are
  #    real clap leaves, so the --help axis measures them as implemented — but the non-goal axis
  #    requires them to REFUSE by name, and that is proven by execution below. The same declaration
  #    against a SILENT implementation still REDs (as SILENT NON-GOAL), so the exemption cannot hide
  #    a real implementation.
  cat > "$tmp/cli-subsubcommands-help.txt" <<'SSCAP'
===== auth login --help =====
Usage: claude auth login [options]

Log in to an account.
SSCAP
  local AUTHHELP='Usage: jack auth login [options]

Options:
      --alpha <x>                                   Alpha
      --beta                                        Beta
      --gamma                                       Gamma'
  make_bin "$tmp/bin-refuse" "$AUTHHELP"
  make_silent_bin "$tmp/bin-refuse-silent" "$AUTHHELP"
  # bin-refuse SHIPS the three flags, so --gamma is NOT declared here (that would be genuinely stale).
  cat > "$tmp/decl-nong-impl.txt" <<'DECL'
# kind|name|status|ref-or-reason
command|mcp|core-planned|#155
command|plugin|non-goal|plugin management is out of v1 scope
subsubcommand|auth/login|non-goal|refused by name (JACK_*)
DECL
  if out="$(run "$tmp/bin-refuse" "$tmp/decl-nong-impl.txt")"; then
    if printf '%s' "$out" | grep -q 'STALE DECLARATION'; then
      bad "non-goal that parses: GREEN but still printed STALE: $out"
    else
      ok "declared non-goal whose path parses -> GREEN, not stale (it refuses by name)"
    fi
  else
    bad "non-goal that parses: expected GREEN (it refuses by name), got: $out"
  fi
  if out="$(run "$tmp/bin-refuse-silent" "$tmp/decl-nong-impl.txt")"; then
    bad "non-goal silently implemented: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'SILENT NON-GOAL: subsubcommand:auth/login'; then
    ok "non-goal silently implemented -> RED as SILENT NON-GOAL (the exemption cannot hide it)"
  else
    bad "non-goal silently implemented: RED for the WRONG reason: $out"
  fi
  rm -f "$tmp/cli-subsubcommands-help.txt"

  # 11. NEGATIVE CONTROL for the FILTERED subtraction (#250): the one arrangement where the filtered
  #    and unfiltered counts DIFFER. Two declared non-goals whose paths PARSE are not in miss_ss at
  #    all, so the unfiltered form (`missing - non-goal`) subtracts two items the count never
  #    contained and drives it negative; the filter subtracts only non-goals that ARE missing.
  #    The parent's `Commands:` block advertises the leaves and each leaf's own --help names its
  #    full path, so this control holds under both the pre- and post-!521 level-3 visibility paths.
  #    Assertions: GREEN, no STALE, no SILENT NON-GOAL, and `missing` exactly 1 — not negative.
  cat > "$tmp/cli-subsubcommands-help.txt" <<'SSCAP'
===== auth login --help =====
Usage: claude auth login [options]

Log in to an account.
===== auth logout --help =====
Usage: claude auth logout [options]

Log out of the current account.
===== auth saml --help =====
Usage: claude auth saml [options]

Log in with SAML.
SSCAP
  local TREE_TOP="$FULL
  auth                                              Authenticate"
  local AUTH_TREE='Usage: jack auth [options] [command]

Options:
  -h, --help  Display help for command

Commands:
  login   Log in to an account
  logout  Log out of the current account'
  # A real little tree: top-level help, `auth --help` advertising BOTH leaves, each leaf naming its
  # own path, and a non-goal REFUSING by name (the #155 execution check). `auth saml --help` falls
  # through to the top-level help — an ancestor's Usage does not name the path, so it stays missing.
  cat > "$tmp/bin-tree" <<STUB
#!/usr/bin/env bash
top() { cat <<'HELPEOF'
$TREE_TOP
HELPEOF
}
authtree() { cat <<'HELPEOF'
$AUTH_TREE
HELPEOF
}
case "\$*" in
  --help) top ;;
  "auth --help") authtree ;;
  "auth login --help") printf 'Usage: jack auth login [options]\n\nLog in to an account.\n' ;;
  "auth logout --help") printf 'Usage: jack auth logout [options]\n\nLog out of the current account.\n' ;;
  "auth login"|"auth logout") echo "jack: '\$2' auth is not supported — set JACK_BASE_URL / JACK_API_KEY" >&2; exit 1 ;;
  *) top ;;
esac
STUB
  chmod +x "$tmp/bin-tree"
  # Exactly ONE genuinely missing leaf (auth/saml) — undeclared gaps would mask the counting axis.
  cat > "$tmp/decl-nong-filter.txt" <<'DECL'
# kind|name|status|ref-or-reason
subsubcommand|auth/login|non-goal|v1 scope excludes accounts; refuses by name (JACK_*)
subsubcommand|auth/logout|non-goal|v1 scope excludes accounts; refuses by name (JACK_*)
subsubcommand|auth/saml|core-planned|#250
DECL
  if out="$(run "$tmp/bin-tree" "$tmp/decl-nong-filter.txt")"; then
    if printf '%s' "$out" | grep -q 'STALE DECLARATION'; then
      bad "filtered counts: GREEN but printed STALE: $out"
    elif printf '%s' "$out" | grep -q 'SILENT NON-GOAL'; then
      bad "filtered counts: GREEN but printed SILENT NON-GOAL: $out"
    elif printf '%s' "$out" | grep -q 'subsubcmds: implemented 2 | missing 1 | non-goal 2'; then
      ok "filtered counts: two parsing non-goals are NOT subtracted from a miss set they were never in (missing 1, not negative)"
    else
      bad "filtered counts: the count line is not the expected one: $out"
    fi
  else
    bad "filtered counts: expected GREEN, got: $out"
  fi
  # 11b. That control's FAIL PATH, watched: revert ONLY the subtraction operand in the COPY and
  #      require the negative count the unfiltered form produces. If this ever passes with `missing 1`,
  #      the filter is no longer what makes case 11 green.
  sed 's/- nong_ss_m ))/- nong_ss ))/' "$GATE" > "$tmp/ops/surface-coverage-gate-unfiltered.sh"
  chmod +x "$tmp/ops/surface-coverage-gate-unfiltered.sh"
  if out="$("$tmp/ops/surface-coverage-gate-unfiltered.sh" "$tmp/bin-tree" --capture "$tmp/capture.txt" --declared "$tmp/decl-nong-filter.txt" 2>&1)"; then
    printf '%s' "$out" | grep -q 'subsubcmds: implemented 2 | missing -1 | non-goal 2' \
      && ok "unfiltered revert control: subtracting ALL non-goals drives missing to -1 (the filter is load-bearing)" \
      || bad "unfiltered revert control: expected 'missing -1', got: $out"
  else
    bad "unfiltered revert control: expected GREEN (only the count changed), got RED: $out"
  fi
  rm -f "$tmp/cli-subsubcommands-help.txt"

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: full GREEN; undeclared / dropped-declaration / stale-declaration RED; extra flags reported not failed; the level-2 subcommand and level-3 sub-subcommand passes fire; a refused non-goal that parses is GREEN while a silent one REDs; the non-goal subtraction is filtered (missing 1, not -1) and its unfiltered revert control prints -1; the copy is exercised; the C collation is asserted."
  exit 0
}

# ---------------------------------------------------------------------------------------------
case "${1:-}" in
  --self-test) do_self_test ;;
  ""|--help|-h)
    echo "usage: ops/surface-coverage-gate.sh <binary> [--capture FILE] [--declared FILE]" >&2
    echo "       ops/surface-coverage-gate.sh --self-test" >&2
    exit 2 ;;
esac

BIN="$1"; shift
CAPTURE="$CAPTURE_DEFAULT"; DECLARED="$DECLARED_DEFAULT"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --capture)  CAPTURE="${2:?--capture needs a path}"; shift 2 ;;
    --declared) DECLARED="${2:?--declared needs a path}"; shift 2 ;;
    *) refuse "unknown option '$1'" ;;
  esac
done
gate "$BIN" "$CAPTURE" "$DECLARED"
