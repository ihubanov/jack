---
name: plugin-mcp
description: Declare MCP servers from a plugin — the `.mcp.json` shape, the mandatory `scope`, why a project-only server must say so, and the command forms validate can resolve.
---

# Plugin MCP servers — ship a server with the plugin

A plugin declares MCP servers in `.mcp.json` at the root. The file is read by
`jack_config::read_mcp_servers`.

## Always declare `scope`

The moment a plugin ships a server, `plugin.json` **must** name a `scope`:

```json
{ "name": "my-plugin", "scope": "project" }
```

`scope` is `project` or `user`, and nothing else. The default is user-wide, so a server that only
serves one project would otherwise fire in every tree. `jack plugin validate` fails a plugin that
declares servers without a scope, and fails an unknown scope value.

## The file

```json
{ "mcpServers": { "my-server": { "command": "${JACK_PLUGIN_ROOT}/bin/server", "args": ["--port", "0"] } } }
```

- A `command` is resolved to its first token and must start from here. A `${JACK_PLUGIN_ROOT}/…` or
  `./…` command is resolved **inside the plugin root**, exactly as a hook command is — resolving it
  against the caller's CWD would refuse every correct plugin.
- A `url`-only entry is remote and has no command to resolve; it skips the command check.
- `ssh <host> …` is special-cased: the first argument is a host and is resolved with `ssh -G`, so an
  alias that lives only in the operator's ssh config passes without touching the network.

## Validate

```sh
jack plugin validate ./my-plugin
```

The `mcp` check reports an unresolved command, a missing `scope`, or a bad scope value. Green here
means the server would actually start.

## Do not paste a token

Put credentials in the environment and reference them (`${MY_PLUGIN_TOKEN}`). The `secrets` check
refuses a pasted `sk-ant-`, `sk-proj-`, `AKIA`, `ghp_`, `gho_`, `xoxb-` or `-----BEGIN ` on any
line that is not already an environment lookup.
