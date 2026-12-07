#!/usr/bin/env bash
# Version gate (#139): the version has ONE source of truth — `[workspace.package].version`.
#
#   ops/version-gate.sh [root]        # check a tree (default: this repo root)
#   ops/version-gate.sh --self-test   # prove each check FAILS on a tree that violates it
#
# WHY. A version bump was a NO-OP: 10 crates hardcoded `version = "0.1.0"` instead of inheriting,
# and `scripts/release.sh` named the shipped artifact from a literal `v0.1.0-g<sha>`. Bumping the
# workspace moved 5 crates, left 10, and still shipped `jack-v0.1.0-…`. Two checks make that
# impossible:
#
#   1. Every crate inherits — no `crates/*/Cargo.toml` carries a hardcoded `version = "…"`.
#      (Failed on the pre-#139 tree: 10 crates.)
#   2. `scripts/release.sh` DERIVES its version from the workspace, proven by PERTURBATION: copy the
#      tree, set `[workspace.package].version` to a sentinel, and assert release.sh's computed
#      version follows it. A value-comparison would pass by coincidence today (the literal happens
#      to equal the manifest); perturbation cannot. (Failed on the pre-#139 tree: the literal
#       ignored the sentinel.)
#
#   3. The sha field of the dev artifact name has a FIXED width (#359). `git rev-parse --short` is
#      clone-dependent — core.abbrev=auto picks a length from the object count and git lengthens it
#      on ambiguity — so one commit can be `g1a2b3c4` on a small clone and `g1a2b3c40a` on a large
#      one. Proven by SIMULATION, not by trusting this clone: release.sh runs against a stub `git`
#      that reports the SAME 40-char oid but two different abbreviation widths (7 and 11). The
#      emitted sha field must equal the declared fixed width, equal that prefix of the full oid, and
#      be IDENTICAL for both clones — a variable-width implementation yields two different names.
#
#   4. ON A TAG ONLY (#431): `release.sh`'s version precedence is --version, else $CI_COMMIT_TAG,
#      else the derived `v<workspace.version>-g<sha>`. That precedence is CORRECT for the shipped
#      artifact (the tag IS its version), but it means checks 2 and 3 would test the tag rather
#      than the derivation path in a tag pipeline. They therefore run with CI_COMMIT_TAG explicitly
#      UNSET (`env -u`), and the tag gets its own two assertions: `--print-version` must equal
#      $CI_COMMIT_TAG EXACTLY (string equality, not a substring), and the tag must equal
#      `v<workspace.version>` (it must name the version it ships). Off a tag this check does not
#      run at all, so branch/MR/main behaviour is unchanged.
#
#   5. A CLEAN tree reports NO `-dirty` in the build stamp (#687). The CI `build` job stages its
#      own inputs (`sage-gui`, `hunch.pyz`, `python-runtime.tar.gz`, `.cargo/`) into the checkout
#      root, none gitignored; a predicate counting UNTRACKED files therefore stamped every CI build
#      `-dirty`. Asserted both ways on a real repo: untracked inputs alone must NOT read dirty, and
#      a modified TRACKED file still MUST.
#
# A check only ever seen to pass is a claim, not a gate (§6.4.1): `--self-test` shows them RED,
# including the tag arms (the env is SIMULATED — no tag is created).
set -euo pipefail

SELF_DIR="$(cd "$(dirname "$0")" && pwd)"
SENTINEL="9.9.9"

# A commit id used for every simulated clone (#359). Its prefix at the pinned width is the only
# correct sha field, whatever width git would have chosen on the clone running this gate.
FULL_OID="fedcba9876543210fedcba9876543210fedcba98"
# The pinned width (#359): the artifact name's sha field is EXACTLY this many hex chars. Pinned
# here independently of release.sh's own constant, so drift in either direction goes red.
EXPECTED_SHA_WIDTH=12

# manifest_version <Cargo.toml> -> prints [workspace.package].version
manifest_version() {
  sed -n '/^\[workspace\.package\]/,/^\[/p' "$1" \
    | sed -n 's/^version[[:space:]]*=[[:space:]]*"\(.*\)".*/\1/p' | head -1
}

