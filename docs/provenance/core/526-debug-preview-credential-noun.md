# Provenance — core — #526 the `--debug` preview and the credential-NOUN redactor scrub every prefixed noun in both `=` and `:` forms

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

The #497 prompt-preview path (`input_preview` in `crates/jack-cli/src/interactive.rs`) wrote
credential shapes to the `--debug` file because it screened through `redact_secrets` — the
model-surface redactor — instead of `redact_for_log`, the `--debug`-sink redactor. Two shapes
leaked through that route:

| Date | Behaviour | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **Fixed: the `--debug` preview now screens through `redact_for_log`, and the credential-NOUN rule masks a PREFIXED noun in the `:` mapping form.** `input_preview` calls `redact_for_log` (was `redact_secrets`), so `DbPassword=hunter2` and `my_api_key=abc123` no longer reach the log. `scrub_credential_assignments` walks `:` as well as `=`, and for `:` accepts only a PREFIXED noun (`DB_PASSWORD: hunter2`, `my_api_key: x`) — a bare noun followed by prose (`password: see the vault`) stays untouched, and `redact_secrets` still owns the bare line-start mapping form. RED on the pre-fix tree: `test redact::tests::a_prefixed_mapping_assignment_never_logs_its_value ... FAILED`, `hunter2 leaked in "DB_PASSWORD: hunter2"` (rc=101, Jetson). GREEN after the fix: `test result: ok. 8 passed; 0 failed` for the touched `redact::tests` set. `the_input_preview_is_capped_and_never_leaks_a_secret` now carries the three exact #526 strings (`DbPassword=hunter2`, `my_api_key=abc123`, `DB_PASSWORD: hunter2`) and its jack-cli leg is run with `--features tui` (the `interactive` module is `#[cfg(feature = "tui")]`; without it the leg filters 781 tests out and proves nothing). | Jetson `cargo test -p jack-core --lib` on the copied tree: RED leg (both fixes reverted, tests kept) panicked at `crates/jack-core/src/redact.rs:1580:13`; GREEN leg passed 8 touched + 3 new tests. The jack-cli leg is `cargo test -p jack-cli --bins --features tui` — see the table row below for its verdict. | `docs/spec/core/token-redaction.md` §4 | — |
| 2026-12-18 | **Declared limit (unchanged): the redactors mask a credential NOUN, not a secret carrying no recognizable shape.** `scrub_credential_assignments` over-masks on the `=` form (any word ending in `key`/`token`/`secret`/`password`/`passwd`) and is narrower on the `:` form (prefixed noun only); `input_preview` still masks a bare hostname with no dot (`mybox`) and still caps the preview at `INPUT_PREVIEW_CAP` = 60 chars while `chars=` carries the true length. | Reading the doc comment on `input_preview` and `scrub_credential_assignments`; the cap and prose assertions in `the_input_preview_is_capped_and_never_leaks_a_secret` | `docs/spec/core/token-redaction.md` §4 | — |
