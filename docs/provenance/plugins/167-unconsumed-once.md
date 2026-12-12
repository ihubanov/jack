Capture for issue #167, plugin half: the `carries X` warning repeated on every start. Observed
against Jack's own plugin surface; no reference source was read.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **The warning printed on EVERY start**, for as long as the plugin kept shipping the ignored entry — five such lines, every launch, for a fact that had not changed. It is a message for the plugin's author, delivered to an operator who cannot act on it. | `report_unconsumed` wrote one `eprintln!` per ignored top-level entry, gated by nothing but the entry's presence | `docs/spec/plugins/plugin-payload-kinds.md` | — |
| 2026-12-12 | **One ignored top-level entry yields ONE line, naming the entry, not the files inside it.** `bin/tool` alone produces a single line naming `…/bin`. | ran the reporter against a root holding only `bin/tool`; the first assertion of three lines was wrong and the observed count was one | `docs/spec/plugins/plugin-payload-kinds.md` | — |

**Jack side (#167, plugin half).**

| Date | Behavior | Established by (Jack implementation) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **Said once per `plugin@version` and not again until that version changes**, recorded in `<config-home>/plugin-unconsumed-shown.json`; a version bump re-opens it because the packaging may have changed with it. Every line is written to the debug log regardless, so `--debug` still shows a spent notice and a fresh entry under an already-notified version stays silent. A start with nothing wrong now says nothing; `--dump-skills`' `unconsumed` list still enumerates every entry on demand. | `plugin_cmd::tests::an_ignored_entry_is_said_once_per_version_and_not_again` (through the real ledger), `plugin_cmd::tests::a_fully_consumed_root_warns_about_nothing` | `docs/spec/plugins/plugin-payload-kinds.md` | — |
| 2026-12-12 | **Declared non-coverage.** A malformed or unwritable ledger reads as "nothing said yet", so the cost of a lost ledger is one repeated warning, never a failed start. There is no pruning of keys for plugins since uninstalled. | Scope decision in the #167 implementation MR | `docs/spec/plugins/plugin-payload-kinds.md` | — |