# fake_git <dir> <short-width> -> writes <dir>/bin/git: a stub reporting FULL_OID for a plain
# `rev-parse HEAD` and a <short-width>-char abbreviation for `rev-parse --short …` — the shape of a
# small (7) and a large (11) clone. The full oid never changes; only the abbreviation width does,
# which is exactly the clone-dependence #359 is about.
fake_git() { # <dir> <short-width>
  mkdir -p "$1/bin"
  {
    printf '#!/usr/bin/env bash\n'
    printf 'case " $* " in\n'
    printf '  *" --short"*) printf "%%s\\n" "%s" ;;\n' "${FULL_OID:0:$2}"
    printf '  *" rev-parse "*) printf "%%s\\n" "%s" ;;\n' "$FULL_OID"
    printf '  *) exit 1 ;;\n'
    printf 'esac\n'
  } > "$1/bin/git"
  chmod +x "$1/bin/git"
}

# artifact_sha <root> <simulated-short-width> -> the sha field release.sh would put in the artifact
# name on a clone whose `git --short` width is <simulated-short-width> (empty if it names nothing).
artifact_sha() { # <root> <short-width>
  local root="$1" width="$2" tmp got=""
  tmp="$(mktemp -d)"
  cp "$root/Cargo.toml" "$tmp/Cargo.toml" 2>/dev/null || true
  mkdir -p "$tmp/scripts"; cp "$root/scripts/release.sh" "$tmp/scripts/release.sh"
  fake_git "$tmp" "$width"
  # The sha field is an OFF-TAG property: in a tag pipeline the environment carries CI_COMMIT_TAG,
  # and release.sh would return the tag instead of deriving a name (the #431 defect). Drop it here.
  got="$(cd "$tmp" && PATH="$tmp/bin:$PATH" env -u CI_COMMIT_TAG bash scripts/release.sh --print-version 2>/dev/null || true)"
  rm -rf "$tmp" 2>/dev/null || true
  case "$got" in *-g*) printf '%s' "${got##*-g}" ;; esac
}

