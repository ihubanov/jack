# Evidence — session kill/resume durability (issue #65 / #69 gate)

**Date:** 2026-10-04 · **Branch:** `jack-core/65-session-store` · **Binary:** `jack` built with
`--features live-transport` · **Gateway:** `ANTHROPIC_BASE_URL` (local vLLM), model
`nvidia/DeepSeek-V4.1-Flash-NVFP4` · **Config home:** controlled `CLAUDE_CONFIG_DIR`.

This is the durable raw evidence for the #69 gate: **a real turn writes its transcript to
disk, the process is `SIGKILL`ed, the session is resumed by id, and the model continues with
prior context intact.** The observation is a live run against the real gateway — not a unit
test over a synthetic transcript.

Reproduce with [`65-kill-resume.sh`](./65-kill-resume.sh). The raw transcript of the observed
run is committed at [`65-kill-resume.transcript.jsonl`](./65-kill-resume.transcript.jsonl)
(13 records, session `03d7b54f-2874-4595-ae9a-4eed0bcbdc96`).

## Commands and observed output

### Turn 1 — new session, establish the code word

```console
$ jack -p "Remember this code word: PLINTH-7731. Reply with exactly: stored." \
       --session-id 03d7b54f-2874-4595-ae9a-4eed0bcbdc96 --output-format json
exit=0
{"messages":[{"content":[{"Text":{"text":"Remember this code word: PLINTH-7731. Reply with exactly: stored."}}],"role":"user"},{"content":[{"Text":{"text":"stored."}}],"role":"assistant"}],"num_turns":1,"outcome":"EndTurn","session_id":"03d7b54f-2874-4595-ae9a-4eed0bcbdc96","subtype":"success","type":"result"}
```

Transcript written and `fsync`ed before the process returned — 5 records:
`queue-operation, queue-operation, user, assistant, last-prompt`.

### Turn 2 — resume, then `kill -9` mid-turn

```console
$ jack -p "Also remember a second code word: BANANA-42. Reply with exactly: noted." \
       --resume 03d7b54f-2874-4595-ae9a-4eed0bcbdc96 --output-format json &   # background
$ # poll until the turn-2 user record hits disk, then:
$ kill -9 $PID
user records on disk before kill: 2
SIGKILL sent (wait status 137)
turn2 stdout bytes: 0          # killed before it could print a result
```

After the kill the transcript is left at 8 records — turn 1's five plus the turn-2
`queue-operation, queue-operation, user` that were written before the model call. Nothing
already written was lost (each record is `write`+`flush`+`sync_data` before it returns).

### Turn 3 — resume by id after the kill

```console
$ jack -p "What code word did I ask you to remember first? Reply with only the code word." \
       --resume 03d7b54f-2874-4595-ae9a-4eed0bcbdc96 --output-format json
exit=0
{"messages":[{"content":[{"Text":{"text":"Remember this code word: PLINTH-7731. Reply with exactly: stored."}}],"role":"user"},{"content":[{"Text":{"text":"stored."}}],"role":"assistant"},{"content":[{"Text":{"text":"Also remember a second code word: BANANA-42. Reply with exactly: noted."}}],"role":"user"},{"content":[{"Text":{"text":"What code word did I ask you to remember first? Reply with only the code word."}}],"role":"user"},{"content":[{"Text":{"text":"PLINTH-7731"}}],"role":"assistant"}],"num_turns":1,"outcome":"EndTurn","session_id":"03d7b54f-2874-4595-ae9a-4eed0bcbdc96","subtype":"success","type":"result"}
```

The model replied **`PLINTH-7731`** — the fact established in turn 1, two process lifetimes
earlier, with turn 1's records loaded back from disk after the SIGKILL. `num_turns: 1` is the
new turn; the first four messages are the reconstructed history from the transcript.

## Reference cross-check

The same controlled scenario run against the reference entrypoint (pinned commit `77c0428`)
behaved identically: turn 1 established `QUARTZ-99`; a resumed turn was `kill -9`ed; a third
`--resume` returned `QUARTZ-99`. Logged in
[`docs/provenance/session.md`](../provenance/session.md).

## Where this is enforced in code

`jack_core::session::Session::write_line` writes one JSONL record, flushes it, and calls
`File::sync_data` **before returning**; `Agent::run`'s messages are appended record-by-record
after the turn, so no buffered state is left to a graceful exit. See
`crates/jack-core/src/session.rs` and `crates/jack-cli/src/turn.rs`.
