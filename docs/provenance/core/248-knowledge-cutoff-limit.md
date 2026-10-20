# Provenance — core — #248 the §2.11 knowledge-cutoff sentence is unreachable

**Provenance class: `observed` (of Jack's own binary) over an `operator-specified` section (§2.11 is
the operator's document).** This fragment records a *divergence* between the §2.11 fence and the
shipped binary, filed as #248 — it declares the current limit, it does not fix it.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **The §2.11 `{{MODEL_INFO}}` knowledge-cutoff sentence is never emitted by the shipped binary.** The document's `{{MODEL_INFO}}` line is "You are powered by the model named `<name>`. The exact model ID is `<id>`." + a knowledge-cutoff clause. The renderer (`environment`, `crates/jack-core/src/prompt.rs:574`) writes the model-identity clauses whenever `f.model` is non-empty, but appends `" Your knowledge cutoff is {}."` **only when `f.knowledge_cutoff` is non-empty** (`prompt.rs:587–592`). No production path ever populates that fact: `build_facts` sets `knowledge_cutoff: String::new()` unconditionally (`crates/jack-cli/src/session_facts.rs:183`), and the only non-empty values live in test fixtures — `prompt.rs:648` and `subagents.rs:263` (inside `#[cfg(test)]`). Net: for every model, the cutoff sentence is dropped, and the renderer's own assertion of the full sentence (`prompt.rs:856`) is unreachable from the binary. | `environment` in `crates/jack-core/src/prompt.rs:574–593`; `build_facts` in `crates/jack-cli/src/session_facts.rs:183`; `jack --dump-system-prompt` emits `# Environment` with the model-identity line and **no** cutoff sentence (witnessed for P-13, #230 note). | `docs/HARNESS_AGENT_PROMPTS.md` §2.11 | none — §2.11 is `operator-specified`; there is no reference capture to cite |

**Open — remedy not ruled.** This row records the observed limit only. Two options remain open on
#248 and this row attributes **no ruling** to either: **(a)** supply a source (a model→cutoff table
or a config knob) so the existing renderer emits the sentence, or **(b)** state the omission as a
persistent Jack limit and keep the line absent. Manufacturing a cutoff date would be a fabricated
fact, so (b) is the conservative default until the choice is ruled.