# derived_version <root> <describe-output|FAIL> -> what release.sh's `--print-derived-version`
# emits for a clone whose `git describe --tags --match v*.*.0 --long` answers <describe-output>
# (or fails, for FAIL). Same technique as artifact_sha: copy the REAL release.sh beside a stub git,
# so the seam is measured as implemented rather than re-implemented here.
derived_version() { # <root> <describe-output|FAIL>
  local root="$1" answer="$2" tmp got=""
  tmp="$(mktemp -d)"
  cp "$root/Cargo.toml" "$tmp/Cargo.toml" 2>/dev/null || true
  mkdir -p "$tmp/scripts"; cp "$root/scripts/release.sh" "$tmp/scripts/release.sh"
  mkdir -p "$tmp/bin"
  if [ "$answer" = FAIL ]; then
    printf '#!/usr/bin/env bash\ncase " $* " in\n  *" describe "*) exit 128 ;;\n  *" rev-parse "*) printf "%s\\n" "%s" ;;\n  *) exit 1 ;;\nesac\n' "$FULL_OID" > "$tmp/bin/git"
  else
    printf '#!/usr/bin/env bash\ncase " $* " in\n  *" describe "*) printf "%%s\\n" "%s" ;;\n  *" rev-parse "*) printf "%%s\\n" "%s" ;;\n  *) exit 1 ;;\nesac\n' "$answer" "$FULL_OID" > "$tmp/bin/git"
  fi
  chmod +x "$tmp/bin/git"
  got="$(cd "$tmp" && PATH="$tmp/bin:$PATH" env -u CI_COMMIT_TAG bash scripts/release.sh --print-derived-version 2>/dev/null)" || got="!"
  rm -rf "$tmp" 2>/dev/null || true
  printf '%s' "$got"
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
  local rel="$root/scripts/release.sh"
  if [ ! -f "$rel" ]; then
    echo "FAIL: $rel is missing" >&2; fails=$((fails + 1))
  else
    local tmp; tmp="$(mktemp -d)"
    cp "$root/Cargo.toml" "$tmp/Cargo.toml" 2>/dev/null || true
    mkdir -p "$tmp/scripts"; cp "$rel" "$tmp/scripts/release.sh"
    sed -i "s/^version[[:space:]]*=[[:space:]]*\"[^\"]*\"/version = \"$SENTINEL\"/" "$tmp/Cargo.toml"
    local got=""
    if [ -f "$tmp/Cargo.toml" ]; then
      # Perturbation is an OFF-TAG property (#431): on a tag release.sh returns $CI_COMMIT_TAG and
      # the sentinel never reaches the output, so the derivation check would not be exercised.
      got="$(cd "$tmp" && env -u CI_COMMIT_TAG bash scripts/release.sh --print-version 2>/dev/null || true)"
    fi
    rm -rf "$tmp" 2>/dev/null || true
    if ! printf '%s' "$got" | grep -q "$SENTINEL"; then
      echo "FAIL: scripts/release.sh does not derive its version from [workspace.package] (#139):" >&2
      echo "      with the workspace version set to $SENTINEL it produced '${got:-<no output>}'." >&2
      local lit; lit="$(grep -nE 'VERSION=["'"'"']?v[0-9]' "$rel" 2>/dev/null || true)"
      [ -n "$lit" ] && echo "      hardcoded literal — $lit" >&2
      echo "      the artifact name must follow a workspace bump, not a literal, and --print-version is the seam." >&2
      fails=$((fails + 1))
    fi
  fi

  # 3. The artifact name's sha field has a FIXED width, independent of the clone (#359).
  #    Simulate a small (git --short=7) and a large (--short=11) clone of the SAME commit and
  #    require release.sh to emit the same, correctly-sized, full-oid-derived field on both.
  if [ -f "$rel" ]; then
    local want="${FULL_OID:0:$EXPECTED_SHA_WIDTH}" small large
    small="$(artifact_sha "$root" 7)"; large="$(artifact_sha "$root" 11)"
    if [ -z "$small" ] && [ -z "$large" ]; then
      echo "FAIL: scripts/release.sh emitted no -g<sha> field at all (#359); cannot verify its width." >&2
      fails=$((fails + 1))
    elif [ "$small" != "$want" ] || [ "$large" != "$want" ] || [ "$small" != "$large" ]; then
      echo "FAIL: the artifact name's sha field is not a fixed width (#359):" >&2
      echo "      with one clone's git --short=7 and another's --short=11 of oid $FULL_OID," >&2
      echo "      release.sh named them '…-g$small' and '…-g$large'; expected '…-g$want' ($EXPECTED_SHA_WIDTH chars) on both." >&2
      echo "      name the artifact from the FULL oid truncated to a constant, not from --short." >&2
      fails=$((fails + 1))
    fi
  fi

  # 5. A CLEAN tree reports no `-dirty` (#687). The CI `build` job stages its own inputs —
  #    `sage-gui`, `hunch.pyz`, `python-runtime.tar.gz`, `.cargo/` — into the checkout root before
  #    calling release.sh, and none of them is gitignored. A dirty predicate that counts UNTRACKED
  #    files therefore stamped every CI build `-dirty` and the stamp named a build that never
  #    existed. Measured on a REAL repo with a REAL commit, because the whole distinction is
  #    git's own (untracked != uncommitted). Both directions are asserted: untracked inputs must
  #    NOT make it dirty, and a modified TRACKED file still MUST.
  if [ -f "$rel" ]; then
    if ! command -v git >/dev/null 2>&1; then
      echo "FAIL: git is not on PATH, so the build-stamp dirty predicate cannot be verified (#687)." >&2
      echo "      an unmeasured stamp is not a passing stamp." >&2
      fails=$((fails + 1))
    else
      local gtmp got_clean got_tracked
      gtmp="$(mktemp -d)"
      mkdir -p "$gtmp/scripts"; cp "$rel" "$gtmp/scripts/release.sh"; chmod +x "$gtmp/scripts/release.sh"
      cp "$root/Cargo.toml" "$gtmp/Cargo.toml" 2>/dev/null || printf '[workspace.package]\nversion = "0.0.0"\n' > "$gtmp/Cargo.toml"
      printf 'tracked\n' > "$gtmp/bundle.lock"
      ( cd "$gtmp" && git init -q . && git -c user.email=gate@local -c user.name=gate \
          add Cargo.toml bundle.lock scripts/release.sh && git -c user.email=gate@local -c user.name=gate \
          commit -qm base ) >/dev/null 2>&1 || true
      # The build job's inputs: UNTRACKED and not gitignored. A clean tree still carrying them.
      ( cd "$gtmp" && : > sage-gui && : > hunch.pyz && : > python-runtime.tar.gz && mkdir -p .cargo )
      got_clean="$( cd "$gtmp" && bash scripts/release.sh --print-stamp 2>/dev/null || true )"
      ( cd "$gtmp" && printf 'edited\n' >> bundle.lock )
      got_tracked="$( cd "$gtmp" && bash scripts/release.sh --print-stamp 2>/dev/null || true )"
      rm -rf "$gtmp" 2>/dev/null || true

      case "$got_clean" in
        *-dirty*)
          echo "FAIL: a CLEAN tree reports '-dirty' in its build stamp (#687):" >&2
          echo "      release.sh --print-stamp said '${got_clean:-<no output>}' with only UNTRACKED" >&2
          echo "      build inputs present (sage-gui, hunch.pyz, python-runtime.tar.gz, .cargo/)." >&2
          echo "      those are the build job's INPUTS, not uncommitted work; count only TRACKED" >&2
          echo "      changes (git status --porcelain --untracked-files=no)." >&2
          fails=$((fails + 1)) ;;
        "") echo "FAIL: scripts/release.sh --print-stamp emitted nothing (#687); the stamp is unmeasured." >&2
            fails=$((fails + 1)) ;;
      esac
      case "$got_tracked" in
        *-dirty*) ;;
        *) echo "FAIL: a MODIFIED TRACKED file does not report '-dirty' (#687):" >&2
           echo "      release.sh --print-stamp said '${got_tracked:-<no output>}' after editing a" >&2
           echo "      tracked file. That build is not the commit it names and must say so." >&2
           fails=$((fails + 1)) ;;
      esac
    fi
  fi

  # 6. The DERIVED version follows a describe line, and REFUSES to invent one (#700). Proven by
  #    SIMULATION on the real release.sh, like check 3: a stub git answers `git describe` with a
  #    known line, and the number release.sh prints must be MAJOR.MINOR.<count> from that line. Then
  #    the describe FAILS, and `--print-derived-version` must exit non-zero with NO output — the
  #    issue's rule that a tagless build fails loudly instead of silently falling back to 0.2.0.
  #    Only a release.sh that carries the seam is measured here: the SELF-TEST fixtures below are
  #    minimal fakes for checks 1/2/3/5, and the derivation itself is proven separately, both there
  #    (a following describe line, a missing tag) and by the `fakederived` negative control.
  if [ -f "$rel" ] && grep -q -- '--print-derived-version' "$rel"; then
    local dgot
    dgot="$(derived_version "$root" "v0.2.0-1752-g${FULL_OID:0:9}")"
    if [ "$dgot" != "0.2.1752" ]; then
      echo "FAIL: release.sh --print-derived-version does not follow git describe (#700):" >&2
      echo "      describe answered 'v0.2.0-1752-g${FULL_OID:0:9}'; expected '0.2.1752', got '${dgot:-<no output>}'." >&2
      echo "      MAJOR.MINOR come from the vX.Y.0 tag and PATCH is the commits since it." >&2
      fails=$((fails + 1))
    fi
    # A tag at HEAD has a zero patch — the milestone itself, not a missing value.
    dgot="$(derived_version "$root" "v0.2.0-0-g${FULL_OID:0:9}")"
    if [ "$dgot" != "0.2.0" ]; then
      echo "FAIL: a tag AT HEAD must derive its own MAJOR.MINOR.0 (#700):" >&2
      echo "      describe answered 'v0.2.0-0-g${FULL_OID:0:9}'; expected '0.2.0', got '${dgot:-<no output>}'." >&2
      fails=$((fails + 1))
    fi
    dgot="$(derived_version "$root" FAIL)"
    if [ "$dgot" != "!" ]; then
      echo "FAIL: with no reachable tag, release.sh --print-derived-version must FAIL, not answer (#700):" >&2
      echo "      it printed '${dgot:-<no output>}' where '!' means a non-zero exit." >&2
      echo "      A silent fallback to the workspace literal is the defect (every build was 0.2.0)." >&2
      fails=$((fails + 1))
    fi
  fi

  # 4. ON A TAG ONLY (#431): the tag IS the shipped version, so it must be exactly what release.sh
  #    prints and it must name the workspace version it ships. Checks 2 and 3 above deliberately
  #    run with CI_COMMIT_TAG unset; this arm is what actually measures the tag path.
  local tagname="${CI_COMMIT_TAG:-}"
  if [ -n "$tagname" ]; then
    # 4a. `--print-version` must equal the tag by EXACT string equality. A `-g` substring test (the
    #     shape checks 2/3 use) could false-positive on a tag whose name contains one.
    local tgot=""
    if [ -f "$rel" ]; then
      tgot="$(cd "$root" && bash scripts/release.sh --print-version 2>/dev/null || true)"
    fi
    if [ "$tgot" != "$tagname" ]; then
      echo "FAIL: on tag '$tagname', scripts/release.sh --print-version must equal the tag (#431):" >&2
      echo "      it printed '${tgot:-<no output>}'." >&2
      echo "      the shipped artifact is named from the tag, so the seam must agree with it." >&2
      fails=$((fails + 1))
    fi

    # 4b. The tag must be a MILESTONE tag `vX.Y.0` (#700). The version is no longer bumped by
    #     hand — MAJOR.MINOR come from the tag and PATCH is the commit count — so the workspace
    #     literal no longer names a release and comparing the tag to it would measure the old
    #     model. A `vX.Y.1` tag is refused on purpose: PATCH belongs to the commit count, and a
    #     hand-cut patch tag would fight it.
    case "$tagname" in
      v*.*.0) ;;
      *)
        echo "FAIL: tag '$tagname' is not a milestone tag vX.Y.0 (#700):" >&2
        echo "      PATCH is derived from the commit count since the tag, so a release tag carries" >&2
        echo "      a zero patch. Tag the next milestone as vX.Y.0." >&2
        fails=$((fails + 1))
        ;;
    esac
  fi

  if [ "$fails" -eq 0 ]; then
    if [ -n "$tagname" ]; then
      echo "version-gate: PASS — every crate inherits; release.sh follows a workspace bump; the artifact sha width is fixed; a clean tree reports no -dirty; the derived version follows a describe line and REFUSES a missing tag; TAG arm: release.sh --print-version equals CI_COMMIT_TAG=$tagname and the tag is a vX.Y.0 milestone."
    else
      echo "version-gate: PASS — every crate inherits; release.sh follows a workspace bump; the artifact sha width is fixed; a clean tree reports no -dirty (#687); no tag arm (CI_COMMIT_TAG unset)."
    fi
    return 0
  fi
  return 1
}

