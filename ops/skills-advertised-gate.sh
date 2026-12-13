#!/usr/bin/env bash
# Skills-advertised gate (#187): the SHIPPED BINARY must TELL the model the skills it has.
#
#   ops/skills-advertised-gate.sh <binary>
#   ops/skills-advertised-gate.sh --self-test
#
# WHY. The skills loader discovers skills (#67/#176) and `--dump-skills` shows them, but until #187
# NOTHING in turn construction read them — so the two skills Jack ships were compiled into the
# binary and invisible to the model. Unit tests (`bundled_skills_are_compiled_in`) stay green
# straight through that defect: they ask the LIBRARY, not "was any model ever told?".
#
# This gate asks the SHIPPED BINARY the question only an advertised skill can answer: it PLANTs a
# skill on disk and reads back what the binary says the model is SENT (`--dump-system-prompt`).
# It FAILS when the skill is present on disk but absent from that surface.
#
# SHAPE SINCE #502 (docs/spec/skills/skill-loader.md §1.4, §7.1). The catalog advertises each
# skill as `- <name> — <description>`, and the BODY is loaded on demand by the `Skill` tool, so the
# body is deliberately ABSENT from the prompt. The gate asserts the catalog line (bundled and
# on-disk) and asserts the planted probe's body is NOT occupying prompt space — the old "the body
# reached the model" arm would now red a binary that follows the contract.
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
refuse() { echo "skills-advertised-gate: $1" >&2; exit 2; }

PROBE="probe-skill"
PROBE_DESC="probe skill for the #187 gate"
TOKEN="PROBE_BODY_TOKEN_187"

# The bundled skills the gate requires the shipped binary to advertise. Each name is asserted as the
# catalog line prefix `- <name> — ` (#502 shape, spec §7.1).
#
# This list is DERIVED from `bundled::BUNDLED` (crates/jack-skills/src/bundled.rs) when the gate runs
# from a checkout, so a skill added to BUNDLED is covered without touching this file — the drift the
# hardcoded six caused (#84): the arm below says "EVERY bundled skill, not a sample", but a fixed
# list of six of sixteen let a code-writing skill go un-advertised while the gate stayed green. The
# literal is the fallback for the self-test, which runs the script from a bare tmp dir.
BUNDLED_SKILLS="batch board ci-watch fewer-permission-prompts init keybindings orchestrate remember run simplify skillify team peers review security-review update-config"
bundled_names() {
  local rs="$HERE/../crates/jack-skills/src/bundled.rs"
  [ -f "$rs" ] || { printf '%s\n' "$BUNDLED_SKILLS"; return 0; }
  # Only the `name:` field of a `BundledSkill` literal, in BUNDLED order; harness `bundled_names()`
  # is not on a shell's surface.
  awk '/name: "/{ n = $0; sub(/.*name: "/, "", n); sub(/".*/, "", n); print n }' "$rs"
}

