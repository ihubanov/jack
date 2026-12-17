# Provenance — cli-tests — `!` review turn escapes its tag delimiters (#486)

#354's review turn embeds the command and both captured streams inside `bash-input` / `bash-stdout`
/ `bash-stderr` blocks of a normal user-role turn. Security's post-merge review (#486, high) found
the embedded bytes were placed in the prompt verbatim: a `!curl <url>` or `!cat <file>` could print
a literal `</bash-stdout>`, close the block early, and let the rest of the output pose as prompt
text outside the tag.

`neutralise_tag_delimiters` (`crates/jack-cli/src/interactive.rs`) now escapes `<` and `>` as
`&lt;` / `&gt;` on the command and both bounded streams before `bang_review_prompt` wraps them, so
every delimiter is inert while the bytes stay readable to the model. Part 1 only; part 2 (an
untrusted origin for the shell output via the #469 machinery) lands after #469 merges.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **A delimiter printed by the command no longer closes its block.** `bang_review_prompt_neutralises_a_tag_delimiter_printed_by_the_command` drives stdout carrying `</bash-stdout>` and stderr carrying `</bash-stderr>`, and asserts exactly ONE real closer per block plus the escaped text still inside it; it also drives a command line carrying `</bash-input>`. Re-measured on the rebased branch commit that is pushed (`20cbeb766813c676756c3162a981b177e713cb93`). | Jetson (`jetson-agx-orin`), `~/Documents/tmp/one-at-a-time cargo +1.86.0 test -p jack-cli --features tui --bin jack -- interactive::tests::bang_review` → at `e4647932517d05cf81b7f51f12ce426d06c614f9` (`~/Documents/tmp/486-src`): `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 1169 filtered out`, `FIX_RC:0`; and at the rebased `20cbeb766` (`~/Documents/tmp/486-src2`): `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 1169 filtered out`, `GREEN_RC:0`. **The same test is RED on the unfixed code:** a tree of the real `origin/main` (`e07d1870a`) with only the new test inserted (`~/Documents/tmp/486-red2`, `neutralise_tag_delimiters` 0 occurrences) fails at `interactive.rs:10252`, `assertion left == right failed: an output-carried closer must not add a second closing tag` → `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1173 filtered out`, `RED_RC:101`. | `docs/spec/core/` §9.2 (T-42) | `crates/jack-cli/src/interactive.rs` |
| 2026-12-18 | **An invalid red arm is not evidence.** The first red tree was archived from the Jetson mirror's own `main` ref, which was stale at `c614e73eb` (#201-era); `main` plus the full new `interactive.rs` failed to COMPILE with 83 errors (`could not find watches_record`, `watch_restore`, `log_step`, ...). That is a tree mismatch, not a test result, and was discarded for the real-main arm above. | Read of `~/Documents/tmp/486-proof.log` lines 64-741 (`error[E0433]`/`E0599`/`E0063`, `could not compile jack-cli (bin "jack" test) due to 83 previous errors`, `RED_RC:101`). | — | — |