# write a minimal release.sh that DERIVES the version (fixed sha width), LITERALISES it, derives
# it with a CLONE-DEPENDENT sha width (the #359 bug), or DERIVES BUT IGNORES the tag (the #431
# negative control), for the self-test. The derive modes mirror release.sh's precedence: a tag, when
# present, IS the version; only `notag` deliberately drops that arm so the tag assertion can RED.
fake_release() { # <path> <derive|literal|varshort|notag|stampdirty|fakederived>
  local p="$1" mode="$2"
  { printf '#!/usr/bin/env bash\nset -euo pipefail\ncd "$(dirname "$0")/.."\n'
    # The build-stamp seam (#687). Every mode answers it, so check 5 measures the DIRTY PREDICATE
    # alone and never goes red for a reason belonging to checks 2-4. `stampdirty` is the pre-#687
    # predicate: plain `git status --porcelain`, which counts UNTRACKED files as uncommitted work.
    printf 'case " ${1:-} " in\n'
    printf '  *" --print-stamp "*)\n'
    if [ "$mode" = stampdirty ]; then
      printf '    s="$(git status --porcelain 2>/dev/null || true)"\n'
    else
      printf '    s="$(git status --porcelain --untracked-files=no 2>/dev/null || true)"\n'
    fi
    printf '    d=""; [ -z "$s" ] || d="-dirty"\n'
    printf '    echo "release: build stamp deadbeefcafe 2026-01-01$d"; exit 0 ;;\n'
    printf 'esac\n'
    if [ "$mode" = fakederived ]; then
      # Advertises `--print-derived-version` but ALWAYS answers `0.2.0` — the pre-#700 shape, where
      # a build with no reachable tag silently fell back to the workspace literal. Check 6 must RED.
      printf 'case " ${1:-} " in *" --print-derived-version "*) echo "0.2.0"; exit 0 ;; esac\n'
      printf 'echo "v0.1.0-gself"\n'
    elif [ "$mode" = literal ]; then
      printf 'echo "v0.1.0-gself"\n'
    else
      if [ "$mode" != notag ]; then
        printf 'if [ -n "${CI_COMMIT_TAG:-}" ]; then printf "%%s\\n" "$CI_COMMIT_TAG"; exit 0; fi\n'
      fi
      printf 'v="$(sed -n "/^\\[workspace\\.package\\]/,/^\\[/p" Cargo.toml | sed -n "s/^version[[:space:]]*=[[:space:]]*\\"\\(.*\\)\\".*/\\1/p" | head -1)"\n'
      if [ "$mode" = varshort ]; then
        printf 'sha="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"\n'
      else
        printf 'oid="$(git rev-parse HEAD 2>/dev/null || echo unknown)"\n'
        printf 'if [ "${#oid}" -eq 40 ]; then sha="${oid:0:12}"; else sha="$oid"; fi\n'
      fi
      printf 'echo "v${v}-g${sha}"\n'
    fi
  } > "$p"
}

