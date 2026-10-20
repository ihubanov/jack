# claude-local inventory: agents, hooks, skills, tasks — what Jack needs

**Status: RULED 2026-10-13.** The four open questions are answered in `docs/operator-decisions.md`; a fifth requirement (herdr-web feature parity) was added by the same ruling. The operator asked for the complete list in order to
decide. The recommendations below were the supervisor's; section 5 now records what the operator ruled. Measured 2026-10-13 against
the `claude-local` checkout @ HEAD and `~/.claude-local`.

## Method, and one trap in it

Licence class is decided by whether a file existed in the **fork-import commit** `e68bd97`:

```
LC_ALL=C comm -13 <(git ls-tree -r --name-only e68bd97 | LC_ALL=C sort) \
                  <(git ls-tree -r --name-only HEAD   | LC_ALL=C sort)
```

**`LICENSE-ORIGINAL-WORK.SCOPE` is stale and must not be used for this.** It lists **357** files;
recomputing the same diff today yields **443**. The 86 missing files are all post-dated additions,
and the staleness changes answers: `src/skills/bundled/herdrBrowser.ts` is absent from the scope
file and so reads as vendor-derived, when herdr is the repo's own work. Classifying from the
stale file gave 7 ours / 19 vendor; the live recomputation gives **8 ours / 18 vendor**.

That file is what anyone would consult to decide what is safe to reuse, so its staleness is a
licence-hygiene defect in claude-local itself — see "Side-finding" at the end.

`LC_ALL=C` is not optional in any of the above: without it `comm` emits a wrong diff and only
warns on stderr.

## 1. Mechanisms — the actual question

Porting content is not the issue; having the mechanism is. What Jack has today:

| Mechanism | claude-local | Jack today | Gap |
|---|---|---|---|
| Skills loader | 3 layers (managed/user/project) | `crates/jack-skills` | paths point at `.claude-local` — #153 fixes |
| Hooks | **10** events | **9** implemented | **`SubagentStart` missing** |
| Agents / subagents | 10 built-in types | `crates/jack-core/src/agents.rs` | present; coverage unmeasured |
| Team / peer messaging | `teams/`, `inboxes/` | `crates/jack-core/src/team.rs` | writes to `.claude-local` — #153 |
| Task board | `tasks/<uuid>/{.lock,.highwatermark}`, 62 live | **no crate** | **absent** |
| Plugins | marketplaces + installed_plugins.json | **no crate** | **absent — #155** |

Hook events in claude-local: `PreToolUse`, `PostToolUse`, `UserPromptSubmit`, `Stop`,
`SubagentStart`, `SubagentStop`, `PreCompact`, `SessionStart`, `SessionEnd`, `Notification`.
Jack implements all but **`SubagentStart`**.

## 2. claude-local's bundled skills (26 files, 25 commands)

**OURS — free to use in Jack (8).** In the fork diff, so authored by this repo:

