#!/usr/bin/env bash
# Publish-surface gate (#112, plan 6.4.1): FAIL if an excluded path reaches the export tree.
#
#   ops/publish-gate.sh [tree]
#
# With no argument: build a fresh export (ops/publish-export.sh) into a temp dir and check it.
# With an argument:  check the given tree directly (used to prove the gate can go RED — plant
#                    an excluded path into a scratch tree, run the gate, watch it exit 1).
# With --self-test:  the demonstrated negative control (plan 6.4.1) — check a clean tree (GREEN),
#                    plant the first excluded path from the list, assert RED, and report. A gate
#                    only ever seen to pass is a claim; this makes the FAIL reproducible in CI.
#
# The exclusion list is the SAME ops/publish-exclude.txt the export prunes from and the
# ip-fixtures scanner derives its SKIP from — one list, no drift.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
LIST="${PUBLISH_EXCLUDE:-$HERE/publish-exclude.txt}"   # PUBLISH_EXCLUDE: self-test override only

[ -f "$LIST" ] || { echo "missing exclusion list: $LIST" >&2; exit 1; }

case "${1:-}" in
  --self-test)
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    out="$tmp/export"; mkdir -p "$out"
    # A synthetic HOME carrying a .git-credentials, so the BELT (the org-specific half) can RUN here
    # the way it runs for the operator. Synthetic host — no real value.
    fhome="$tmp/home"; mkdir -p "$fhome"
    printf 'https://user:tok@synth-gitlab.example\n' > "$fhome/.git-credentials"
    run() { HOME="${1:-$fhome}" "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1; }

    run || { echo "SELF-TEST FAIL: gate went RED on a clean (empty) tree."; exit 1; }
    # Plant the FIRST entry of the canonical list — no second hardcoded path to drift from it.
    # (sed -n ...q, not grep|head: under `set -o pipefail` the pipe can SIGPIPE the grep.)
    pat="$(sed -n '/^[[:space:]]*[^#[:space:]]/ {p;q;}' "$LIST")"
    [ -n "$pat" ] || { echo "SELF-TEST FAIL: exclusion list has no entries."; exit 1; }
    case "$pat" in
      */) mkdir -p "$out/$pat"; : > "$out/${pat}PLANTED" ;;
      *)  mkdir -p "$out/$(dirname "$pat")"; : > "$out/$pat" ;;
    esac
    run && { echo "SELF-TEST FAIL: gate stayed GREEN with a planted excluded path ($pat)."; exit 1; }
    rm -rf "$out"; mkdir -p "$out"
    run || { echo "SELF-TEST FAIL: gate RED again after the plant was removed."; exit 1; }

    # CONTENT class (#201): a synthetic RFC1918 — a CLASS member, not a real value — must go RED.
    echo "gateway 10.11.12.13" > "$out/leak.txt"
    run && { echo "SELF-TEST FAIL: an internal-class value stayed GREEN."; exit 1; }
    rm -f "$out/leak.txt"

    # LEAKED-NAME class (#860): each pattern this scrub removed must RED a tree carrying it, so a
    # re-introduction cannot pass unnoticed. Each plant carries ONLY its own pattern, so the arm
    # proves that pattern and not a neighbour. `fdef` is planted in its PATH and OWNER shapes,
    # never bare, because the bare word also occurs inside the P-vector "abcdbcdecdefdefg..." that
    # deliberately STAYS — and that vector is asserted GREEN right after.
    for plant in 'https://h:9510/v1' 'model org/x-NVFP4' 'model nvidia/x' \
                 'install .claude-local' 'install .claude_local' 'session 3T-download' \
                 'cwd /work/fdef' 'schedule owner fdef' 'fixture fdef-only' \
                 'plugin:kai' 'peer session KAI'; do
      echo "$plant" > "$out/name.txt"
      run && { echo "SELF-TEST FAIL: a leaked-name plant stayed GREEN ($plant)."; exit 1; }
    done
    rm -f "$out/name.txt"
    # The control: the surviving SHA vectors must NOT be reddened by the `fdef` branch.
    printf 'h b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"\n' > "$out/sha.txt"
    run || { echo "SELF-TEST FAIL: an SHA vector containing 'defdef' was flagged (over-broad fdef)."; exit 1; }
    rm -f "$out/sha.txt"

    # Carry the scanner's `/home/u/` accepted-by-construction rule — BOTH directions:
    echo "home /home/u/.jack/x" > "$out/synth.txt"
    run || { echo "SELF-TEST FAIL: the /home/u synthetic placeholder was flagged (over-broad)."; exit 1; }
    echo "home /home/alice/proj" > "$out/synth.txt"
    run && { echo "SELF-TEST FAIL: a real-looking /home/alice was NOT flagged."; exit 1; }
    rm -f "$out/synth.txt"

    # The CLASS ALONE must catch a real-SHAPED internal host with NO credential (HOME empty). This
    # keeps "it always runs" and "no credential needed" true at once: if this shape is not caught,
    # WIDEN the shape — do not restore the credential dependency.
    empty_home="$tmp/emptyhome"; mkdir -p "$empty_home"
    echo "peer gl-internal-host.example" > "$out/leak2.txt"
    run "$empty_home" && { echo "SELF-TEST FAIL: the CLASS alone missed an internal-host shape with no credential."; exit 1; }
    rm -f "$out/leak2.txt"
    # And with NO credential on a CLEAN tree the gate is GREEN: the belt's absence is reported, not
    # fatal — it is redundant with the class, so it must not change the verdict.
    run "$empty_home" || { echo "SELF-TEST FAIL: a clean tree with no credential was RED (belt not redundant)."; exit 1; }
    # The PASS LINE must name which belt half actually ran — a belt that did NOT run must never be
    # described as clean. The verdict above is exit-code based and stays verdict-neutral; this
    # assertion is about the WORDING, because the wording is what a reader cites as evidence.
    plain="$(HOME="$empty_home" "$HERE/publish-gate.sh" "$out" 2>/dev/null)"
    case "$plain" in
      *"org host belt: not applied"*) ;;
      *) echo "SELF-TEST FAIL: a clean run with NO credential did not report the belt as NOT APPLIED (got: $plain)."; exit 1 ;;
    esac
    plain="$(HOME="$fhome" "$HERE/publish-gate.sh" "$out" 2>/dev/null)"
    case "$plain" in
      *"org host belt: clean"*) ;;
      *) echo "SELF-TEST FAIL: a clean run WITH a credential did not report the belt as clean (got: $plain)."; exit 1 ;;
    esac

    # CONTENT-SCAN exemptions (#201): per-FILE, reason-required, never a blanket.
    # #242 A excludes ops/** and conformance/** from the export, so the exempt fixtures are planted
    # at a NEUTRAL path outside both: the exemption MECHANISM must be exercised without colliding
    # with the PATH-exclusion mechanism (a conformance path here would be flagged as an EXCLUDED
    # path, not judged on its content). The default content-scan-exempt.txt is overridden below, so
    # the assertion is about this synthetic entry, not the repo's own list.
    mkdir -p "$out/src/selfref" "$out/src/other"
    echo "peer gl-internal.example" > "$out/src/selfref/scan.py"                 # the EXEMPT path
    printf 'src/selfref/scan.py  # synthetic self-referential fixture for this self-test\n' > "$tmp/exempt.txt"
    CONTENT_SCAN_EXEMPT="$tmp/exempt.txt" HOME="$fhome" "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1 \
      || { echo "SELF-TEST FAIL: an EXEMPT file was flagged (exemption not applied)."; exit 1; }
    echo "peer gl-internal.example" > "$out/src/other/mod.py"                    # the SAME value, NOT exempt
    CONTENT_SCAN_EXEMPT="$tmp/exempt.txt" HOME="$fhome" "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1 \
      && { echo "SELF-TEST FAIL: a NON-exempt file with the same value stayed GREEN (blanket exemption)."; exit 1; }
    rm -rf "$out/src"
    printf 'src/selfref/scan.py\n' > "$tmp/badexempt.txt"                        # an entry with NO reason
    if CONTENT_SCAN_EXEMPT="$tmp/badexempt.txt" HOME="$fhome" "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1; then
      echo "SELF-TEST FAIL: a reason-less exemption entry did NOT fail the gate."; exit 1
    fi

    # stale-entry check (#242): an exact entry matching NOTHING in the source is rot -> RED.
    # The real list is GREEN against the real source; append one bogus exact path and it must refuse.
    { cat "$LIST"; printf 'docs/no-such-file-xyz.md\n'; } > "$tmp/stalelist.txt"
    if PUBLISH_EXCLUDE="$tmp/stalelist.txt" HOME="$fhome" "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1; then
      echo "SELF-TEST FAIL: a stale exclusion entry (matches nothing in the source) did NOT fail the gate."; exit 1
    fi
    # and the real list, unmodified, still passes the stale check (no false RED from the addition)
    PUBLISH_EXCLUDE="$LIST" HOME="$fhome" "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1 \
      || { echo "SELF-TEST FAIL: the unmodified exclusion list was RED on the stale-entry check."; exit 1; }

    echo "SELF-TEST PASS: clean GREEN; planted '$pat' RED; class value RED; /home/u GREEN; /home/alice RED; internal-host shape RED with NO credential; clean+no-credential GREEN; belt reported NOT APPLIED without a credential and clean with one; exempt file GREEN; same value non-exempt RED; reason-less exemption RED; a stale exclusion entry RED; the unmodified list GREEN on the stale check."
    exit 0
    ;;
