#!/usr/bin/env bash
# Version gate (#139): the version has ONE source of truth — `[workspace.package].version`.
#
#   ops/version-gate.sh [root]        # check a tree (default: this repo root)
#   ops/version-gate.sh --self-test   # prove each check FAILS on a tree that violates it
#
# WHY. A version bump was a NO-OP: 10 crates hardcoded `version = "0.1.0"` instead of inheriting,
# and `ops/release.sh` named the shipped artifact from a literal `v0.1.0-g<sha>`. Bumping the
# workspace moved 5 crates, left 10, and still shipped `jack-v0.1.0-…`. Two checks make that
# impossible:
#
#   1. Every crate inherits — no `crates/*/Cargo.toml` carries a hardcoded `version = "…"`.
#      (Failed on the pre-#139 tree: 10 crates.)
#   2. `ops/release.sh` DERIVES its version from the workspace, proven by PERTURBATION: copy the
#      tree, set `[workspace.package].version` to a sentinel, and assert release.sh's computed
#      version follows it. A value-comparison would pass by coincidence today (the literal happens
#      to equal the manifest); perturbation cannot. (Failed on the pre-#139 tree: the literal
#       ignored the sentinel.)
#
# A check only ever seen to pass is a claim, not a gate (§6.4.1): `--self-test` shows both RED.
set -euo pipefail

SELF_DIR="$(cd "$(dirname "$0")" && pwd)"
SENTINEL="9.9.9"

# manifest_version <Cargo.toml> -> prints [workspace.package].version
manifest_version() {
  sed -n '/^\[workspace\.package\]/,/^\[/p' "$1" \
    | sed -n 's/^version[[:space:]]*=[[:space:]]*"\(.*\)".*/\1/p' | head -1
}

# check_tree <root> -> prints failures on stderr; returns 1 if any check fails.
check_tree() {
  local root="${1%/}" fails=0

  # 1. No crate hardcodes a version.
  local f hard=""
  for f in "$root"/crates/*/Cargo.toml; do
    [ -e "$f" ] || continue
    if grep -qE '^version[[:space:]]*=[[:space:]]*"' "$f"; then
      hard="$hard ${f#"$root"/}"
    fi
  done
  if [ -n "$hard" ]; then
    echo "FAIL: crate(s) hardcode a version instead of inheriting ($SENTINEL-style bump would miss them):$hard" >&2
    echo "      use \`version.workspace = true\` (#139)." >&2
    fails=$((fails + 1))
  fi

  # 2. release.sh DERIVES its version — proven by perturbing the workspace version.
  local rel="$root/ops/release.sh"
  if [ ! -f "$rel" ]; then
    echo "FAIL: $rel is missing" >&2; fails=$((fails + 1))
  else
    local tmp; tmp="$(mktemp -d)"
    cp "$root/Cargo.toml" "$tmp/Cargo.toml" 2>/dev/null || true
    mkdir -p "$tmp/ops"; cp "$rel" "$tmp/ops/release.sh"
    sed -i "s/^version[[:space:]]*=[[:space:]]*\"[^\"]*\"/version = \"$SENTINEL\"/" "$tmp/Cargo.toml"
    local got=""
    if [ -f "$tmp/Cargo.toml" ]; then
      got="$(cd "$tmp" && bash ops/release.sh --print-version 2>/dev/null || true)"
    fi
    rm -rf "$tmp" 2>/dev/null || true
    if ! printf '%s' "$got" | grep -q "$SENTINEL"; then
      echo "FAIL: ops/release.sh does not derive its version from [workspace.package] (#139):" >&2
      echo "      with the workspace version set to $SENTINEL it produced '${got:-<no output>}'." >&2
      local lit; lit="$(grep -nE 'VERSION=["'"'"']?v[0-9]' "$rel" 2>/dev/null || true)"
      [ -n "$lit" ] && echo "      hardcoded literal — $lit" >&2
      echo "      the artifact name must follow a workspace bump, not a literal, and --print-version is the seam." >&2
      fails=$((fails + 1))
    fi
  fi

  if [ "$fails" -eq 0 ]; then
    echo "version-gate: PASS — every crate inherits; release.sh follows a workspace bump."
    return 0
  fi
  return 1
}

# write a minimal release.sh that either DERIVES the version or LITERALISES it, for the self-test.
fake_release() { # <path> <derive|literal>
  local p="$1" mode="$2"
  { printf '#!/usr/bin/env bash\nset -euo pipefail\ncd "$(dirname "$0")/.."\n'
    if [ "$mode" = derive ]; then
      printf 'v="$(sed -n "/^\\[workspace\\.package\\]/,/^\\[/p" Cargo.toml | sed -n "s/^version[[:space:]]*=[[:space:]]*\\"\\(.*\\)\\".*/\\1/p" | head -1)"\n'
      printf 'echo "v${v}-gself"\n'
    else
      printf 'echo "v0.1.0-gself"\n'
    fi
  } > "$p"
}

self_test() {
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  ok()  { printf '  ok:   %s\n' "$1"; }
  bad() { printf '  FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }
  mkroot() { # <dir> <manifest-version> <derive|literal> <inherit|hardcode>
    mkdir -p "$1/crates/jack-x/ops" "$1/ops"
    printf '[workspace]\nmembers = ["crates/jack-x"]\n[workspace.package]\nversion = "%s"\n' "$2" > "$1/Cargo.toml"
    if [ "$4" = inherit ]; then printf '[package]\nname = "jack-x"\nversion.workspace = true\n' > "$1/crates/jack-x/Cargo.toml"
    else printf '[package]\nname = "jack-x"\nversion = "%s"\n' "$2" > "$1/crates/jack-x/Cargo.toml"; fi
    fake_release "$1/ops/release.sh" "$3"
  }

  mkroot "$tmp/good" 0.1.0 derive inherit
  if check_tree "$tmp/good" >/dev/null 2>&1; then ok "good tree PASS"; else bad "good tree expected PASS"; fi

  mkroot "$tmp/hard" 0.1.0 derive hardcode
  if out="$(check_tree "$tmp/hard" 2>&1)"; then bad "check 1 expected RED"; else
    printf '%s' "$out" | grep -q 'hardcode a version' && ok "hardcoded-crate RED — $(printf '%s' "$out" | grep -m1 FAIL)" || bad "check 1 wrong reason: $out"
  fi

  mkroot "$tmp/lit" 0.1.0 literal inherit
  if out="$(check_tree "$tmp/lit" 2>&1)"; then bad "check 2 expected RED"; else
    printf '%s' "$out" | grep -q 'does not derive' && ok "literal-release RED — $(printf '%s' "$out" | grep -m1 FAIL)" || bad "check 2 wrong reason: $out"
  fi

  [ "$fails" -eq 0 ] || { echo "SELF-TEST FAIL: $fails case(s)." >&2; exit 1; }
  echo "SELF-TEST PASS: check 1 RED on a hardcoded crate; check 2 RED on a literal release.sh; GREEN on a clean tree."
}

case "${1:-}" in
  --self-test) self_test; exit 0 ;;
  --help|-h)   echo "usage: ops/version-gate.sh [root] | --self-test" >&2; exit 2 ;;
  *)           check_tree "${1:-$(cd "$SELF_DIR/.." && pwd)}" ;;
esac