# gate <bin> [<config-home>] — plant the probe skill, then check the model-facing surface.
gate() {
  local bin="$1" cfg="$2"
  [ -x "$bin" ] || refuse "binary '$bin' not found/executable (pass the path; CI supplies the artifact)"
  mkdir -p "$cfg/skills/$PROBE"
  printf -- '---\nname: %s\ndescription: %s\n---\n\n%s\n' \
    "$PROBE" "$PROBE_DESC" "$TOKEN" > "$cfg/skills/$PROBE/SKILL.md"

  # `JACK_CONFIG_DIR` is the config home the user-skills layer resolves from; HOME covers a build
  # that derives it from there instead.
  local out
  out="$(JACK_CONFIG_DIR="$cfg" HOME="$cfg" "$bin" --dump-system-prompt 2>&1 || true)"

  echo "skills-advertised-gate: bin=$bin config-home=$cfg"
  # Grade from a FILE, never `printf '%s' "$out" | grep -qF`: grep -q exits at its first match and
  # SIGPIPEs a printf that is still writing, and `set -o pipefail` (line 17) turns that into a RED
  # for a heading that WAS present. Measured on p8247 job 153676: a re-run of the same artifact went
  # green, so the verdict was size-dependent, not a product defect.
  local dump="$cfg/.system-prompt.txt"
  printf '%s' "$out" > "$dump"
  has() { grep -qF -- "$1" "$dump"; }
  # Line-anchored and `grep -E` (not -F): a catalog arm must match a WHOLE line, so a body-prose
  # substring cannot satisfy it.
  has_catalog_line() { grep -qE -- "^$1" "$dump"; }
  local fail=0
  # The disk-set-vs-advertised-set comparison is the PRIMARY arm: the probe is on disk, so its
  # catalog line must be what the model is sent. Assert the `- <name> — <description>` line
  # (#502 shape), not the bare name.
  has_catalog_line "- $PROBE — " \
    || { echo "  MISSING: a skill ON DISK ($PROBE) is absent from what the model is sent" >&2; fail=1; }
  # #502 FLIP: the body is loaded on demand by the `Skill` tool, so prompt occupancy is the defect.
  if has "$TOKEN"; then
    echo "  BODY LEAK: the probe skill's body is in the prompt; it must load on demand only (spec §1.4)" >&2
    fail=1
  fi
  # EVERY bundled skill, not a sample: this gate's premise is "the model is told the skills the
  # binary HAS", so a skill added to BUNDLED and forgotten here would leave the gate green while
  # shipping something invisible. Assert the catalog line prefix `- <name> — ` that
  # `catalog_section` emits (crates/jack-cli/src/skills.rs, #502).
  local skills
  skills="$(bundled_names)"
  # An empty list would make every arm below vacuous and green; that is the failure mode to catch.
  if [ -z "$skills" ]; then
    echo "  MISSING: could not resolve any bundled skill name — every arm below would be vacuous" >&2
    fail=1
  fi
  for s in $skills; do
    has_catalog_line "- $s — " \
      || { echo "  MISSING: the bundled skill '$s' is not advertised" >&2; fail=1; }
  done
  if [ "$fail" -eq 0 ]; then
    echo "skills-advertised-gate: GREEN — the on-disk skill and every bundled skill ($skills) are advertised in the catalog, with no body in the prompt."
    return 0
  fi
  echo "skills-advertised-gate: RED — a present skill was not advertised to the model." >&2
  # Name what the binary DID emit, so the next RED is diagnosable from the trace alone.
  grep -E '^- ' "$dump" | sed 's/^/  advertised: /' >&2 || echo "  advertised: (no '- ' catalog entries at all)" >&2
  return 1
}

do_self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  local fails=0
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  mkdir -p "$tmp/ops"
  awk 'NR==1{ print; print "printf \"SKILLS-GATE-COPY\\n\" >&2"; next } { print }' "$SELF" \
    > "$tmp/ops/skills-advertised-gate.sh"
  chmod +x "$tmp/ops/skills-advertised-gate.sh"
  local GATE="$tmp/ops/skills-advertised-gate.sh"

  # A stand-in for the REAL binary: it prints the system prompt it would send, reading the skills
  # layer the same way the real one does (so planting a skill changes its answer).
  cat > "$tmp/jack-reads" <<'FAKE'
#!/usr/bin/env bash
# Mirrors catalog_section's real shape (#502): `- <name> — <description>` per skill, no body.
printf 'You are Jack.\n\n## Skills\n\nThe following skills are available. Each is listed by name and description only; call the `Skill` tool with a skill name to load its full instructions.\n'
for s in batch board ci-watch fewer-permission-prompts init keybindings orchestrate remember run simplify skillify team peers review security-review update-config; do
  printf -- '- %s — %s guidance\n' "$s" "$s"
