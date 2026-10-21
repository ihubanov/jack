Capture for issues #158 (plugin discovery + load-path precedence) and #172 (S10). Every row is an
**execution** of the pinned reference entrypoint (`node dist/cli.mjs …`) through the fleet probe
interlock against a scratch `CLAUDE_CONFIG_DIR` (`CLAUDE_LOCAL_NO_AUTO_UPDATE=1`); no reference
source was read. The running bundle reports no build stamp, so `reference.lock`'s pin is named as the
nominal vintage with that caveat.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | `--plugin-dir <path>` takes ONE **plugin root** — a directory with `.claude-plugin/plugin.json` and payload dirs beside it. The plugin's roster name comes from the manifest `name`; a plugin-provided agent renders as `<plugin>:<agent>` in a `Plugin agents:` group. | created a plugin root (manifest + one `agents/*.md`), ran `--plugin-dir <root> agents` | `docs/spec/plugins/plugin-load-path.md` §2.1 | `plugins/plugin-dir-load-path.txt` (E2) |
| 2026-10-20 | In the tested shape there is **no recursive discovery**: passing a directory that CONTAINS two valid plugin roots loads nothing (baseline roster, exit 0, no error). Recorded as a candidate upstream defect in the spec page's notes (§5); other shapes unestablished. | ran `--plugin-dir <parent-of-two-plugin-roots> agents` | §2.2 | `plugins/plugin-dir-load-path.txt` (E4) |
| 2026-10-20 | The flag is **repeatable**; each occurrence is one plugin root and all named plugins load (two plugins → `8 active agents`, both in `Plugin agents:`). | ran `--plugin-dir p1 --plugin-dir p2 agents` | §2.3 | `plugins/plugin-dir-load-path.txt` (E3) |
| 2026-10-20 | The loaded plugin is **session-only**: nothing is registered in the config home (no `plugins/known_marketplaces.json`, `installed_plugins.json`, or `plugins/cache` written) — the directory is a load-time input, not an install. | inspected the scratch config home after the runs | §2.4 | `plugins/plugin-dir-load-path.txt` (E5) |
| 2026-10-20 | Roster contract with session plugins: `Plugin agents:` prints **above** `Built-in agents:`, lines are `<plugin>:<agent> · <model>`, and the header count includes plugin agents (6 baseline → 7 with one → 8 with two). | compared the four runs' `agents` stdout | §2.5 | `plugins/plugin-dir-load-path.txt` (E1–E3) |
| 2026-10-21 | **Name collisions are namespace disjointness, not precedence.** A plugin agent named `Explore` and the built-in `Explore` are BOTH listed (`collide:Explore · sonnet` + `Explore · haiku`, 7 active) — nothing shadowed or replaced; two roots both declaring `dup` are both listed (`plugA:dup` / `plugB:dup`, 8 active) — no de-dup, no ordering. Residual: duplicate `plugin.json` *names* unprobed; dispatch selection unobserved. | ran `--plugin-dir <root-with-Explore> agents` and `--plugin-dir <dupA> --plugin-dir <dupB> agents` | §2.6 | `plugins/plugin-dir-load-path.txt` (E7–E8) |

