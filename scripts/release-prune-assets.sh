#!/usr/bin/env bash
# Prune old builds from a rolling GitHub Release (#540).
#
# WHY THIS EXISTS. The rolling release accumulates one build per push to `main`: each build
# attaches `jack-<version>-<slug>.tar.gz` with its `.sha256` and `.minisig` for the three slugs
# the workflow builds, plus the shared `jack-update.json` and `jack-update.json.minisig`. Nothing
# ever removed them, and a release is capped at 1000 assets, so the upload step eventually failed
# with `HTTP 422 ... file_count limited to 1000 assets per release`. This is the step that keeps
# the newest RELEASE_ASSET_KEEP_BUILDS builds so the cap is never reached again.
#
# WHERE IT RUNS. `.github/workflows/release.yml` calls it AFTER the upload step has succeeded.
# Deleting after the upload means a failed upload never leaves a release pruned-but-empty, and
# the assets it removes are never the ones this run just attached.
#
# USAGE
#   scripts/release-prune-assets.sh --repo <owner/name> --tag <tag> --dist <dir> [--dry-run]
#   Requires RELEASE_ASSET_KEEP_BUILDS (set by the workflow env — no default here, on purpose, so
#   the workflow file stays the single source of the number) and `gh` authentication (the workflow
#   step passes GH_TOKEN from github.token).
#
# WHAT IT KEEPS — deliberately more than asked:
#   1. the newest RELEASE_ASSET_KEEP_BUILDS builds, ordered by the time the build's own assets
#      were created on the release (ISO-8601, so the newest is first; ties broken by build token);
#   2. the build this run uploaded, identified POSITIVELY from the tarballs in --dist, and every
#      asset whose name is a file in --dist — never "the newest so far";
#   3. every asset it cannot positively attribute to a build: `jack-update.json` and
#      `jack-update.json.minisig` are SHARED (overwritten by every build, so they belong to no
#      build group) and anything else unrecognized is left alone.
#
# THE SAFE DIRECTION. It REFUSES (exit 1, having deleted nothing) rather than delete on anything
# it cannot prove: an empty or failed listing, a RELEASE_ASSET_KEEP_BUILDS that is not a positive
# integer, a listing line that does not parse, a build named by --dist that is not on the release,
# or a deletion set that would touch the current build or a manifest asset. A prune that cannot
# prove it is safe does nothing at all.
#
# PAGINATION. The asset list is read with `gh api --paginate`, never from a release payload: a
# release's inline `assets` array is not the whole set once it grows (measured on the rolling
# release: 277 inline vs 278 through the paginated endpoint), so a single-page read would compute
# the wrong newest-N and delete the wrong assets.
set -euo pipefail

REPO=""; TAG=""; DIST=""; DRY_RUN=0
while [ $# -gt 0 ]; do
  case "$1" in
    --repo)   REPO=${2:?--repo needs a value}; shift 2 ;;
    --repo=*) REPO=${1#*=}; shift ;;
    --tag)    TAG=${2:?--tag needs a value}; shift 2 ;;
    --tag=*)  TAG=${1#*=}; shift ;;
    --dist)   DIST=${2:?--dist needs a value}; shift 2 ;;
    --dist=*) DIST=${1#*=}; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) sed -n '2,39p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "release-prune-assets: unknown argument '$1'" >&2; exit 2 ;;
  esac
done

die() { echo "release-prune-assets: REFUSING — $*" >&2; exit 1; }

[ -n "$REPO" ] || die "--repo is required (owner/name, never inferred from a git remote)"
[ -n "$TAG" ]  || die "--tag is required"
[ -n "$DIST" ] && [ -d "$DIST" ] || die "--dist must name the directory holding this run's assets"
# Auth is `gh`'s own: the workflow step sets GH_TOKEN from `github.token`, and a run with neither
# fails on the first API call below (caught by the `|| die` there) rather than deleting anything.

KEEP="${RELEASE_ASSET_KEEP_BUILDS:-}"
case "$KEEP" in
  ''|*[!0-9]*) die "RELEASE_ASSET_KEEP_BUILDS must be a positive integer, got '${KEEP}'" ;;
esac
[ "$KEEP" -ge 1 ] || die "RELEASE_ASSET_KEEP_BUILDS must be >= 1, got '$KEEP'"

