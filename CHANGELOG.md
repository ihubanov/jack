# Changelog

Notable, **user-visible** changes to Jack. Newest first. Jack is `0.x`: the minor bump carries
user-visible change, the patch carries fixes, and a **tag** cuts the release
(`docs/release/versioning.md`).

This file starts at `0.2.0` rather than backfilling the ~947 commits behind it — a changelog
reconstructed after the fact is fiction; this one is written at the moment of change.

## Unreleased

### Added

- **`jack plugin validate --no-run <dir>` validates without executing anything (#502).** Validate
  runs a root's hook commands through the shell with the ambient environment and no sandbox, which
  is what makes a passing hook a real signal — but it is also arbitrary plugin code. `--no-run` is
  the consent for a root you have not read: every static check (manifest, load, missing file, exec
  bit, secret, mcp, frontmatter, components) still runs, and only the sample hook run is skipped.
  It is a real flag on the leaf, so it parses in any position and is never swallowed as the root.

- **Skills on disk now complete in the `/` menu.** Only built-in commands were offered, so a skill
  the session discovered was invisible unless you already knew its name and typed it. Discovered
  skills are now offered from the completion menu with their own description, ranked below a
  built-in of the same name, and de-duplicated against each other by discovery order. Discovery is
  skipped for a bare `/` so the menu stays short until you type: the rows appear once the prefix can
  match them. (thanks @grudev, #506)

- **`jack gc` judged another account's scratch tree as its own, and a symlinked one through the link
  (#905).** The scratch class iterated every `<temp root>/jack-<uid>` it found and decided its leaves
  by OUR session registry, so on a shared host every live session of theirs read as dead and every
  leaf of theirs was a candidate. `jack-<uid>` is only a name: `/tmp` and `/var/tmp` are sticky and
  world-readable, so either account can create that directory first. A root that is a symlink, or
  that is owned by another uid, is now skipped whole — jumped past before a single leaf is judged,
  and counted once with the reason under `--verbose`. The symlink arm is asked first, because a
  link's own bits and owner say nothing about the tree it points at. An owner that cannot be read
  is not a refusal; only a proven foreign owner is. The resolver that CHOOSES the root applies the
  same rule to the same shapes, so a root can never be selected that the sweep then refuses to
  judge. Related: a `jack-<uid>` there is now only taken while it is provably ours, and the sweep
  reads the resolved root as well as the old `TMPDIR` one, so litter left by earlier installs is
  still reclaimed.
- **`/add-dir` and `/add-write-dir` widen the session without a relaunch (#860).** Relaunching was
  the only way to reach a folder noticed mid-task, and `--add-dir`/`--add-write-dir` are read once
  at start. The same two grants now exist as slash commands: `/add-dir` makes an existing directory
  readable, `/add-write-dir` grants writes into it (and reads it too, since an edit has to fetch the
  file first). Only an operator-typed line can do it — a slash command is read at the prompt, before
  any turn exists, so a model turn, a peer message or a recalled block writes no root. The path is
  canonicalised and a missing one is refused by name rather than created. The root is shown in
  `/status` and recorded in the transcript, so `--continue` restores it.
- **Quiet mode: everything except your messages and Jack's answers takes one row
  (`--quiet`, `/quiet`).** Each tool call, thought, notice and piece of narration between tool calls
  is a single row that never wraps; warnings are orange and errors red. `ctrl+o` expands or collapses
  one row in place, and the new `ctrl+f` (`full-transcript`) opens the full-screen transcript that
  `ctrl+o` still opens when the mode is off. It is **off by default**: turn it on with `jack --quiet`,
  `/quiet [on|off]` in a session, or `"ui": {"quiet": true}` in settings. Nothing is discarded, so
  switching it off restores the ordinary layout, history included. `-p` output does not change. (thanks @grudev, #508)

- **A plugin can now declare MCP servers in its own manifest, under `plugin.json`'s `mcpServers`
  field (#504).** No manifest could declare a server before, so this is a new place one can be
  registered; nothing new can be started that `.mcp.json` could not already start, and a cloned
  plugin still needs the same `--trust-workspace` as before. The field takes the same
  `{ name: entry }` object `.mcp.json` already took, either inline or as a string path to a JSON
  file, and the string form is confined to the plugin root: an absolute path, `..`, and a path
  starting `~` (which nothing expands) are refused, as is anything that resolves outside the root
  through a symlink. Alongside it, four faults in the `mcp` check are fixed:
  - a refused `mcpServers` path is now a finding that fails validation, not just a stderr line — it
    used to let `jack plugin validate` pass a plugin that registers nothing;
  - a command word is split at the first *unquoted* space, so `"$JACK_PLUGIN_ROOT/my server/x"`
    stays one word instead of being truncated to `$JACK_PLUGIN_ROOT/my` and reported missing;
  - a server dropped for a `${user_config.*}` placeholder, which Jack does not resolve, is now a
    finding rather than only a line on stderr — that server will never register, and validation
    fails rather than passing with it quietly missing;
  - the missing-`scope` finding names the file the servers came from — the manifest's `mcpServers`
    field, or a root-level `.mcp.json` — because with two possible declarations "declares 2
    server(s)" alone does not say where to add it.
  (thanks @grudev, #504)

- **`--bridge-fd <n>` lets the process that launched Jack drive a held session.** Pass one end of a
  Unix socketpair to a `stream-json` session and answer its permission prompts and questions, or
  interrupt a turn, on the other end. Jack keeps its end from every child process; keeping the other
  end out of Jack is up to the launching process, because whoever holds it can answer. Once the
  connection ends, every pending and later prompt is denied.

### Removed

- **`JACK_DELIVERABLE_CHECK` and the pre-emptive deliverable re-entry are gone (#822).** The switch
  armed a one-shot-ish re-entry that folded a "this file is not on disk" sentence into the next
  request before the model had answered. Seven days of operator and lane debug logs held **zero**
  firings of it, while the stop gate's axis (E) arm — which reads the same disk fact at the accept
  site — carried every real block. So the re-entry, its setting enum and its switch namespace are
  removed, and the arm that actually enforces is now armed **unconditionally** on both headless
  drivers instead of behind the switch. Nothing changes for a run that already delivers; a run whose
  named artifact is missing now simply blocks at the gate rather than being re-prompted for it, which
  is one turn cheaper and ends on a recorded refusal rather than a silent pass. The check's debug
  witness moved with the enforcement: `deliverable-check:` is written by the axis (E) refusal, so the
  A/B gate still has a line to grade. `TaskDeliverables` and axis (E) are unchanged.

### Changed

- **`ctrl+k` now stops the running helpers and keeps the pool from starting the next one (#924, #932).**
  It used to stop whichever child was running and let the planner start the next row at once, so the
  delegation could only ever be stopped one child at a time. A pool now claims nothing while the hold
  is in force, and the rows it was working are still there afterwards. The stop is lifted only once the
  lead has **read** an operator message sent after the key — not at the moment you send it, or a row
  would start on text still sitting in the queue (#932). An empty `TodoWrite` goes further: the plan
  those rows came from is gone, so it retires the running pass at once, but it is the model's call and
  it leaves your stop in force.

- **A folder you have not trusted no longer contributes plugins to `agents`, `skills`, `commands` or
  `hooks` (#866).** Settings and hooks already followed workspace trust, but the plugin tier and the
  project's own plugin store did not, so opening a fresh clone listed whatever plugins it carried
  before you had agreed to anything — and a `+name` record in it could pull a user-disabled plugin
  back on. Both are now hidden until the folder is trusted, on the same rule the settings and hook
  layers follow. Your own user store is never affected. To trust a folder, run
  `jack --trust-workspace` in it (or answer yes at the prompt); the plugins come back on the next
  listing. A bare-name line in the project's `exclude-plugins` still applies while untrusted, since
  excluding only ever narrows what you already had. (thanks @grudev, #866)

- **A plugin a trust gate withholds is still named as skipped, not silently dropped (#883).** The
  gate above hid an untrusted folder's plugins from the listings, but it also stopped `--dump-tools`
  and `--dump-system-prompt` from saying the plugin's MCP server had been held back, so a report read
  as though the plugin simply carried no server. The report now names the withheld server and marks it
  skipped in an untrusted workspace, while the gate itself is unchanged: the server is named and never
  spawned until you trust the folder. A withheld plugin passed by `--plugin-dir` out of a store lives
  outside the folder, so it is marked withheld on the root it came from rather than on its path, and is
  reported the same way. (thanks @grudev, #883)

- **`plugin validate` no longer flags a hook's program name as a plugin file, and checks the exec
  bit only where it matters (#502).** A real hook reads `cat "${JACK_PLUGIN_ROOT}/x.md"`; the first
  token is a program, not a path in the root, so validate called `cat`, `sh` and `node` "not a file in
  the plugin" and refused every ordinary hook. The command is now expanded through the same reader the
  runtime uses and only the files its `${…}`/`$…` references actually name are checked — a reference
  to the root directory itself is allowed, and only a genuinely absent path is a defect. A reference
  to a directory anywhere else is now a finding: nothing exec's a directory, and `/bin/sh` on a text
  file answers `2`, which reads as a deliberate deny — so a hook that cannot execute its own script
  used to validate clean and then read as an intentional block for ever. The exec check is restored
  where it bites: when the command word is itself a reference the shell exec's that file and a
  non-`+x` script fails with 126, so that case is flagged; when an interpreter only reads the script
  its mode is irrelevant and it stays quiet. The check is not total: a command word the reader cannot
  resolve (`$SOME_OTHER_VAR/x.sh`) and a root-relative path spelled without the variable
  (`./hooks/run.sh` is caught, a bare `run.sh` is not) leave it to the sample run, so they surface as
  a plain non-zero exit rather than as a mode finding. **Validating a root now EXECUTES its hooks** — each
  command runs through `/bin/sh -c` with a sample payload of its own event, in its own session so a
  kill reaches anything it left running, with the operator's ambient environment and no sandbox.
  `jack plugin validate --no-run <dir>` keeps the static half for a root you have not read.
  (thanks @grudev, #502)

- **Jack no longer writes its own policy files, and says so (#856).** The settings files at every
  layer, the managed settings, both MCP configs, and the `plugin` / `hooks` / `guards` directories are
  the operator's: a `Write`, `Edit`, `NotebookEdit`, a `>`/`>>` redirect, `cp`, `mv`, `tee`, `ln`,
  `install`, `rsync`, `truncate`, `dd of=`, `sed -i`/`perl -i` or a script path argument landing on one
  is refused with "the operator owns it" rather than failing at the next read. Reading them is
  unaffected. The refusal names the exact command to run to make the change yourself, so a refusal
  costs no round-trip to understand. A settings file that is a **symlink** is still followed on read —
  a dotfile manager's link is a normal layout — but only when the link and its target are yours and the
  target is inside `$HOME`; Jack's own writes still use `O_NOFOLLOW`, so a stow link is not silently
  replaced. `~` spellings, `..`, double and trailing slashes, a symlinked config home and a case-varied
  spelling all match the same file. Still not recognised, deliberately: a target built from a shell
  variable, a heredoc body, and a `cd` followed by a bare relative name.

- **The `Bash` foreground `timeout` ceiling is an hour, and a clamp now says so (#9).** `MAX_TIMEOUT_MS`
  was 600000 ms and is now 3600000 ms. The 120 s default is untouched, so a call that says nothing is
  held exactly as before and only work that asks for the room takes it: widening is strictly
  permissive. The old ceiling was a hard cliff measured over a day of real lane logs — nothing ran
  between 269 s and 600 s, then sixteen calls sat at 600-629 s, twenty of twenty-one timeouts WERE
  the ceiling, and nothing survived past 900 s — so a long build that overshot by minutes was killed
  on its last leg and re-run from scratch. An over-max ask is now clamped **visibly**: the result
  carries a note naming the figure asked for and the ceiling and pointing at `run_in_background`,
  because a silent clamp is indistinguishable from a hung command. The schema property and the
  description bullet both state the new bound, and a test reads both off the constants so neither
  can drift from what the call path enforces.

- **37 proven feature switches ship default-ON (#76).** Every behaviour change ships opt-in, and
  nothing promoted one after it proved itself, so "opt-in" decayed into "off forever": a fresh
  install got none of the merged improvements, and only `JACK_THEME` matched the operator's own
  build. The switches below have evidence and a measurement in `ops/feature-switches.tsv` (the
  `proven` rows), so each is now **on when unset** and an explicit falsy spelling
  (`0`/`false`/`no`/`off`, any case, trimmed) is the opt-out. An unset, empty or unrecognised value
  stays on, so a typo never silently disarms a behaviour. Promoted: `JACK_BASH_OBSERVE`,
  `JACK_COMPANION`, `JACK_COMPANION_INTERRUPT`, `JACK_COMPANION_MEMORY`, `JACK_COMPANION_STEER`,
  `JACK_DELIVERABLE_CHECK`, `JACK_DIRECTIVE_NAME_MAP`, `JACK_DYN_MEM_CUELESS_BOUND`,
  `JACK_EVIDENCE_TAG`, `JACK_LANGUAGE_DRIFT_REDO`, `JACK_MEMORY_HOTSET`, `JACK_MEMORY_PREFETCH`,
  `JACK_MISSING_TOOL_HINT`, `JACK_POLL_BACKOFF`, `JACK_POLL_NUDGE`,
  `JACK_REASONING_REWRITE_COUNT_FILL`, `JACK_REASONING_REWRITE_OUTCOME_GROUNDED`,
  `JACK_REASONING_SITUATION_MATCH`, `JACK_REPEAT_NUDGE`, `JACK_REPEAT_SHRINK`, `JACK_ROUTE_ENFORCE`,
  `JACK_SAGE_EVIDENCE`, `JACK_SAGE_OUTCOME_RANKING`, `JACK_SAGE_RECALL_DEDUPE`,
  `JACK_SELF_CORRECTIONS`, `JACK_SELF_HEAL`, `JACK_SESSION_SETUP_OVERLAP`, `JACK_STAGNATION`,
  `JACK_TAKEOVER_AGENTIC`, `JACK_TRANSCRIPT_DENSE`, `JACK_VERIFY_DONE_CHECK`,
  `JACK_VERIFY_GOAL_KINDS`, `JACK_VERIFY_REFUSAL_EVIDENCE`, `JACK_VERIFY_SKIP_VERIFIED`,
  `JACK_VERIFY_STOP_GATE_RELAY`, `JACK_WAIT_CONVERT`, `JACK_WEBSEARCH_HUNCH_PICK`.

  Deliberately still off: the four A/B arms (`JACK_REASONING_INERT_DECISION_CALL`,
  `JACK_REASONING_AGENT_PARTS`, `JACK_REASONING_AGENT_FIXED_RULE`, `JACK_REASONING_REWRITE_EFFORT`),
  `JACK_STALL_TERMINATE` (it ends the run, which contradicts a budget never stopping the job), and
  the rows the operator runs off on purpose — `JACK_GRAPH` (until the planner issues are cleaned
  up), `JACK_REASONING_AGENT`, `JACK_REASONING_EXPLORE` and `JACK_DYN_MEM_SUFFICIENCY_GATE`.
  `JACK_JUDGE_DEADLINE_MS` is value-only and still unset.

  Three tests were stale rather than broken by this and are corrected here: the switch-truthiness
  tests asserted unset == off, and the turn tests asserted an exact tool result that now carries
  `poll_nudge`'s note — those tests disarm the nudge in their own settings instead of loosening the
  assertion.

- **`JACK_MAX_OUTPUT_TOKENS` declares the output token cap (#680).** Jack's `max_tokens` used to
  be the fixed `32000` the pinned gateway capture records, which is right for that model and wrong
  for any model that needs more room to think or less room to spend. A deployment can now declare
  its own cap. Unset keeps `32000`, so nothing changes for a deployment that says nothing, and an
  empty, unparsable or zero value also keeps the default rather than quietly becoming zero. The
  value is the cap Jack sends on every request **and** the reservation its fold's engagement ruler
  is computed against, so the two can no longer disagree. One related fix: a cap declared above
  the retry ceiling (`64000`) is no longer *lowered* on the one cap retry — the ceiling bounds the
  raise, and retrying with less room than the call that just failed was never the intent.

  **The measured recommendation is `28672`.** On b2-control (1005 calls, 41 trials) the calls that
  produced usable output have a p99.9 of 24,622 tokens and a maximum of 27,188, so 28,672 leaves
  every productive call untouched — 0 of 1002 exceed it — while clipping the first call of each of
  the three runaways (0.30% of calls, 8.3% of all output tokens, each spending exactly 32,000 on
  hidden reasoning and returning no text) by 3,328 tokens. That is 9,984 tokens, 0.87% of corpus
  output: smaller than the runaways' share because each was retried, and every retry finished
  under the old cap (11,481 / 14,455 / 21,654), so a lower cap bounds the first call and cannot
  starve the retry.
- **A per-round thinking policy can switch hidden reasoning off on the rounds that cannot justify
  it (`JACK_THINK_POLICY=adaptive`, #680).** Unset, nothing changes. `adaptive` leaves the session's
  thinking mode alone on every round *except* a plain continuation — one that follows exactly one
  successful tool result and nothing else — where it sends `enable_thinking: false`. Reasoning stays
  on for the first round, after a user or meta message, after any failed tool call, and after a round
  that issued more than one call (a plan still unfolding). Over the 37 passing trials of
  `b2-control`, that OFF class is **69.1% of rounds and 70.2% of output tokens** — but that is a
  bound on exposure, not on savings: on the pinned gateway, thinking-off **relocates** tokens into
  visible text (a probe spent 0 reasoning and 2,768 completion tokens) rather than deleting them, so
  the saving is the reasoning share of those rounds, and only the bench can say what survives the
  pass-rate check. An unrecognised value is ignored with a warning rather than silently switching
  reasoning off across a run.
- **A per-step reasoning budget caps the rounds that do not need to think hard
  (`JACK_THINK_POLICY=budget`, #661).** A second mode on the same switch, using the same round
  classifier as `adaptive`: the first round, a round after a failed tool call, a round after a plan
  and a round after a user or meta message all keep the session's full budget, while a plain
  continuation — one successful tool result and nothing else — is sent with a lower per-call effort
  hint instead of reasoning being switched off. Unset, nothing changes; an unrecognised value is
  warned about and ignored. The cap is `low` by default, the one rung measured (496 → 355 completion
  tokens on a rewrite-shaped prompt) and the same vocabulary `--effort` uses; a deployment that wants
  a different rung declares `JACK_THINK_BUDGET_EFFORT` (`low`, `medium`, `high`, `max`, with the
  wire's `xhigh` accepted as `max`). An unrecognised cap warns and keeps `low` rather than sending a
  level nobody measured. A wire that cannot honour a per-call effort is sent today's request
  unchanged, so on such a provider `budget` states nothing rather than inventing a field.

- **`jack --version` now names the build, not just the version (#687).** It prints
  `jack 0.2.0 (<sha> <date>)` — the short commit sha and the commit date of the build, taken from
  the build environment — and the same value rides in the `stream-json` init frame's
  `jack_code_version`. A working-tree build says `-dirty`. A build that recorded neither prints
  `jack 0.2.0 (unknown)` rather than guessing: a value that looks like a sha but names another
  commit is worse than no value, since telling builds apart is the whole point. Before this, every
  main build printed the same `jack 0.2.0` as the `v0.2.0` tag, so nobody pinning Jack could tell
  which one they were running. `ops/release.sh` populates the fields for shipped artifacts; a plain
  `cargo build` reports `unknown`, which is the honest answer for it.

### Fixed

- **WebSearch windows landed on the operator's own screen: the live Squire server was never given a display (#777 part B).** #783/#777-A fixed what Jack hands a server it *spawns*, and none of it reached the operator's install, where the server is the systemd user unit `jack-squire-18400.service` — already up on the port `probe_existing` looks at first, so `start()` never runs and the unit is adopted as it is. Its environment held only `PATH` and `FASTMCP_STATELESS`, so the browser that server launches inherited the session's `DISPLAY=:0`. The unit now `Wants` and is ordered `After` a `jack-squire-18400-display.service` that runs `Xvfb` from `:99` upward — never `:0` — with `-auth` from a cookie minted `0600` in a `0700` directory and `-nolisten tcp`, torn down by `ExecStopPost` and `PartOf`. The number is picked rather than fixed, and a stale lock is cleared only when it is ours and its pid is dead, so a host where `:99` belongs to someone else, or is live, is skipped rather than clobbered. `Wants=` is not `Requires=`: a server whose display failed still serves MCP, and because both names are static it does not fall back to the session screen — its browser simply cannot open until the display is back, which the unit comment now says instead of claiming a fallback that did not exist. `xvfb` and `x11-xserver-utils` are checked up front and the missing one is named with its package. The code seam is `apply_private_display` taking `Option<(&str, &Path)>`: display and cookie are set together, or with no Xvfb (macOS, Windows) the inherited `XAUTHORITY` is removed rather than left pointing at a display the browser is not on. Neither half spawns a browser in a test, so the units are parsed at runtime for their shape — they are publish-excluded, which is also why they cannot be `include_str!`d — and that parse is what stops them rotting silently.
- **The untrusted-origin guard cleared a path on the SPELLING it arrived in rather than the file it means, so an operator's own named path was refused back to its child (#876).** The clear is decided on the raw token, and the same file reaches the latch spelled differently than the operator typed it: `grep -n` prints `path.rs:815/` and the model copies it straight back, a recalled `origin/eve/357:tools/x.py` is the same file as `tools/x.py`, and a file the operator's own granted directory contained was refused because its latched spelling sat elsewhere. A line anchor and a refspec prefix are now stripped to the residue before the clear is decided, a grant reaches what its named directory contains (component-wise, so a grant on a FILE still covers no sibling), and a plan's own grants stay a separate exact tier so a model-authored plan under a human "yes" cannot silently widen to a subtree. The peer channel stays refused throughout: a peer is an unverified stranger, and the operator's words are not ITS authorisation.

- **plugin validate judged an assignment or a wrapper as the command word, so `FOO=1 "$ROOT/run.sh"` skipped the exec check entirely (#868 H1).** The check keyed on a leading `$` in the first token, but `FOO=1` carries no `$`, so the word read as absent and the whole block was skipped - for `FOO=1`, `env`, `exec`, `time`, `nohup` and a bare `./run.sh`. For the quoted-root form that block is the only unmaskable layer, since the command is never executed, so the remaining judge was a shell status the plugin author controls: `"$ROOT/run.sh" || true` was caught and `FOO=1 "$ROOT/run.sh" || true` was not, one assignment apart. The first token that is not an assignment is now the word, and a `./` word is resolved against the root.

- **The exec probe was taken from the first probe rather than the command word's own, so the mode check landed on an argument (#868 M1).** `$HOME/guard.sh "${JACK_PLUGIN_ROOT}/data.json"` stats `data.json`, finds no exec bit and refuses a plugin that runs clean. The probe is now indexed by the word's own offset.

- **A relative root broke the plugin it was judging (#868 M2).** `jack plugin validate ./demo` gave a relative cwd and a relative value for both exported root names, so any root-addressing hook compounded to `./demo/.../x` from inside `demo/` - while the static probe, resolved against Jack's own cwd, passed and proved the file existed. The root is canonicalised once and everything derives from it.

- **126 and 127 were reported naming no cause (#868 M3).** Every hook is a `/bin/sh -c` child, so the wrapper answers 127 for a program word absent from `PATH` and 126 for a word it cannot execute; the bare code sent the reader hunting a fault in the plugin. Both now name the word and say where to look.

- **plugin validate holds a hook to the limit its own entry declares instead of a flat 10s (#868 M4).** It ran every hook under a fixed HOOK_BUDGET while its own doc claimed that matched the product ceiling. The runtime default is 600 s and an entry may declare a timeout of its own, so a legitimately slow hook was declined at 10 s here and passed at runtime. The entry limit is now the limit, HOOK_BUDGET only the floor when it declares none, and the finding names the value that actually bit.

- **plugin validate reads the hooks file through the reader the session reads it with, so a file the runtime drops whole is a finding instead of a clean report of hooks that never fire (#868 M5).** Validate walked the raw JSON itself and accepted far more than the runtime does: a command or a cmd alias, an untyped entry, a bare string under the event. The runtime takes none of those - from_value fails, the layer is dropped whole at the merge, and nothing fires - so the check ran a hook the session never holds, saw 0 and went green over a dead file. It now reads through the same reader and keeps only the entries that run a command; a file that will not load is named with the reason, because no findings over a file nobody loads reads as green.

- **A skill's or a plugin command's name and description no longer carry terminal escape sequences
  into the UI (#879).** A skill file and a `commands/*.md` are data an agent can write — anything
  under `.jack/skills` or a `--plugin-dir` — and a terminal paints a cell's symbol verbatim. So
  `description: Ship it <ESC>]52;c;<b64><BEL>` reached the operator's tty intact and an OSC 52
  rewrote their **clipboard** the instant the row was merely highlighted: no keypress, no click.
  The name was never sanitised at all, and collapsing only the control *characters* left the
  sequence's payload behind as printable text, which pushed the words actually being read out of
  the cell. Both fields are now stripped **at ingestion**, consuming the whole CSI/OSC sequence
  with its payload, so every surface gets clean text at once — the `/` menu, the `/skills` listing,
  the agent-facing `## Skills` catalogue and `find_skills`. The draw-site strip stays as a second
  layer. Text with no sequence in it is byte-for-byte unchanged.
  The strip now sits on the **frontmatter parse itself**, so every key an agent file can write
  (`name`, `description`, `argument-hint`, `when_to_use`) is cleaned once for every caller instead
  of each one remembering, and a double-quoted `\e`/`\xNN` escape — which YAML decodes into a real
  control byte after the value is already built — cannot slip past. The menu **registration** seam
  (`set_session_skills`, `set_plugin_commands`) strips name, description and usage hint, and the
  listing's name column strips where it is drawn, so a row that reached either by another route is
  still clean and its width is measured on what is actually painted.

- **The inspection subcommands list installed plugins instead of contradicting the session
  (thanks @grudev, #503).** `jack agents`, `skills`, `commands` and `hooks` (and `--dump-agents`) read
  only the explicit `--plugin-dir`, which is empty unless a launch wrapper passes it, so an
  **installed** plugin — one resolved from the store's `installed.json`, no flag at all — was
  invisible: `jack hooks` answered `0 (none)` while the session itself went on firing that plugin's
  hooks, and `jack agents` showed the built-ins only. The root resolution the session already used
  is now one function, `session_plugin_roots`, called by the session and by these listings alike, so
  both see the same roots: the flag first, then the project tier, then the project and user stores,
  minus the project's exclusions. Precedence and de-duplication are unchanged, so a root named both
  ways is still listed once.
- **A refusal now names the allowed alternative instead of costing a model round (Cost 4).** A
  refusal that only says "no" is a wall: the model has to guess the way past it, spend a round on
  the guess, and spend another when the guess was wrong — for mistakes that are one field or one
  tool wide.
  The read-budget refusal (a child past `READ_ONLY_BUDGET` reads, whose read-only call is refused
  unexecuted) now states, in the same tool result, that the call was **not** run and must not be
  re-issued, then names **the write tool that child actually holds** (`Write`, `Edit`,
  `NotebookEdit` — read from its own tool set, not the literal "Edit/Write", half of which can be
  absent) and keeps the plain-text report as the second way out.
  The `dangerouslyDisableSandbox` confinement refusal likewise hands back the exact one-field fix —
  send the *same* `command` with the flag dropped or `false` — and names the rejected form as not
  to be repeated, plus the case where the flag is not the cause at all (a command needing the
  network or a write outside the workspace).
  Both refusals still fire exactly as before; only the text got a destination.

- **A monitor that reprints the same output no longer wakes you every interval (#768).** The
  sampler emits a window whenever the script printed anything, so a poller whose status line had
  not moved — the documented `until <check>; do sleep 2; done` shape echoing the same line each
  tick, a `tail -f` that repeats — deposited a window **and woke the driver** every ~5 s with bytes
  the lead already had. A window byte-identical to the previous one from the same watch is now
  folded: no deposit, no wake. The fold is recorded rather than silent — the next window that does
  differ, and the job's ending, name how many unchanged windows were absorbed (`[monitor "…" output
  3 unchanged window(s) folded]`), so a watch that reprinted one line for a minute reads as quiet,
  not as stalled. A watch's **ending** is never folded, even when its closing residue repeats the
  last window, because how the job ended is the one thing a lead must always be woken for; the
  first window and every changed window are delivered exactly as before, so no output is lost.

  A **stalled** watch is now still reported, **once**. Folding alone left the transcript silent, and
  a lead promised "you will be woken as it prints" could not tell a stuck watch from a dead one.
  Once one uninterrupted run of repeats passes 120 s (`JACK_MONITOR_STALL_SECS`, `0` to disable),
  the sink delivers a single `[monitor "…" stalled: no new output for 120s]` and folds the rest of
  that run silently, so a watch stuck for twenty minutes produces one report and not twenty. The
  report is **not** an ending: the watch still holds the driver, `-p` keeps waiting and
  `timeoutSeconds` still bounds it. New output ends the run and reads as progress, so a recovered
  poller is delivered normally and can stall again later — reported once in its own right.

- **The done-check's goal list and refusal budget now belong to your TASK, not to the turn
  (#768).** Two per-run facts used to reset on every wake: the criteria side-call re-worded the
  goal list each time ("a sweep artifact exists" → "the sweep identifies which conversations" →
  "a sweep is produced"), so the model proved a list that no longer existed by the next wake; and
  `DEFAULT_MAX_REFUSALS` was a run-local counter, so a monitor wake handed the allowance back
  whole. Neither could converge, which is the livelock the operator saw. The goal list is now
  derived **once per user task** and reused verbatim, and the refusal count rides the same record,
  cleared only when your input changes — a wake re-sends the same transcript, so it is the same
  task, while a genuinely new ask necessarily is not. Reusing the list keeps its **texts** and
  drops its **citations**, because a citation is a position in a call log each run rebuilds from
  empty; a stale position would let the gate match an unrelated call and pass work it never
  earned, so the dropped citation becomes the honest "no call in this run shows it" refusal
  instead. When the budget is finally spent the run ends with an explicit **`unverified: …`**
  summary naming what was never proved — carried on the trace and to the pane, and read off the
  task record, so a refusal found in an earlier run still ends this one honestly — rather than
  waking you again with a bare "the budget ran out".

- **The linux-x64 bundle no longer needs the host's `python3` (#516).** `hunch.pyz` now runs under
  a pinned `python-build-standalone` CPython that ships inside the tarball
  (`<prefix>/lib/jack/python`); the host interpreter is only a fallback for legacy artifacts. This
  is what lets the M8 clean-container install complete a turn on `debian:bookworm-slim`, which has
  no `python3` at all. The #272 fail-closed rule is unchanged: no interpreter means a loud failure,
  never a silently-absent judge. macOS is unchanged (it ships `--no-hunch`).

## [0.2.0] — 2026-10-12

**Release cut 2026-11-07: tag `v0.2.0`** — the first tagged release; ships main at the `v0.2.0` tag.

The release line that carries the **interactive TUI** work, and the first with a single source of
truth for the version.

### Changed

- **The version is now one source of truth (#139).** All 15 crates inherit
  `[workspace.package].version` — ten of them previously hardcoded `0.1.0` — and `ops/release.sh`
  derives the artifact name from the workspace instead of the literal `v0.1.0-g<sha>`. A version
  bump now moves every crate *and* the shipped tarball name; enforced by `ops/version-gate.sh`.
- **The memory/learning layer is documented as CORE (#137).** It is presented in the README
  opening and the plan of record, and is explicitly exempt from the clean-room rule (it is
  original work, not derived) — not deferred.

### Known limitations

- The interactive TUI is **not yet usable**: #132 (no keystroke echo; the renderer never erases
  before writing) and #128 (a frame painted before the provider resolves) are open. `0.2.x` is the
  line that will carry their fixes; do not read this entry as "the TUI works".
- Tool-output parity is asserted with `contains`, never byte-equality (#135), and the CLI
  help/version text is intentionally not byte-identical (#134, class **c**).
