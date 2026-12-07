# Spec: launching a Jack chat pane in herdr, and Jack's agent kind

**Area:** `area::herdr` · **Issue:** #853 (note) · **Surface:** `jack herdr chat`,
`jack herdr install-kind`
**Interoperating project:** `herdr` (the pane multiplexer) and `herdr-web` (the bridge that turns a
pane into message-level chat). Jack is a client of both.

> Clean-room. Established by reading herdr's own CLI **spec table** and detection engine, and by
> **running** its binary: `agent explain --file … --agent jack` on herdr 0.8.2 returned
> `fallback_reason: "unknown_agent"` with `evaluated_rules: []` for a well-formed manifest passed to
> an unknown label — the manifest was never opened.

---

## 1. Why a chat pane needs a launcher at all

herdr-web only switches a pane to message-level chat when it finds the scheme-A stream tokens in
that pane's metadata (`pane-registration.md` §2A). Jack advertises those only when it will actually
publish frames, which it does only for a held session serving `stream-json` — which needs **both**
`--input-format stream-json` and `--output-format stream-json`.

That is two coupled flags a deployment must remember to pair, and the failure is silent and
misdirected: a pane launched with only one of them is a terminal pane, and the client that attaches
waits forever for frames on a socket the session opens but never writes.

`jack herdr chat` therefore supplies the pair itself. Everything after `--` is passed through
verbatim, so a launcher still sets its model, permission mode and session id exactly as it would on
a bare `jack` command line. An explicit `--output-format` wins over the default, so a caller who
genuinely wants a text pane gets one.

The verb does **not** register the pane. The session's own `herdr_launch::attach` does that once it
knows a stream will be served, so there is one registrar rather than two. On unix it `exec`s the
session, so signals, the exit code and the TTY belong to the session rather than to a wrapper.

## 2. Two facts that decide the agent kind

Jack cannot simply declare itself to herdr. Both of the following were measured, not assumed:

1. **herdr's `Agent` enum has no `jack`**, and its `lookup_agent` table has no arm for it, so
   `HERDR_AGENT=jack` parses to `None` and the pane is detected as nothing at all.
2. **A manifest is only loaded through that enum.** `load_manifest` begins with
   `bundled_manifest(agent)?`, so a file at `agent-detection/jack.toml` is never read. Override files
   are looked up by herdr's **own label** for an agent it already knows.

So the launcher sets `HERDR_AGENT` to `claude` — the label herdr resolves, whose screen shape Jack
shares most closely — and the bundled kind file declares `aliases = ["claude"]` and installs as
`claude.toml`. The `id` stays `jack` for the day herdr learns the name.

## 3. The agent-kind file

`crates/jack-cli/assets/herdr/agent-detection/jack.toml` is compiled into the binary and written out
by `jack herdr install-kind`, which resolves the destination from the same inputs herdr's
`config_dir()` reads (`XDG_CONFIG_HOME`, then `$HOME/.config/herdr`, then the temp dir). It refuses
an existing file unless `--force`, because the destination may already be a hand-tuned override.

Every matcher in the file fires on text Jack actually draws, and each rule names its source — the
spinner frames and verb, `esc to interrupt`, the permission dialog's question and footer, the
`❯` composer prompt. Nothing is invented; a rule whose marker cannot be pointed at in the tree does
not belong in the file.

## 4. What this does not do

It does not add `jack` to herdr's enum — only herdr can do that. Until then the pane reports under
the `claude` kind, which is why the alias exists rather than the file simply being named `jack.toml`.