# The build token of an asset name: `jack-<token>-<slug>.tar.gz[.sha256|.minisig]` -> `<token>`.
# Anything else (the shared manifest, a stray file) prints nothing and is never a delete candidate.
build_token() {
  printf '%s\n' "$1" | sed -nE 's/^jack-(.+)-(linux-x64|linux-arm64|macos-arm64|macos-x64)\.tar\.gz(\.sha256|\.minisig)?$/\1/p'
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# This run's build: the build tokens of the tarballs it uploaded, read from --dist.
find "$DIST" -maxdepth 1 -type f -printf '%f\n' | LC_ALL=C sort -u > "$tmp/dist-names.txt"
: > "$tmp/current-tokens.txt"
while IFS= read -r f; do
  t="$(build_token "$f")"
  if [ -n "$t" ]; then printf '%s\n' "$t" >> "$tmp/current-tokens.txt"; fi
done < <(find "$DIST" -maxdepth 1 -type f -name 'jack-*.tar.gz' -printf '%f\n' | LC_ALL=C sort)
LC_ALL=C sort -u -o "$tmp/current-tokens.txt" "$tmp/current-tokens.txt"
[ -s "$tmp/current-tokens.txt" ] \
  || die "no \`jack-*-<slug>.tar.gz\` in $DIST — cannot tell which build is this run's, refusing to guess"

# ---------------------------------------------------------------------------------------------
# Every asset on the release, PAGINATED. gh prints one TSV line per asset across all pages.
# ---------------------------------------------------------------------------------------------
release_id="$(gh api "repos/$REPO/releases/tags/$TAG" --jq '.id')" \
  || die "could not read release '$TAG' in $REPO"

if ! gh api --paginate "repos/$REPO/releases/$release_id/assets?per_page=100" \
      --jq '.[] | [.id, .created_at, .name] | @tsv' > "$tmp/assets.tsv"; then
  die "listing the assets of release '$TAG' (id $release_id) failed"
fi

total="$(wc -l < "$tmp/assets.tsv" | tr -d ' ')"
[ "$total" -gt 0 ] || die "the listing of release '$TAG' came back empty — refusing to prune blind"
awk -F'\t' 'NF != 3 { bad++ } END { exit (bad ? 1 : 0) }' "$tmp/assets.tsv" \
  || die "the asset listing has a line that is not <id>\\t<created_at>\\t<name> — refusing to parse it"

# ---------------------------------------------------------------------------------------------
# Group the build assets by build token. Non-build assets are counted and left alone.
# ---------------------------------------------------------------------------------------------
awk -F'\t' '
  $3 ~ /^jack-.*-(linux-x64|linux-arm64|macos-arm64|macos-x64)\.tar\.gz(\.sha256|\.minisig)?$/ {
    t = $3
    sub(/\.tar\.gz(\.sha256|\.minisig)?$/, "", t)
    sub(/-(linux-x64|linux-arm64|macos-arm64|macos-x64)$/, "", t)
    sub(/^jack-/, "", t)
    print t "\t" $1 "\t" $3 "\t" $2
  }
' "$tmp/assets.tsv" > "$tmp/build-assets.tsv"
n_build_assets="$(wc -l < "$tmp/build-assets.tsv" | tr -d ' ')"
n_unclassified=$(( total - n_build_assets ))

# Newest build first: by the LATEST asset timestamp in the group, then by build token. The
# timestamp — not the version string — is the order, because a workspace version bump makes the
# version strings of two adjacent builds sort wrongly against each other.
awk -F'\t' '{ if ($4 > maxt[$1]) maxt[$1] = $4 }
  END { for (t in maxt) print t "\t" maxt[t] }' "$tmp/build-assets.tsv" \
  | LC_ALL=C sort -t$'\t' -k2,2r -k1,1r > "$tmp/groups.tsv"
mapfile -t tokens < <(cut -f1 "$tmp/groups.tsv")
[ "${#tokens[@]}" -gt 0 ] || die "no build assets on release '$TAG' — nothing recognizable to group"

# The build this run uploaded must be ON the listing. If it is not, this run and the release
# disagree (wrong tag or wrong repo) and every other conclusion here is unsound.
while IFS= read -r t; do
  grep -qxF -- "$t" <(cut -f1 "$tmp/groups.tsv") \
    || die "this run's build '$t' is not among the assets of release '$TAG' — refusing to prune a release that disagrees with $DIST"
done < "$tmp/current-tokens.txt"

# ---------------------------------------------------------------------------------------------
# What to keep: the newest KEEP builds, plus this run's build (always).
# ---------------------------------------------------------------------------------------------
: > "$tmp/keep.txt"
i=0
for t in "${tokens[@]}"; do
  if [ "$i" -lt "$KEEP" ]; then printf '%s\n' "$t" >> "$tmp/keep.txt"; fi
  i=$((i + 1))
done
cat "$tmp/current-tokens.txt" >> "$tmp/keep.txt"
LC_ALL=C sort -u -o "$tmp/keep.txt" "$tmp/keep.txt"

# What to delete: a build asset whose build is NOT kept, and whose exact name is not a file this
# run uploaded. Both conditions are required; either one alone is enough to protect an asset.
awk -F'\t' 'NR == FNR { keep[$1] = 1; next } !($1 in keep) { print $2 "\t" $3 "\t" $1 }' \
  "$tmp/keep.txt" "$tmp/build-assets.tsv" \
  | awk -F'\t' 'NR == FNR { d[$1] = 1; next } !($2 in d)' "$tmp/dist-names.txt" - \
  > "$tmp/delete.tsv"

# ---------------------------------------------------------------------------------------------
# Assertions before ANY delete. A prune that cannot prove these does nothing and exits 1.
# ---------------------------------------------------------------------------------------------
n_delete="$(wc -l < "$tmp/delete.tsv" | tr -d ' ')"
if [ "$n_delete" -gt 0 ]; then
  # 1. never the shared manifest (it belongs to no build; it is the live update path).
  if awk -F'\t' '$2 ~ /^jack-update\.json(\.minisig)?$/' "$tmp/delete.tsv" | grep -q .; then
    die "the deletion set contains a shared manifest asset — refusing"
  fi
  # 2. never an asset of the build this run uploaded.
  if awk -F'\t' '{ print $3 }' "$tmp/delete.tsv" | grep -qxFf "$tmp/current-tokens.txt" -; then
    die "the deletion set contains this run's build — refusing"
  fi
  # 3. never a name present in --dist.
  if awk -F'\t' '{ print $2 }' "$tmp/delete.tsv" | grep -qxFf "$tmp/dist-names.txt" -; then
    die "the deletion set contains a file this run uploaded — refusing"
  fi
  # 4. the kept set must still hold build assets (a prune that emptied the release is a bug).
  n_keep_assets=$(( n_build_assets - n_delete ))
  [ "$n_keep_assets" -ge 1 ] || die "the deletion would remove every build asset — refusing"
fi

echo "release-prune-assets: release '$TAG' (id $release_id) in $REPO"
echo "release-prune-assets: assets before=$total (build assets=$n_build_assets in ${#tokens[@]} build(s), other=$n_unclassified)"
echo "release-prune-assets: keeping the newest $KEEP build(s): $(head -n "$KEEP" "$tmp/groups.tsv" | cut -f1 | tr '\n' ' ')"
echo "release-prune-assets: this run's build: $(tr '\n' ' ' < "$tmp/current-tokens.txt")"
echo "release-prune-assets: deleting $n_delete asset(s)"

if [ "$DRY_RUN" = 1 ]; then
  awk -F'\t' '{ printf "release-prune-assets: would delete %s (%s)\n", $2, $3 }' "$tmp/delete.tsv"
  echo "release-prune-assets: DRY RUN — nothing deleted; assets after=$total"
  exit 0
fi

# ---------------------------------------------------------------------------------------------
# Delete, one asset id at a time. A single failure does not stop the rest (the next run retries)
# but it does make the step exit non-zero, so a partial prune is never silent.
# ---------------------------------------------------------------------------------------------
deleted=0; failed=0
while IFS=$'\t' read -r id name tok; do
  [ -n "$id" ] || continue
  if gh api --method DELETE "repos/$REPO/releases/assets/$id" >/dev/null 2>&1; then
    deleted=$((deleted + 1))
  else
    echo "release-prune-assets: FAILED to delete asset $id (build $tok, $name)" >&2
    failed=$((failed + 1))
  fi
done < "$tmp/delete.tsv"

# Read the release BACK: the count is the evidence that the prune did what it said, and the
# assets that had to survive — the shared manifest and THIS run's build — must still be there.
if ! gh api --paginate "repos/$REPO/releases/$release_id/assets?per_page=100" \
      --jq '.[].name' > "$tmp/after.txt"; then
  echo "release-prune-assets: could not re-read the release after pruning" >&2
  exit 1
fi
after="$(wc -l < "$tmp/after.txt" | tr -d ' ')"
# Names that must remain: the manifest, this run's tarballs, and every derived asset beside them
# that was present before the prune.
: > "$tmp/must-survive.txt"
printf '%s\n' jack-update.json jack-update.json.minisig >> "$tmp/must-survive.txt"
while IFS= read -r f; do
  printf '%s\n' "$f" >> "$tmp/must-survive.txt"
  printf '%s.sha256\n%s.minisig\n' "$f" "$f" >> "$tmp/must-survive.txt"
done < <(grep -E '\.tar\.gz$' "$tmp/dist-names.txt")
missing=""
while IFS= read -r required; do
  [ -n "$required" ] || continue
  grep -qxF -- "$required" "$tmp/after.txt" || missing="$missing $required"
done < <(LC_ALL=C sort -u "$tmp/must-survive.txt")

echo "release-prune-assets: deleted=$deleted failed=$failed assets before=$total after=$after"
if [ -n "$missing" ]; then
  echo "release-prune-assets: FAILED — assets that had to survive are gone:$missing" >&2
  exit 1
fi
if [ "$failed" -ne 0 ]; then
  echo "release-prune-assets: FAILED — $failed asset(s) could not be deleted; the next run will retry" >&2
  exit 1
fi
echo "release-prune-assets: OK — newest $KEEP build(s) and this run's build are intact"
