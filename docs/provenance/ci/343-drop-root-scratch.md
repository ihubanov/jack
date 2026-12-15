# #343 — the two tracked root scratch helpers are removed

**Area:** `area::ci` · **Issue:** #343
**Supersedes the shape recorded in:** #114 (same area)

## The observation

The pre-push hook now carries a scratch guard: it refuses any push that **adds** a root-level dot
file or a `.tmp-*` path (`.git/hooks/pre-push:88-95`, tested with

    git diff --name-only --diff-filter=A <base> <lsha> | grep -E '^\.[^/]+$|(^|/)\.tmp-'

and exempting `.gitignore`, `.gitattributes`, `.editorconfig`, `.rustfmt.toml`, `.clippy.toml`).
The message is "Keep scratch untracked (`.tmp-*` is gitignored)".

Two root helpers are still tracked from before that rule: `.907-flake.sh` and `.914-prepush.sh`
(both committed 2026-12-10). They are lane scratch — batch and pre-push helpers for one lane —
and they are in the public export, which is exactly what the guard is now built to stop. They
are also the shape #114 recorded approvingly as "the established shape for this content", so
leaving them means the tree advertises a convention the guard refuses.

Both are `git rm`-ed; nothing references them at runtime.

## What makes this a removal rather than an exclusion

An excluded file is still tracked and still diffs. #114 already established that for this class
the correct home is the untracked surface, so the two remaining tracked members follow the rest
of the lane scratch off it. With both gone, the only mention of either path left in the tree is
the `#114` provenance row that describes them, which is a dated observation and correctly stays.

`ops/publish-exclude.txt:28` said the scratch helpers are the `.<tag>*.sh` kind "beside the
tracked `.907-`/`.914-`". That sentence went stale with the removal, so it now names `.tmp-*` and
says why: the guard refuses root dot-file scratch.

## Verification

- `git rm .907-flake.sh .914-prepush.sh` → `git status --short` shows both as `D` (staged).
- `grep -rln '907-flake\|914-prepush'` over the tree returns only
  `docs/provenance/ci/114-lane-scratch-excluded.md`, i.e. no code or config still points at them.
- The guard rule itself was read out of the hook, not assumed: the `grep -E '^\.[^/]+$|(^|/)\.tmp-'`
  filter at `:93` and the exemption list beside it.

## Not established

- No CI job was run for this change locally; it deletes two tracked shell files and edits one
  comment and one doc, so the pipeline's own verdict is the only check that matters here.
- Whether any operator has a local alias or habit pointing at either filename was not surveyed —
  only tracked references were.