done
d="${JACK_CONFIG_DIR:-$HOME/.jack}/skills"
for s in "$d"/*/SKILL.md; do
  [ -e "$s" ] || continue
  n=$(basename "$(dirname "$s")")
  desc=$(sed -n 's/^description: //p' "$s" | head -1)
  printf -- '- %s — %s\n' "$n" "$desc"
done
FAKE
  chmod +x "$tmp/jack-reads"
  # The UN-INJECTED stand-in: it never reads the skills layer — the #187 defect as a binary.
  cat > "$tmp/jack-blind" <<'FAKE'
#!/usr/bin/env bash
printf 'You are Jack.\n'
FAKE
  chmod +x "$tmp/jack-blind"
  # A VALID bundled catalog that omits the on-disk skill: the disk-set-vs-advertised-set
  # invariant must catch it even though "a catalog exists".
  cat > "$tmp/jack-noprobe" <<'FAKE'
#!/usr/bin/env bash
printf 'You are Jack.\n\n## Skills\n\nThe following skills are available. Each is listed by name and description only.\n'
for s in batch board ci-watch fewer-permission-prompts init keybindings orchestrate remember run simplify skillify team peers review security-review update-config; do printf -- '- %s — %s guidance\n' "$s" "$s"; done
FAKE
  chmod +x "$tmp/jack-noprobe"
  # The #502 flip as a binary: correct catalog, but it also dumps the body into the prompt.
  cat > "$tmp/jack-bodyleak" <<'FAKE'
#!/usr/bin/env bash
printf 'You are Jack.\n\n## Skills\n\n'
for s in batch board ci-watch fewer-permission-prompts init keybindings orchestrate remember run simplify skillify team peers review security-review update-config; do printf -- '- %s — %s guidance\n' "$s" "$s"; done
d="${JACK_CONFIG_DIR:-$HOME/.jack}/skills"
for s in "$d"/*/SKILL.md; do
  [ -e "$s" ] || continue
  n=$(basename "$(dirname "$s")")
  desc=$(sed -n 's/^description: //p' "$s" | head -1)
  printf -- '- %s — %s\n' "$n" "$desc"
  cat "$s"
done
FAKE
  chmod +x "$tmp/jack-bodyleak"

  # 1. copy control
  if out="$("$GATE" "$tmp/jack-reads" "$tmp/cfg-copy" 2>&1)"; then
    grep -qF 'SKILLS-GATE-COPY' <<<"$out" \
      && ok "copy control: the run printed the COPY marker (the copy executed, not the original)" \
      || bad "copy control: marker absent"
  else
    bad "copy control: expected GREEN, got: $out"
  fi

  # 2. GREEN: a binary that advertises the on-disk + bundled skills
  if out="$("$GATE" "$tmp/jack-reads" "$tmp/cfg-green" 2>&1)"; then
    ok "GREEN — a skill on disk (probe-skill) and the bundled skills reach the model"
  else
    bad "expected GREEN, got: $out"
  fi

  # 2b. a LARGE prompt: the verdict must come from the whole capture. Under the old
  # `printf '%s' "$out" | grep -qF`, grep -q exits at its first match, printf SIGPIPEs into
  # pipefail, and this case reds although every heading is present (p8247 job 153676).
  cat > "$tmp/jack-big" <<'FAKE'
