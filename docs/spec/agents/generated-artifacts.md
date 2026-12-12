# Spec: generated artifacts — Edit/Write refusal

**Area:** `area::agents` · **Issue:** #460 · **Status:** ruling
**Established by:** repository evidence (the generators themselves), not reference observation

## The defect

A conformance job reported `self-map.json DRIFTED from the tree` and printed the expected diff.
Jack copied those eight lines into `crates/jack-cli/src/generated/self-map.json` by hand and
committed it (`c0a1af0a`). The bytes were correct; the evidence was not. The artifact is proof of
what the tree produces, and a hand-transcribed copy proves only that Jack can copy.

## The rule

`Edit` and `Write` **refuse** a path that its own repository script generates, and the refusal
names the regenerator. Jack then runs that script — on the Jetson, or from the CI job's artifact,
never a laptop build (#412) — and commits the output. If it cannot run the script, it **stops and
asks**. Hand-applying an expected diff is forbidden even when it is byte-identical.

## Which paths are guarded

Only artifacts with a real generator. Each row was checked against the script that produces it.

| Path | Regenerator | Evidence |
|---|---|---|
| `crates/jack-cli/src/generated/self-map.json` | `ops/self-map-regen.sh` | the script's `ART=` and its `mv "$tmp" "$ART"` write |
| `docs/provenance/<area>.md` (rollups) | `ops/provenance-build.sh` | header: rollups are "the deterministic concatenation of that area's fragments" |

### Deliberately NOT guarded

- `docs/provenance/<area>/<issue>-<slug>.md` — **fragments are the source**. They are the one
  place a provenance row is written by hand; guarding them would break the workflow the rollup
  exists to serve.
- `docs/provenance.md` — a hand-written index (`ops/provenance-build.sh`, header).
- `mcp-servers.lock` — an **input** the self-map generator *reads*; a missing one makes the
  generator write nothing (`ops/self-map-regen.sh:79`). There is no script that regenerates it.
- `bundle.lock` — *staged into* a release artifact by `ops/release.sh:345`; its presence is
  `install.sh`'s switch for a complete bundle. Nothing generates it from the tree.
- `Cargo.lock` — resolved by cargo, not by a repository script.

Guarding the last three would leave an agent refused with no correct way to comply, which is a
worse defect than the one this fixes.

## Scope and failure modes

The guard fires only when the named regenerator **exists in the same root** as the artifact.
A Jack user editing their own repository is therefore unaffected — this is a Jack-repository
rule, not a filesystem policy. It is checked *after* the read-before-write precondition
(`docs/spec/tools/edit-write.md` §1) so that §1's byte-pinned strings are untouched, and *before*
any bytes are written or snapshotted for `/rewind`.

Not a permission decision: whether a call may run stays with `jack-perm`. This is the tool
refusing an operation that cannot produce the evidence it claims.

## Regenerate-on-merge driver (#123)

Refusing the hand edit does not help a **merge**: git has already written conflict markers into
the artifact before any agent looks at it, and resolving them by hand is the very transcription
§"The rule" forbids. Every branch that changes a registration rewrites `self-map.json`, so two
such branches always conflict on it, and a textual merge is both a conflict *and* a wrong
answer.

That one file therefore has a git merge driver, `ops/merge-regen.sh`, declared in
`.gitattributes` as `crates/jack-cli/src/generated/self-map.json merge=jack-regen`. It throws the
three versions away and runs the regenerator against the **merged tree**; the artifact is again
the script's output, so the rule above holds unchanged — only the *runner* changed.

It cannot be gitignored like the provenance rollups: `crates/jack-cli/src/self_map_tool.rs`
embeds it with `include_str!`, so a checkout without the file does not compile.

**One-time setup per clone.** `merge=jack-regen` alone resolves nothing — git needs the command
registered:

    git config merge.jack-regen.driver 'ops/merge-regen.sh %O %A %B %L %P'

**The server-side merge button ignores it.** GitHub merges with its own machinery and never runs a
custom driver, so a conflict reported by the button is still resolved the manual-regenerate way:
in a checkout of the branch run `JACK_BIN=<--workspace --all-features build> ops/self-map-regen.sh
--write`, commit, and let CI run. That is the same recipe a failed driver run leaves you with.

The driver **fails rather than guesses**: no binary, a failed generator, an empty result or a
non-JSON result all leave conflict markers and a non-zero exit, so the merge stops. `JACK_BIN`
must name a `--workspace --all-features` build — a default-features binary emits a different
`tools` section and would look like drift to the very `--check` gate the artifact must pass. No
laptop build (#412): the binary comes from the Jetson or from CI.

## Verification

- `crates/jack-tools/src/generated.rs` unit tests: the self-map is guarded; a rollup is guarded
  while its fragment and the index are not; an ordinary file is never guarded; the guard is inert
  in a tree with no regenerator.
- `crates/jack-tools/src/write.rs` — `a_generated_artifact_is_refused_with_its_regenerator_named`
  drives the real `Write::call` against a temp tree and asserts the artifact is left untouched.
