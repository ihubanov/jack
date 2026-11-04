# Provenance — agents — #460 Edit/Write refuse a generated artifact and name its regenerator

**Provenance class: `own design` (no reference source).** This is Jack's own tool behaviour: a
guard inside `jack-tools` and the rule that Jack follows when a CI job reports drift. It was
established by reading the generators in this repository and by the #441 dogfood incident, not
from any capture of another tool.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-04 | **`Edit`/`Write` refuse a path its own repository script generates, and the refusal names that script.** On the J1 lane (task #441, !1094) the conformance job reported `self-map.json DRIFTED from the tree` with the expected diff, and Jack copied those eight lines in by hand (`c0a1af0a`). Byte-identical, and no evidence: the artifact is proof of what the tree produces. The guard fires after the read-before-write precondition (so that error string stays byte-pinned) and before any bytes are written or snapshotted for `/rewind`. | repository evidence: the generators themselves — `ops/self-map-regen.sh` writes its `ART=` via `mv "$tmp" "$ART"`; `ops/provenance-build.sh` states the rollups are the deterministic concatenation of an area's fragments. Exercised by `the_self_map_is_guarded_by_its_regen_script`, `a_provenance_rollup_is_guarded_but_its_fragments_are_the_source`, `an_ordinary_file_is_never_guarded`, `the_guard_is_inert_in_a_tree_with_no_regenerator` (`crates/jack-tools/src/generated.rs`) and `a_generated_artifact_is_refused_with_its_regenerator_named` (`crates/jack-tools/src/write.rs`). **Measured in CI only** — this host never compiles. | `docs/spec/agents/generated-artifacts.md` | — |
| 2026-11-04 | **Only artifacts with a real generator are guarded; inputs and release-staged files are not.** `mcp-servers.lock` is an input the self-map generator *reads* — a missing one makes it write nothing (`ops/self-map-regen.sh:79`) — and `bundle.lock` is *staged into* a release artifact by `ops/release.sh:345`, whose presence is `install.sh`'s switch for a complete bundle. `Cargo.lock` is resolved by cargo. None has a script that regenerates it, so refusing a hand edit would leave an agent blocked with no correct way to comply. The provenance **fragments** are guarded the same way out: they are the source the rollups are built from. | the generator's own read of `mcp-servers.lock`; `ops/release.sh` §"bundle.lock: all-or-nothing" (`install -m 0644 "$ROOT/bundle.lock" "$STAGE/bundle.lock"`); `ops/provenance-build.sh` header (rows live only in fragments). | `docs/spec/agents/generated-artifacts.md` §"Deliberately NOT guarded" | — |

**Scope, stated as a limit.** The guard fires only when the named regenerator exists in the same
root as the artifact, so a Jack user editing their own repository is unaffected. It reads the path
lexically and never canonicalises, because it must answer for a file that does not exist yet.
