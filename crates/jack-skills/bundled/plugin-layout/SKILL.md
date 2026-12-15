---
name: plugin-layout
description: The on-disk shape of a Jack plugin — where the manifest lives, which six top-level entries a session actually loads, and which verbs install and pin it.
---

# Plugin layout — the shape a plugin root must have

A plugin is a directory. Jack's loader reads exactly six top-level entries from it and reports every
other one as unconsumed.

## The six consumed entries

`CONSUMED_ENTRIES` (`crates/jack-cli/src/plugin_cmd.rs`) is the authoritative list:

| Entry | What it carries |
|---|---|
| `{{MANIFEST_DIR}}/plugin.json` | the manifest — `name`, optional `scope` |
| `agents/` | `<agent>.md` subagent payloads |
| `skills/<name>/SKILL.md` | skills, one directory per skill |
| `commands/` | slash-command payloads |
| `output-styles/` | output styles |
| `hooks/hooks.json` | the hook declaration |
| `.mcp.json` | MCP server declarations |

`SUPPORTED_KINDS` sits beside it with the same membership; a kind added to one without the other
makes the unconsumed warning lie.

## Two dot-paths, and that is all

The manifest directory is `{{MANIFEST_DIR}}/` and the MCP file is `.mcp.json` — both consts in
`crates/jack-cli/src/plugin_ident.rs` (`MANIFEST_DIR`, `MCP_FILE`). Everything else you add is a
plain name. A `bin/`, a `docs/`, an `lsp/` is fine and normal: it is **ignored**, with a warning,
not refused.

## Manifest

`{{MANIFEST_DIR}}/plugin.json` must be JSON and must name the plugin:

```json
{ "name": "my-plugin", "scope": "project" }
```

`scope` is `project` or `user`. It is only meaningful beside an `.mcp.json` — see `plugin-mcp`.

## Install and pin

```sh
jack plugin validate <dir>          # pre-flight; exit 0 when clean, non-zero listing every finding
jack plugin install <name>          # --scope user (default) or --scope project
jack plugin enable <name>           # a disabled plugin stays installed, just unloaded
jack plugin disable <name>
jack plugin uninstall <name>
jack plugin list
```

`install`, `enable`, `disable` and `uninstall` all take `--scope`. The default is `user`; pass
`--scope project` to pin into this project only.

## Validate before you call it finished

`jack plugin validate <dir>` is the acceptance step, not an optional courtesy. It checks the
manifest, runs every hook against a sample event, scans for pasted credentials, resolves every MCP
command, parses every frontmatter, and requires at least one component. Green means a shell can
test it:

```sh
jack plugin validate ./my-plugin || exit 1
```
