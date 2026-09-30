# Jack

**Jack** is a clean-room, from-scratch reimplementation of a local-first agentic coding
CLI: a self-hosted assistant that drives **local LLM endpoints** (vLLM / OpenAI-compatible
gateways) instead of a hosted cloud API. It is written in **Rust** and ships as a single
static binary.

Jack is a **behavioral reimplementation**. It reproduces the observable behavior of the
`claude-local` fork (originally derived from Anthropic's proprietary Claude Code CLI)
*without reusing any of that source*. The reference tree is used only as a source of
**observed behavior** — captured wire traffic, CLI help text, and specs — never as code.
See [`JACK_REWRITE_PLAN.md`](JACK_REWRITE_PLAN.md) §2 and [`docs/provenance.md`](docs/provenance.md).

> **Status: bootstrap.** No code yet. The plan and the execution board come first.

## Read in this order

1. [`JACK_REWRITE_PLAN.md`](JACK_REWRITE_PLAN.md) — the plan of record: goals, clean-room
   rules, target architecture, phases M0–M8, the GitLab execution model, and the dev-team roster.
2. [`docs/provenance.md`](docs/provenance.md) — the clean-room evidence trail.
3. The GitLab **board** on this project — the live task list (milestones M0…M8 + labels).

## For the sessions building this

- Work from the GitLab board, not from chat. One issue = one owner.
- **Never read the `claude-local` source while implementing.** Implement from `docs/spec/`
  pages and `conformance/fixtures/` only.
- Work in your own git worktree; open an MR; let CI run the conformance suite.

## Launch the team — one session per herdr pane

Open five panes and run one line in each, **Architect first**:

```bash
./run-jack-session.sh jack-architect
./run-jack-session.sh jack-spec      # → /next claims M0 issues #1…#13
./run-jack-session.sh jack-core
./run-jack-session.sh jack-tools
./run-jack-session.sh jack-tui
```

Each session comes up named (shown in `/peers` and `/resume`), with the `jack-dev` plugin
loaded and the clean-room guard active. Fire `jack-mcp` / `jack-qa` / `jack-crown` later, at
M2 / M5 / M6. (No tmux required — any pane/terminal works.)

## License

TBD — intended dual **MIT / Apache-2.0**. Pending the plan's open decision §9.2.