esac

TREE="${1:-}"
TMP=""
MANIFEST=""
cleanup() { if [ -n "$TMP" ]; then rm -rf "$TMP"; fi; if [ -n "$MANIFEST" ]; then rm -f "$MANIFEST"; fi; }
trap cleanup EXIT

if [ -z "$TREE" ]; then
  TMP="$(mktemp -d)"
  "$HERE/publish-export.sh" "$TMP" >/dev/null
  TREE="$TMP"
fi
[ -d "$TREE" ] || { echo "not a directory: $TREE" >&2; exit 1; }

shopt -s globstar nullglob dotglob
found=0
while IFS= read -r line || [ -n "$line" ]; do
  line="${line%$'\r'}"
  case "$line" in ''|\#*) continue ;; esac
  for m in "$TREE"/$line; do
    # A word with no glob metacharacter is NOT pathname-expanded, so nullglob never fires for a
    # literal like `ops/shift-log.md`: the loop would see the literal string and report a phantom
    # hit. Test existence to distinguish a real match from an unmatched literal; catch broken symlinks.
    [ -e "$m" ] || [ -L "$m" ] || continue
    echo "FAIL: excluded path present in publish tree: ${m#"$TREE"/}"
    found=1
  done
done < "$LIST"
shopt -u globstar nullglob dotglob