| Command | File | Note |
|---|---|---|
| `board` | `board.ts` | task board — **examined** (#176, 2026-10-20): ships as Jack's compiled-in `board` skill over the SAGE board tools (`sage_backlog`/`sage_task`/`sage_turn`/`sage_reflect`), not the file-based `tasks/<uuid>/` store. Spec: `docs/spec/skills/skill-loader.md` §7 |
| `team` | `team.ts` | team/inbox — Jack already has `team.rs`; **examined** (#176, 2026-10-20): ships as the `team` skill over the `SendMessage` teammate bus. Spec §7 |
| `peers` | `peers.ts` | peer messaging between sessions — **examined** (#176, 2026-10-20): ships as the `peers` skill over the session registry (`sessions/<pid>.json`) + `uds:` transport. Spec §7 |
| `takeover` | `takeover.ts` | the `claude-takeover` agent type |
| `herdr-browser` | `herdrBrowser.ts` | herdr integration — fleet-facing |
| `open-brain` | `openBrain.ts` | brain viewer — overlaps SAGE (#147) |
| — | `openBrainUrl.ts` | helper for the above |
| `scaffold` | `scaffold.ts` | scaffolding — **examined** (#176): wraps a companion `scaffold.sh`; writes agent/skill/command/hook stubs. See `docs/spec/skills/skill-loader.md` §6 |

**VENDOR-DERIVED — clean-room only (18).** Present in the fork import. These may be
**reimplemented from observed behaviour** under the existing provenance discipline; they may not
be lifted:

`batch`, `claude-api` (+`claudeApiContent.ts`), `claude-in-chrome`, `debug`, `keybindings-help`,
`loop`, `lorem-ipsum`, `orchestrate`, `remember`, `schedule`, `simplify`, `skillify`, `stuck`,
`update-config`, `verify` (+`verifyContent.ts`), `index.ts`.

Several are non-goals regardless of licence: `claude-in-chrome` is the vendor Chrome tie-in
already declared a non-goal in `docs/surface-scope.md`; `lorem-ipsum` is test filler;
`keybindings-help` and `debug` are shell for vendor subsystems Jack does not run.

## 3. Built-in agent types (10)

`general-purpose`, `Explore`, `Plan`, `statusline-setup`, `claude-takeover`, `magic-docs`,
`main-session`, `subagent`, `teammate`, `verification`.

These are **type names**, not content — the names themselves carry no licence weight, but any
implementation lifted from the fork does. `main-session`, `subagent` and `teammate` are internal
roles rather than user-selectable agents.

## 4. The operator's personal content — already ruled OUT as built-ins

Listed only so the decision can be seen to be complete. Ruled 2026-10-13: *"These are my
personal, so I don't want them built-in to jack"* (`docs/operator-decisions.md`, `3eb4330`).

- **31 agents**: 15 `beast-*`/`beast-sage-*` (SAGE fleet), 8 `kai-*` (6 are `.md-backup`,
  i.e. disabled), 4 delegate agents (`data-access-*`, `deployment-*`), `pfsense-admin`,
  `unifi-admin`, 2 `retrieval-*`.
- **25 skills**: 7 `shodan-*`, 2 `burp-*`, 7 `kai-ui-*`/`kai-session-*` (all `.md-backup`),
  `ntfy-notify`, `owasp-top10`, `pfsense-edit`, `unifi-udm-edit`, `belief-check`,
  `llm-bool-judge`, `collaborative-session-pair`, `inter-session-coordination`,
  `translate-trilingual`.
- **9 hooks**: 5 `sage-*` (session lifecycle), 2 `comm-channel-guardian*`, `kai-data-guardian`,
  1 `.md-backup`.

Most are credential-bound or host-specific (`ntfy-notify` carries push credentials, `shodan-*` and
`burp-*` carry API keys, `unifi-udm-edit`/`pfsense-edit` reach the operator's own network). **A
built-in that expects a personal credential is a defect even where the licence permits it.**

Note `~/.claude-local/hooks/sage-*.sh` and `beast-sage/hooks/sage-*.sh` overlap: the SAGE
lifecycle hooks exist both as the operator's installed copies and as repo files inside the fork
diff. The repo copies are ours; the installed copies are the operator's configuration. Only the
former could ever ship, and #147 is the issue that decides whether any of it does.

## 5. RULED 2026-10-13 — the operator's answers

Recorded in full, with the supervisor's reasoning, in `docs/operator-decisions.md`.

| Question | Ruling |
|---|---|
| `SubagentStart` — the one missing hook event | **ADD.** Full 10/10 parity with claude-local. |
| Task board (`tasks/<uuid>/`) | **CORE.** |
| Which of the 8 ours-licensed bundled skills ship | **`board`, `team`, `peers` ship.** All three are **examined** (#176, 2026-10-20): tracked, registered in `BUNDLED`, and delivered to the model via the system prompt's `## Skills` section. `takeover` and `herdr-browser` **nice-to-have**. `open-brain`/`openBrainUrl` fold into #147. `scaffold` **examined** (#176, observed 2026-10-20): it is config-bound (writes `.claude-local/…`, names `/agents`, carries a companion `scaffold.sh`) and would need a companion-file mechanism the `bundled` layer lacks — **architect-ruled nice-to-have (2026-10-20): not ship, not missing**; the operator ship-option remains open. Spec: `docs/spec/skills/skill-loader.md` §6 (scaffold), §7 (board/team/peers). |
| Any vendor-derived command worth a clean-room rebuild | **YES** — taken as the four proposed: `remember`, `verify`, `orchestrate`, `loop`. Each gated on its own provenance row citing an **execution** of the reference, never its source. The other 14 are **not** approved by this ruling. |

**Plus a fifth requirement added by the same ruling:** *"jack must also have the same herdr-web
features we built for claude-local"*. claude-local's herdr surface is 4 files / 1439 lines
(`src/server/herdr/*.ts`), **all confirmed ours in the live fork diff**. The measured parity list
and the cross-repo split are in `docs/operator-decisions.md`.

**Sequencing hazard recorded there, worth repeating here:** herdr-web's `TRANSCRIPT_ROOTS`
(`src/server/transcript.ts:38-47`) is built from `~/.claude-local/projects`. When #153 moves
Jack's transcripts to `~/.jack/projects`, **herdr-web stops finding them**. Bridgeable by
`HERDR_WEB_TRANSCRIPT_ROOTS`, so not a blocker — but it must be handled in the same change window
as #153, not after.

## Non-coverage

This is an inventory, not a design. It does not say how built-ins are discovered or loaded (that
is #155's plugin milestone), does not re-open the clean break (#153), and does not decide SAGE
(#147). It does **not** audit the 443 post-fork files for anything other than the bundled-skill
classification above — in particular `src/plugins/bundled/` (appium) and `src/server/herdr/` are
in the fork diff and unexamined here. Agent-type **coverage** in `jack-core/src/agents.rs` is
named as present but was not measured against the 10 claude-local types.

## Side-finding (claude-local, not Jack)

`LICENSE-ORIGINAL-WORK.SCOPE` is 86 files behind HEAD. Its own header documents the command that
regenerates it. Because it is the file consulted to decide what is reusable, a stale copy
understates the repo's own work and risks treating original work as vendor-derived. Worth
regenerating in claude-local — the operator's repo, so their call, not a Jack issue.
