# Jack

Most coding agents forget everything the second you close the terminal. Jack doesn't.

It runs on whatever model you point it at... your own vLLM box, a gateway you control,
anything OpenAI-compatible. No hosted API key. One static binary, written in Rust.

What it does that the others don't:

- **Tiny requests. No /compact. Ever.** Jack doesn't resend your whole history every turn.
  It sends what the turn needs, orders of magnitude less context per request, and folds the
  rest on the wire instead of throwing it away. Sessions with thousands of messages just keep going.
- **It remembers.** Every session feeds a memory layer ([SAGE](https://github.com/l33tdawg/sage)).
  Open the project tomorrow and Jack already knows what you tried, what broke and what worked.
- **Hunch.** The quick calls (which search result, which memory matters, is this goal actually
  met) get made by Hunch, off the main loop, so the model spends its tokens on the work.
- **Squire built in.** Drives a real browser or an Android device (Playwright + Appium) out of
  the box. It can even co-drive the browser you're looking at.
- **Done means done.** Jack checks its own work before it says it's finished: the tests, the CI
  run, the thing you actually asked for.
- **A second pair of eyes.** A background companion watches the session and steps in when the
  main loop drifts or starts going in circles.
- **Moves in with your setup.** `jack takeover` pulls in the agents, skills and hooks you already
  have from other CLIs.
- **Your terminal, with attitude.** Dense, fast, colour-coded... built by someone who never really
  left the command line. Open it once and you'll get it.

Install: [Linux](docs/install.md) · [macOS](docs/install-macos.md) · [Windows](docs/install-windows.md) ·
[the settings we actually run with](docs/recommended-settings.md)

Status: works on my machine. Unusually, it also works on yours.

## Quick start

Grab the release for your platform and follow the guide:
[Linux](docs/install.md), [macOS](docs/install-macos.md), [Windows (WSL2)](docs/install-windows.md).
Then point it at a model in `~/.config/jack/env`. [recommended-settings.md](docs/recommended-settings.md)
has the full setup we run with every day.

Jack only works in folders you've trusted. Do it once per project:

```bash
cd your-project
jack --trust-workspace
jack
```

That's a real decision about the folder (Jack can read, edit and run things in it), so don't
put it in a shell profile.

### Quiet mode

`jack --quiet` gives every tool call, thought and notice one row, and keeps your messages and Jack's
answers in full. `ctrl+o` expands or collapses a row, `ctrl+f` shows the whole transcript, and
`/quiet` switches the mode mid-session. To make it the default, put this in your settings:

```json
{ "ui": { "quiet": true } }
```

## Build from source

```bash
cargo build --workspace
cargo test  --workspace --all-features
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

Use `--all-features` when you test. Without it most of the CLI's integration tests compile
to nothing and the run still says green. The heavier features (`live-transport`, `tui`,
`linux-sandbox`, `webfetch`, `grep-tool`) are off in a default build.

Minimum Rust is 1.86, checked in CI for every feature set.

## Sandbox

Off by default. On Linux, `JACK_SANDBOX=1` runs every shell command the agent starts inside
namespaces, Landlock and seccomp, with no network. If the kernel blocks namespaces, Landlock
and seccomp still apply. On macOS, Windows, or a build without the sandbox, asking for it
refuses to run the command instead of quietly running it unconfined.

## Docs

- [docs/AGENTIC_HARNESS_SPEC.md](docs/AGENTIC_HARNESS_SPEC.md): how the harness is designed
- [CONTRIBUTING.md](CONTRIBUTING.md): read this before you open a PR

## Contributing

PRs welcome. The author has spent months talking mostly to AI agents, so a pull request from an
actual human would make his week. Inbound = outbound under the project licence, DCO sign-off, no CLA.
Details in [CONTRIBUTING.md](CONTRIBUTING.md).

Thanks to [@grudev](https://github.com/grudev) for the plugin-root inspection, `plugin validate`,
`plugin.json` MCP and skill-completion fixes.

## License

See [LICENSE](LICENSE) and [NOTICE](NOTICE).