if [ "$found" -ne 0 ]; then
  echo "publish-gate RED: the publish tree contains excluded path(s) — do NOT publish."
  exit 1
fi
echo "publish-gate GREEN: no excluded path in the publish tree."

# ---------------------------------------------------------------------------
# EMBEDDED-FIXTURE check (#376). Exclusion cannot rewrite a file, so a product integration test
# that `include_str!`s a path under a PRUNED tree (`conformance/`, `docs/spec/`) compiles in the
# source repo and CANNOT compile in the export. The mechanism for that is the list above — drop
# the test file too — but the list is hand-kept and it missed one: `crates/jack-cli/tests/
# slash_dispatch.rs` was pruned-out of the export while the file stayed, so the Windows mirror's
# `cargo test --no-run -p jack-cli` died with os error 3 on a fixture that was not there and the
# jack-cli test target never reached a verdict (run 41065539198, windows-2022). Integration tests
# (crates/*/tests/) are separate cargo targets, so the fix is always the same — list the file.
# Out of scope by construction: `#[cfg(test)]` pins inside LIBRARY src modules (jack-provider,
# jack-tui), documented in the list as a #242 follow-up; they compile only when that crate's own
# test target is built, which the export never does.
embed_check() {
  python3 - "$TREE" <<'PY'
import os, re, sys
root = os.path.abspath(sys.argv[1])
pat = re.compile(r'include_(?:str|bytes)!\(\s*"([^"]+)"\s*\)')
bad, seen = [], 0
for dirpath, dirnames, filenames in os.walk(os.path.join(root, "crates")):
    if os.path.basename(dirpath) != "tests":
        continue
    for name in sorted(filenames):
        if not name.endswith(".rs"):
            continue
        path = os.path.join(dirpath, name)
        seen += 1
        with open(path, encoding="utf-8", errors="replace") as fh:
            for lineno, line in enumerate(fh, 1):
                for m in pat.finditer(line):
                    target = os.path.normpath(os.path.join(os.path.dirname(path), m.group(1)))
                    if not os.path.exists(target):
                        bad.append((os.path.relpath(path, root), lineno, m.group(1)))
for rel, lineno, target in bad:
    print(f"FAIL: product test embeds a path that the export pruned: {rel}:{lineno} -> {target}")
    print(f"      remedy: add {rel} to ops/publish-exclude.txt (the test cannot compile against a pruned tree).")
print(f"CHECKED {seen}")
sys.exit(1 if bad else 0)
PY
}
if ! embed_out="$(embed_check)"; then
  printf '%s\n' "$embed_out" | grep -v '^CHECKED ' || true
  echo "publish-gate RED: an exported product test embeds a pruned path — it cannot compile."
  exit 1
