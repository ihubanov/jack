# Provenance — perm / wait-convert turns a heredoc that only WRITES a poll script into a watcher (#479)

**Jack's own design, not a reference observation.** The observation is the fleet's own session
transcripts and monitor logs; the fix has no reference counterpart.

## The observation

Live on 0.2.4060, kai-online-dev (pid 3483841, session `11af81b2`), 2026-12-17 05:10:06Z, transcript
line 90757. The Bash call was

```
cat > /tmp/watch-mr269.sh <<'EOF'
… while/sleep poll loop …
EOF
chmod +x /tmp/watch-mr269.sh && echo written
```

which only **writes** a file and exits at once. The tool_result carried BOTH:

- `builtin-redirect-guard: sleep-poll loops in a foreground Bash call are blind to unexpected
  failures and block the turn (#778) …`
- `wait-convert: this wait did not need the turn. It is now watched as \`watch-1\` (on \`cat\`), the
  turn ended, and the session is woken with the result only when it finishes or fails.`

`/tmp/watch-mr269.sh` existed (1019 bytes) and `watch-1.log` held exactly `written\n` — the command
had finished. The session then sat idle from 05:10Z to 06:22Z, when a peer message woke it
(transcript lines 90759, 90770).

## Where it went wrong, from the code

`Convertibility::for_command` (`crates/jack-core/src/poll_nudge.rs:153`) asks
`jack_perm::refused_rule(command)`. In `crates/jack-perm/src/builtin_redirect.rs`:

- `judge` built its view with `without_quoted(command)` — which blanks `'…'`/`"…"` spans only —
  and passed that to `is_sleep_poll_loop`.
- The heredoc-aware view already existed: `code_only` blanks quoted spans **and heredoc bodies**
  whose opener does not `feeds_an_executor`, and it was used by `longest_sleep_seconds` /
  `holds_the_turn` (the bare-sleep rule) only. The poll rule never saw it, so the `while … do …
  sleep 45 … glab …` loop written into the heredoc body counted as a live wait.

A second, already-fixed defect was in the write-up: the wake never arrived because the minted watch
id was the bare `watch-1`, which the session's durable `.reports.consumed` sidecar already held
from an earlier process (`~/.jack/projects/…/11af81b2-….reports.consumed:1`), so
`NotificationChannel::notify` (`crates/jack-core/src/agent.rs:1451`) dropped the terminal report.
That is #454, fixed on main by `ee2199384` (ids are `watch-<pid>-<n>`) and pinned by
`crates/jack-core/tests/454_watch_id_drop.rs`; the live `watch-1` here predates it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | **A poll loop written into a heredoc is data, not a wait.** `judge` now builds its view with `code_only(command)` — the same heredoc-aware view the bare-sleep rule already used — so `cat > f <<'EOF' … while … sleep 45 … EOF` is not `SleepPoll` and wait-convert never turns a script write into a watcher. `code_only` blanks a body only when its opener does **not** `feeds_an_executor`, so `bash <<'EOF'`, `sh <<EOF`, `cat <<'EOF' \| bash`, `sudo bash <<'EOF'`, `ssh host <<'EOF'` and `. <<'EOF'` keep their loop and stay refused. `without_quoted` is gone: it was the only quote-only view left and the two must not drift. | The live 05:10:06Z call in session `11af81b2` (transcript line 90757: guard refusal plus `watched as watch-1 (on cat)`), and `~/.jack/monitor/11af81b2-…/watch-1.log` holding only `written\n`; `judge` / `code_only` / `feeds_an_executor` in `crates/jack-perm/src/builtin_redirect.rs` | `docs/spec/perm/permission-model.md` §3.3 | `a_poll_loop_written_into_a_heredoc_is_not_a_wait` in `crates/jack-perm/src/builtin_redirect.rs` |

**Watches minted by the second defect's process were `watch-1`** — the pre-#454 bare id. The
`(on cd)`/`(on cat)` text in the conversion note is `phrased_from` (`crates/jack-core/src/poll_nudge.rs`),
the first word of the command, not the armed target.

**Not claimed.** The guard is still a syntactic view, not a shell parser. A heredoc body fed to a
program through a pipeline stage this crate does not model, or an `eval "$(cat f)"` reading a file
written earlier, is out of scope and unchanged.