self_test() {
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  ok()  { printf '  ok:   %s\n' "$1"; }
  bad() { printf '  FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }
  # Does <text> contain <substring>? A `printf '%s' "$text" | grep -q` under `pipefail` is not
  # dependable for this: grep -q exits at the FIRST match, printf then takes EPIPE on whatever it
  # had left to write, and the pipeline reports grep's 0 only while that write still had room. The
  # arms below all read the verdict back out of `$out`, so a lost match surfaced as "wrong reason"
  # — a check that reported the failure it did see, with the REASON of one that did not fire. The
  # `case` form streams nothing and cannot be truncated; CI proved the flake, a local repro did not.
  has() { case "$1" in *"$2"*) return 0 ;; esac; return 1; }
  # The first `FAIL:` line of <text>, for quoting into an ok() as the reason actually given.
  first_fail() { case "$1" in *"FAIL: "*) printf '%s' "${1#*FAIL: }" ;; esac | head -1; }
  mkroot() { # <dir> <manifest-version> <derive|literal|varshort|notag> <inherit|hardcode>
    mkdir -p "$1/crates/jack-x/ops" "$1/ops" "$1/scripts"
    printf '[workspace]\nmembers = ["crates/jack-x"]\n[workspace.package]\nversion = "%s"\n' "$2" > "$1/Cargo.toml"
    if [ "$4" = inherit ]; then printf '[package]\nname = "jack-x"\nversion.workspace = true\n' > "$1/crates/jack-x/Cargo.toml"
    else printf '[package]\nname = "jack-x"\nversion = "%s"\n' "$2" > "$1/crates/jack-x/Cargo.toml"; fi
    fake_release "$1/scripts/release.sh" "$3"
  }

  # --- OFF-TAG arms: CI_COMMIT_TAG UNSET (the existing contract, unchanged). -------------------
  mkroot "$tmp/good" 0.1.0 derive inherit
  if ( unset CI_COMMIT_TAG; check_tree "$tmp/good" ) >/dev/null 2>&1; then ok "off-tag good tree PASS"; else bad "off-tag good tree expected PASS"; fi

  mkroot "$tmp/hard" 0.1.0 derive hardcode
  if out="$( ( unset CI_COMMIT_TAG; check_tree "$tmp/hard" ) 2>&1 )"; then bad "check 1 expected RED"; else
    has "$out" 'hardcode a version' && ok "hardcoded-crate RED — $(first_fail "$out")" || bad "check 1 wrong reason: $out"
  fi

  mkroot "$tmp/lit" 0.1.0 literal inherit
  if out="$( ( unset CI_COMMIT_TAG; check_tree "$tmp/lit" ) 2>&1 )"; then bad "check 2 expected RED"; else
    has "$out" 'does not derive' && ok "literal-release RED — $(first_fail "$out")" || bad "check 2 wrong reason: $out"
  fi

  mkroot "$tmp/var" 0.1.0 varshort inherit
  if out="$( ( unset CI_COMMIT_TAG; check_tree "$tmp/var" ) 2>&1 )"; then bad "check 3 expected RED"; else
    has "$out" 'not a fixed width' && ok "clone-dependent sha RED — $(first_fail "$out")" || bad "check 3 wrong reason: $out"
  fi

  # Negative control for check 5 (#687): a release.sh whose dirty predicate counts UNTRACKED files
  # — the exact pre-#687 shape — must RED on a clean tree that merely carries the build inputs.
  mkroot "$tmp/stampdirty" 0.1.0 stampdirty inherit
  if out="$( ( unset CI_COMMIT_TAG; check_tree "$tmp/stampdirty" ) 2>&1 )"; then
    bad "check 5 expected RED (untracked build inputs reported as -dirty)"
  else
    has "$out" 'CLEAN tree reports' \
      && ok "dirty-stamp RED — $(first_fail "$out")" \
      || bad "check 5 wrong reason: $out"
  fi

  # Derivations (#700), measured through the REAL release.sh with a stub git.
  if [ "$(derived_version "$SELF_DIR/.." "v0.2.0-1752-g${FULL_OID:0:9}")" = "0.2.1752" ]; then
    ok "derived version follows describe (v0.2.0-1752-… -> 0.2.1752)"
  else
    bad "derived version did not follow describe: '$(derived_version "$SELF_DIR/.." "v0.2.0-1752-g${FULL_OID:0:9}")'"
  fi
  if [ "$(derived_version "$SELF_DIR/.." FAIL)" = "!" ]; then
    ok "derived version FAILS loudly with no tag (never falls back to the workspace literal)"
  else
    bad "derived version did not FAIL with no tag: '$(derived_version "$SELF_DIR/.." FAIL)'"
  fi

  # Negative control for check 6 (#700): a release.sh that answers the seam but always says 0.2.0
  # — the silent fallback the issue forbids — must RED.
  mkroot "$tmp/dsilent" 0.1.0 fakederived inherit
  if out="$( ( unset CI_COMMIT_TAG; check_tree "$tmp/dsilent" ) 2>&1 )"; then
    bad "check 6 expected RED (release.sh falls back to 0.2.0 with no tag)"
  else
    has "$out" 'does not follow git describe' \
      && ok "silent 0.2.0 fallback RED — $(first_fail "$out")" \
      || bad "check 6 wrong reason: $out"
  fi

  # --- TAG arms (#431): the env is SIMULATED, no tag is created. `derive` mirrors release.sh's
  # precedence, so with CI_COMMIT_TAG exported it prints the tag; `notag` deliberately does not. ----
  mkroot "$tmp/taggood" 0.1.0 derive inherit
  if ( export CI_COMMIT_TAG=v0.1.0; check_tree "$tmp/taggood" ) >/dev/null 2>&1; then
    ok "tag good tree PASS with CI_COMMIT_TAG=v0.1.0 (print-version == tag == v<workspace.version>)"
  else
    bad "tag good tree expected PASS with CI_COMMIT_TAG=v0.1.0"
  fi

  # Negative control for assertion 4a: a release.sh that IGNORES the tag must RED (the shape of the
  # pre-#431 fixture, whose derivation probe never saw the env that triggers the class).
  mkroot "$tmp/tagignore" 0.1.0 notag inherit
  if out="$( ( export CI_COMMIT_TAG=v0.1.0; check_tree "$tmp/tagignore" ) 2>&1 )"; then
    bad "tag --print-version arm expected RED"
  else
    has "$out" 'must equal the tag' && ok "tag print-version RED (release.sh ignores the tag) — $(first_fail "$out")" || bad "tag print-version wrong reason: $out"
  fi

  # Negative control for assertion 4b: a PLANTED tag that is not a milestone `vX.Y.0`. PATCH is
  # the commit count now, so a hand-cut patch tag must RED rather than race the derivation.
  mkroot "$tmp/tagmismatch" 0.1.0 derive inherit
  if out="$( ( export CI_COMMIT_TAG=v0.2.1; check_tree "$tmp/tagmismatch" ) 2>&1 )"; then
    bad "planted non-milestone tag expected RED"
  else
    has "$out" 'not a milestone tag' && ok "non-milestone tag RED (v0.2.1 is not vX.Y.0) — $(first_fail "$out")" || bad "milestone tag wrong reason: $out"
  fi

  [ "$fails" -eq 0 ] || { echo "SELF-TEST FAIL: $fails case(s)." >&2; exit 1; }
  echo "SELF-TEST PASS: check 1 RED on a hardcoded crate; check 2 RED on a literal release.sh; check 3 RED on a --short-named artifact; check 5 RED on an untracked-counting dirty predicate; GREEN on a clean tree; the derived version follows a describe line and FAILS on a missing tag; TAG arms: PASS with CI_COMMIT_TAG exported, RED when release.sh ignores the tag, RED on a planted non-milestone tag."
}

case "${1:-}" in
  --self-test) self_test; exit 0 ;;
  --help|-h)   echo "usage: ops/version-gate.sh [root] | --self-test" >&2; exit 2 ;;
  *)           check_tree "${1:-$(cd "$SELF_DIR/.." && pwd)}" ;;
esac