fi
echo "publish-gate: embedded-fixture check clean (${embed_out##*CHECKED } product integration test file(s))."

# ---------------------------------------------------------------------------
# STALE-ENTRY check (#242). The loop above only proves that excluded paths are ABSENT from the
# tree — an entry that matches nothing (because a lane RENAMED the file and left the old name
# here) is trivially "absent" too, so the renamed path SHIPS unpruned and un-scanned. That leak
# shipped twice: `docs/anthropic-trace-triage.md` -> `provider-trace-triage.md` (67 hits) and
# `crates/jack-beast/tests/wire.rs` -> `jack-sage` (2 hits). A glob-less entry must match at least
# one path in the SOURCE; one that matches none is rot and refuses the publish.
# Source = HEAD by default; PUBLISH_SOURCE_MANIFEST overrides it (self-test only).
if [ "${PUBLISH_SKIP_STALE_CHECK:-}" != "1" ]; then
  MANIFEST="${PUBLISH_SOURCE_MANIFEST:-}"
  if [ -z "$MANIFEST" ]; then
    MANIFEST="$(mktemp)"
    git -C "$ROOT" ls-tree -r --name-only HEAD > "$MANIFEST" 2>/dev/null || : > "$MANIFEST"
  fi
  if [ -s "$MANIFEST" ]; then
    stale=0
    while IFS= read -r line || [ -n "$line" ]; do
      line="${line%$'\r'}"
      case "$line" in ''|\#*) continue ;; esac
      case "$line" in *'*'*|*'?'*|*'['*) continue ;; esac   # a glob is allowed to match nothing
      if [ "${line%/}" != "$line" ]; then
        grep -q -- "^${line}" "$MANIFEST" \
          || { echo "FAIL: stale exclusion entry (no such dir in source): $line"; stale=1; }
      else
        grep -qxF -- "$line" "$MANIFEST" \
          || { echo "FAIL: stale exclusion entry (no such file in source): $line"; stale=1; }
      fi
    done < "$LIST"
    if [ "$stale" -ne 0 ]; then
      echo "publish-gate RED: ops/publish-exclude.txt names path(s) absent from the source — a" >&2
      echo "  rename most likely stranded them, so the renamed path now SHIPS unpruned. Update the list." >&2
      exit 1
    fi
  fi
fi

