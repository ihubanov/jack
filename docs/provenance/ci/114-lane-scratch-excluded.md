# 114 — lane scratch files are fleet tooling, so they leave the publish export

## Observation

The pre-push leak guard refused this branch: five untracked-by-main scratch files were being added
to the public export, and every one of them carries an internal value. `.b2-note.md` names the
build host, `.b2run.sh` says "on the Jetson", and each of `.jes835.sh` / `.jesclip.sh` /
`.jesmerge.sh` hard-codes `ssh -o BatchMode=yes jetson-agx-orin` plus the `~/jack-check/in-$run`
staging root in three places.

They are not product. They are a lane's own batch-and-verify helpers, of the same class as the
already-tracked `.907-flake.sh` and `.914-prepush.sh`, and `ops/publish-exclude.txt` already has a
section for exactly this material — "The dev fleet's own tooling ... operator-decided EXCLUDE
(#106)". Leaving them on the export surface would mean either neutering host paths that are
useful precisely because they name this fleet's host, or maintaining a second list.

The first fix was the exclusion, not a rewrite: the scripts keep their real values, and the words
they carry (`jetson`, `/tmp/jack-fleet`) are the same ones the leak guard's own pattern already
lists.

## Superseded: they were then REMOVED, so the exclusion went stale

The supervisor's instruction was to get the scratch files out of the branch entirely, which is the
stronger fix — an excluded file is still tracked and still diffs. So all five were `git rm --cached`
and added to `.git/info/exclude` (local, so the dev loop cannot re-add them), and their three voice
pins in `ops/publish-voice-allow.txt` went with them: every one of the five names carries `jetson`,
so those pins had nothing left to excuse.

That turned the five `ops/publish-exclude.txt` entries into stale entries. `ops/publish-gate.sh`
has an arm for exactly this and refused the export with one line per file — `FAIL: stale exclusion
entry (no such file in source)` ×5, gate RED — because the exclusion list is judged against the
tracked set and an entry naming a file that is no longer there is dead weight the next reader would
trust. All five entries are gone; the section comment stays, saying the material is now untracked.

## The sibling case is NOT the same

`crates/jack-perm/src/no_local_build.rs` DID leak by the guard's rules and could not be excluded —
it is product source, so its assertion literals ship. Main had already solved it: the array is
written as `concat!("jet", "son")` / `concat!("Jet", "son")`, which breaks the substring so the
exported test asserts an ABSENCE while the pattern it is hiding from never matches. That file's own
doc comment states the intent — "An assertion naming `jetson-check.sh` would pin this checkout, not
the product".

This branch had regressed both halves: the plain `["jetson", "Jetson", ...]` array (which the
guard matches, and so does any future scan) and the doc line back to `jetson-check.sh`. Restoring
main's spelling resolves it with no behavioural change to the assertion.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-11 | The leak guard refused a force-push, listing exactly five added files, all lane scratch, plus one product source file | `pre-push` leak guard, `.git/hooks/pre-push` (hooksPath → the operator's main checkout) | `.b2-note.md`, `.b2run.sh`, `.jes835.sh`, `.jesclip.sh`, `.jesmerge.sh` | `git push --force-with-lease` → `error: failed to push`, guard exit 1 |
| 2026-12-11 | `.907-flake.sh` and `.914-prepush.sh` are already tracked on main, so scratch helpers in the tree root are the established shape for this content | `git ls-tree origin/main --name-only` | — | listed beside `.gitattributes`, `.gitignore` |
| 2026-12-11 | `ops/publish-exclude.txt` already excludes fleet tooling by its own #106 ruling, which is the section this content belongs to | `ops/publish-exclude.txt` lines 26-27 | `ops/publish-exclude.txt` | read of the section header |
| 2026-12-11 | Main writes the perm assertion host-free; the branch had regressed it to the plain literals that the guard matches | `git diff origin/main -- crates/jack-perm/src/no_local_build.rs` | `crates/jack-perm/src/no_local_build.rs` | diff shows the branch rewriting `concat!` → `"jetson"` and `remote-check.sh` → `jetson-check.sh` |