#!/usr/bin/env bash
printf 'You are Jack.\n\n## Skills\n\n'
for s in batch board ci-watch fewer-permission-prompts init keybindings orchestrate remember run simplify skillify team peers review security-review update-config; do printf -- '- %s — %s guidance\n' "$s" "$s"; done
d="${JACK_CONFIG_DIR:-$HOME/.jack}/skills"
for s in "$d"/*/SKILL.md; do
  [ -e "$s" ] || continue
  n=$(basename "$(dirname "$s")")
  desc=$(sed -n 's/^description: //p' "$s" | head -1)
  printf -- '- %s — %s\n' "$n" "$desc"
done
dd if=/dev/zero bs=1024 count=256 2>/dev/null | tr '\0' 'x'
FAKE
  chmod +x "$tmp/jack-big"
  if out="$("$GATE" "$tmp/jack-big" "$tmp/cfg-big" 2>&1)"; then
    ok "GREEN on a 256 KiB prompt — grading reads the whole capture (no printf|grep -q race)"
  else
    bad "large prompt: expected GREEN, got: $out"
  fi

  # 3c. RED — the catalog is present, valid and covers everything ON DISK, but one BUNDLED skill is
  #     un-advertised. This is the arm the hardcoded six of sixteen left green (#84): `run` drops out
  #     and nothing on disk notices, because `run` is compiled in, not planted.
  cat > "$tmp/jack-missing-run" <<'FAKE'
#!/usr/bin/env bash
printf 'You are Jack.\n\n## Skills\n\n'
for s in batch board ci-watch fewer-permission-prompts init keybindings orchestrate remember simplify skillify team peers review security-review update-config; do printf -- '- %s — %s guidance\n' "$s" "$s"; done
d="${JACK_CONFIG_DIR:-$HOME/.jack}/skills"
for s in "$d"/*/SKILL.md; do
  [ -e "$s" ] || continue
  n=$(basename "$(dirname "$s")")
  desc=$(sed -n 's/^description: //p' "$s" | head -1)
  printf -- '- %s — %s\n' "$n" "$desc"
done
FAKE
  chmod +x "$tmp/jack-missing-run"
  if out="$("$GATE" "$tmp/jack-missing-run" "$tmp/cfg-red3" 2>&1)"; then
    bad "un-advertised bundled skill: expected RED, got GREEN"
  elif grep -qF "MISSING: the bundled skill 'run' is not advertised" <<<"$out"; then
    ok "RED — a BUNDLED skill missing from the catalog is caught, not only an on-disk one"
  else
    bad "un-advertised bundled skill: RED for the WRONG reason: $out"
  fi

  # 3. RED — the injection removed: the skill is on disk but the binary does not advertise it
  if out="$("$GATE" "$tmp/jack-blind" "$tmp/cfg-red" 2>&1)"; then
    bad "un-injected binary: expected RED, got GREEN"
  elif grep -qF 'MISSING: a skill ON DISK' <<<"$out"; then
    ok "RED — present-on-disk/admin-absent caught: $(grep -m1 'MISSING' <<<"$out")"
  else
    bad "un-injected binary: RED for the WRONG reason: $out"
  fi

  # 3b. RED — the catalog is present and valid, but it omits the on-disk skill. This is the
  #     disk-set-vs-advertised-set invariant with a NON-EMPTY catalog, so a gate that only
  #     checked "some catalog exists" could not pass this arm.
  if out="$("$GATE" "$tmp/jack-noprobe" "$tmp/cfg-red2" 2>&1)"; then
    bad "catalog-without-probe: expected RED, got GREEN"
  elif grep -qF 'MISSING: a skill ON DISK' <<<"$out"; then
    ok "RED — a valid catalog that OMITS a skill on disk is caught"
  else
    bad "catalog-without-probe: RED for the WRONG reason: $out"
  fi

  # 3c. RED — the #502 flip: a BODY in the prompt must red just as an absent skill does.
  if out="$("$GATE" "$tmp/jack-bodyleak" "$tmp/cfg-red3" 2>&1)"; then
    bad "body-leak: expected RED, got GREEN"
  elif grep -qF 'BODY LEAK' <<<"$out"; then
    ok "RED — a skill BODY occupying prompt space is caught (#502: load on demand)"
  else
    bad "body-leak: RED for the WRONG reason: $out"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: a binary that advertises its skills is GREEN; the same skill present-on-disk but absent from the model surface is RED (empty or partial catalog); a body in the prompt is RED; the copy is exercised."
  exit 0
}

case "${1:-}" in
  --self-test) do_self_test ;;
  ""|--help|-h)
    echo "usage: ops/skills-advertised-gate.sh <binary>   (CI supplies the artifact path)" >&2
    echo "       ops/skills-advertised-gate.sh --self-test" >&2
    exit 2 ;;
esac

BIN="$1"
CFG="$(mktemp -d)"; trap 'rm -rf "${CFG:-}"' EXIT
gate "$BIN" "$CFG"
