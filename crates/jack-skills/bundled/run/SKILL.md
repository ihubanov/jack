---
name: run
description: Launch the project's app, CLI, server or TUI and prove a change works for real — detect the project type, start it the project's own way, exercise the change, capture the evidence, then stop it.
---

# Run — start the thing and look at it

`/run` launches the project and exercises the change against a real process. A review reads code; a
verification runs commands; **this starts the product** and reports what it did. The output is
evidence — the actual stdout, exit code, HTTP response or screenshot — not "looks fine".

## Detect the project type first

Never guess a launch command. Read the project for what it is, in this order:

| Signal | Type | Launch shape |
|---|---|---|
| `package.json` `bin`, `Cargo.toml` `[[bin]]`, a `main` package with an entry point | CLI | run the binary with `--help`, then the real arguments |
| a `serve`/`dev`/`start` script, a framework config (`next.config`, `vite.config`, `manage.py`) | server/web | start it, wait for the listen line, then hit it |
| a TUI entry (ratatui, curses, a `tui` feature) | TUI | start it under a pty, drive keys, capture the frame |
| `[package]` with `[lib]` only | library | no launch — fall back to the examples/tests that call the changed API |
| a `Makefile`, `justfile`, `Taskfile` | whatever its targets say | the project's own target |

A **project skill** beats every row above: if one of the project's own skills says how to run it,
follow that instead.

## Launch the project's way

Use the command the project ships, not a reconstruction of it. If the project has a `dev` script,
that script *is* the launch command — the flags it already carries are there because the author
needs them.

For a server, **wait for the port to answer** before exercising it; a sleep is a guess. Poll with a
short timeout and fail loudly if it never listens. For a TUI, drive it through the same pty helper
the project's own tests use, so the frame you capture is the frame a user gets.

## Exercise the change, then stop it

Run the **specific** path the change touches, not a generic smoke:

- CLI — the subcommand and the arguments the change is about, including the failure case
- server — the endpoint and payload that reach the new code
- TUI — the keystrokes that get to the changed screen
- web — the interaction, plus a **screenshot** when a browser tool is configured

Capture stdout, stderr, the exit code, the response, or the frame. A run with no captured evidence
did not happen. **Then stop the process** — kill only the children this run started (not a
`pkill` by name), and say the pid you stopped. A server left listening is a broken next run.

## No local builds

Honour the project's build policy. When the host rule is "builds and tests go to remote CI", the
local run is a **remote** run: drive it in the CI target or on the remote host, and say plainly that
it could not be run locally instead of quietly starting a local build. A local `cargo run` is a
build — it counts.

## When not to use it

Not for a full suite — that is CI's job (see `/ci-watch`), and not for a code read (that is
`/review`). Use `/run` for one question only: **does the changed path actually work when it runs**.