# ---------------------------------------------------------------------------
# CONTENT scan. The path check above enforces ops/publish-exclude.txt; it says nothing about
# what the surviving files CONTAIN. 2026-10-12: the export was path-clean and GREEN while
# docs/fixtures-publication-scan.md still named the internal GitLab host in its own text — the
# audit report leaking the thing it audits. #106 has two halves (exclude AND redact) and only
# the first was gated.
#
# #201: this scan used to READ the internal host from the operator's credential file and, when
# that file was absent, print "content scan SKIPPED (not passed)" and `return 0`, which the caller
# read as CLEAN. A check that cannot run must never be green. It also grepped only the one host it
# had been taught. Two halves now, told apart:
#   * the CLASS half is ORG-AGNOSTIC and needs NO credential — it always runs;
#   * the BELT half is the ORG-SPECIFIC host, read at runtime and never baked in. It is REDUNDANT
#     with the class (which catches the host by its SHAPE), so an unreadable credential means NOT
#     APPLIED — reported, never silent — and NOT a verdict change. It is reported as such in the
#     PASS line too: a belt that did not run must never be described as clean.
content_scan() {
  local tree="$1" bad=0 hits ex="" line pth reason
  # Reported in the PASS line: which belt half actually ran. Set by the BELT block below.
  BELT_STATE=""
  #: The CLASS — org-agnostic, NO literal internal value here (so the file could ship without
  #: leaking one). Same family as conformance/gates/ip-fixtures/scan.py: local absolute paths,
  #: RFC1918 literals, a generic internal-host prefix shape, a URL-encoded path separator.
  local CLASS='/home/[A-Za-z0-9_.-]+/|/media/[A-Za-z0-9_./,-]*|\b(10|172|192\.168)\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\b|\bgl-[a-z0-9][a-z0-9-]*\b|[A-Za-z0-9._%-]+%2F[A-Za-z0-9._-]+|nvidia/|NVFP4|:9510|claude[-_]local|3T-download|/work/fdef|owner[ _]fdef|fdef[-_]|\b[Kk][Aa][Ii]\b'

  # CONTENT-SCAN exemptions (#201): files that hold a PATTERN by construction — a detector's own
  # regex, or its self-test fixture (which MUST contain a flagged string or it tests nothing). ONE
  # list; every entry MUST carry a reason, because an unreasoned exemption is how a scan quietly
  # stops looking — so a reason-less entry is itself a FAILURE. Per-FILE, never a directory, and
  # nothing under crates/ or docs/ (a value there is a leak, not self-reference). This is NOT the
  # publish-exclude list: a file can be publishable and still hold a pattern.
  local EXEMPT="${CONTENT_SCAN_EXEMPT:-$HERE/content-scan-exempt.txt}"
  if [ -f "$EXEMPT" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      line="${line%$'\r'}"
      case "$line" in ''|\#*) continue ;; esac
      pth="${line%%#*}"
      case "$line" in *'#'*) reason="${line#*#}" ;; *) reason="" ;; esac
      if [ -z "${reason//[[:space:]]/}" ]; then
        echo "publish-gate RED: content-scan exemption with NO reason: $line" >&2
        bad=1
        continue
      fi
      pth="$(printf '%s' "$pth" | xargs 2>/dev/null || printf '%s' "$pth")"
      ex="${ex:+$ex|}$pth"
    done < "$EXEMPT"
  fi

  # The `/home/u/` synthetic placeholder is accepted by construction (the same rule scan.py
  # carries) — a test home, not a real one. Filtered per MATCH, so a real /home/alice/ is RED.
  local filt='/home/u/'
  [ -n "$ex" ] && filt="$filt|$ex"
  hits="$(grep -rnE "$CLASS" "$tree" 2>/dev/null | grep -vE "$filt" || true)"
  if [ -n "$hits" ]; then
    echo "publish-gate RED: an internal-class value appears in the publish tree:" >&2
    printf '  %s\n' "$hits" >&2
    bad=1
  fi
  # BELT — the ORG-SPECIFIC host, read at runtime from the operator's credential file; never baked
  # into this source. It is strictly REDUNDANT with the org-agnostic CLASS above (the class catches
  # the internal host by its SHAPE), so its absence is NOT indeterminate — an unavailable belt is
  # simply NOT APPLIED. It is reported for visibility and MUST NOT change the verdict: the verdict
  # is the class scan's, and the class scan has no cannot-run state.
  local host=""
  host="$(grep -Eo '@[^/@]+' "$HOME/.git-credentials" 2>/dev/null | sed 's/^@//' \
          | grep -E 'gitlab|^gl-' | head -1)"
  if [ -z "$host" ]; then
    BELT_STATE="not applied (credential unreadable)"
    echo "publish-gate: note — the credential belt (org host) is not readable here and was not applied; the CLASS scan above still ran and decides." >&2
  else
    BELT_STATE="clean"
    hits="$(grep -rl -- "$host" "$tree" 2>/dev/null || true)"
    if [ -n "$hits" ]; then
      echo "publish-gate RED: the internal host appears in the publish tree:" >&2
      printf '  %s\n' $hits >&2
      bad=1
    fi
  fi
  return $bad
}

if ! content_scan "${TREE:-${1:-}}"; then
  echo "publish-gate: FAILED on content (see above). Redact, then re-run." >&2
  exit 1
fi
echo "publish-gate: content scan clean (internal-class: RFC1918 / internal-host shape / local paths; org host belt: ${BELT_STATE:-not applied})."
