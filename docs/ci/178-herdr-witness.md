# #178 — herdr round-trip witness (real herdr 0.8.2)

Status: **witness ACCEPTED** by jack-architect on 2026-10-23. This MR lands the evidence record only — no code changes.

## Witness row

| item | observed |
|---|---|
| pane ownership | herdr-created pane `wB:pC` (herdr 0.8.2); `herdr pane read wB:pC` scrollback shows the script invocation; env captured inside the pane (`HERDR_PANE_ID`, `HERDR_BIN_PATH`) was written by herdr — no `--env` passed |
| refresh pairs | **3/3** `pane get` → `report-metadata`, offsets `+0.070 s`, `+45.118 s`, `+90.137 s` |
| window | W = **110.166 s**; expectation printed before the run: `expected_pairs_A=3` (`1 + floor(W/45)`; the synchronous advertise is pair 1). The 4th pair's earliest instant is T0+135 s, so **24.8 s of margin** — report the margin, not just the count. |
| counter | `strace -f -e trace=execve` on the artifact's own execs — explicitly **not** a herdr-server counter; herdr logs no line on a successful `pane get` |
| process identity | `listener_pid=495576 == jack_pid=495576` (`ss -xlpn`), corroborated by the socket path and the `execve` pid — a path-embedded pid is corroboration, never the proof |
| socket | `/run/user/1000/jack-herdr-495576.sock`; shape asserted `mode=600 type=socket`, owned by the artifact's process |
| teardown | **post-exit the socket is ABSENT — the absence is the PASS** (`Drop` removes it) |

## Artifact / job provenance

- Job **83623**, pipeline **6149**, ref `main`, sha **`c00c56ab`**, class `build`, `allow_failure=false`, status `success`, finished **`2026-10-23T20:24:50.270Z`**.
- The artifact name carries the same main sha (`dist/jack-v0.2.0-g…-linux-x64.tar.gz`). The tarball's sha256 equals the `.sha256` shipped beside it inside the same job's `artifacts.zip`, and the inner `jack` binary's sha256 (`07eaec73…`, prefix as recorded) equals the binary that was executed.
- **Pre-cancel, and that is why the row stands:** pipeline 6149 terminated `canceled` at `2026-10-23T20:33:43.648Z` (superseded by p6157 @ `2b1a41f0`), nine minutes after the build job finished. The hash chain — not the pipeline's final status — makes the row admissible.

## Scripts

- `docs/ci/178-herdr-witness-run.sh` — the run script (it embeds its own socket-stat sampler for the whole window).
- The companion live sampler for `pane get`/report counts was **not preserved**: no separate sampler script could be identified with confidence in `/tmp/jack-fleet/`.

## Notes

- `revision` semantics, stated once and not as a sequence: **`revision` increments ONLY when the reported token set actually changes; an identical repeat does not increment, and `pane get` never increments. It is a state-change counter, never an invocation counter.**
- `crates/jack-cli/src/main.rs` and `crates/jack-cli/src/herdr_launch.rs` are identical blobs at `c00c56ab` and `2b1a41f0` (blob ids `e331b267…` and `3230817c…` at both revs); only `crates/jack-sage/src/wire.rs` differs — the witness therefore applies to main as it stands.
- Code cites at main head `2b1a41f0` (byte-identical at `2c88d4f5`): `crates/jack-cli/src/herdr_launch.rs:144` `match registrar.refresh_once()`, with `:142-143` the comment stating that a refusal is detected *before the session starts* — that comment is the stated purpose of the synchronous refresh; `:150` `sleep(Duration::from_secs(DEFAULT_REFRESH_SECS))`; `:249` `assert!(sock.exists(), …)`; `:250` `drop(ad)`; `:251-254` the post-exit absence assert. `crates/jack-herdr/src/registration.rs:61` TTL `120_000`, `:67` REFRESH `45`.
