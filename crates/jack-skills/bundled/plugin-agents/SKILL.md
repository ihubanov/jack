---
name: plugin-agents
description: Ship subagent types from a plugin — the `agents/*.md` payload, its frontmatter, the `<plugin>:<agent>` name that cannot collide, and the built-in-wins rule.
---

# Plugin agents — a subagent type the plugin defines

An `agents/<agent>.md` file in the plugin root defines a subagent type. Payload files are the same
markdown-with-frontmatter shape used everywhere in the plugin format.

```markdown
---
name: flutter-review
description: Review Flutter changes for widget-tree and rebuild mistakes.
tools: [Read, Grep, Glob, Bash, Edit]
---

You review Flutter diffs. …the body becomes the child's system prompt.
```

## How it is addressed

The type is spawned as **`<plugin>:<agent>`**, e.g. `my-plugin:flutter-review`. The qualified
spelling cannot collide with a built-in, so it is the only one you should use.

The frontmatter `description` is what the roster advertises. The **body** after the closing fence
becomes the child's prompt.

## `tools:` is the allowlist

A non-empty `tools:` list is enforced: the child is offered exactly those tools. An absent or empty
`tools:` means every tool. A list of read tools only makes the child read-only — the same gate the
built-in read-only agents get. Choose the narrow set you actually need.

Be aware of what is *not* in an allowlist by default: if you omit `tools:`, the child gets `Bash`,
`Edit` and `Write` too.

## Two rules that bite

- **A built-in name wins.** An agent named `Explore` never resolves to your plugin's `Explore` — the
  built-in definition and its tools apply. Name it distinctly, or address it qualified.
- **`model:` is not honoured on spawn.** The child inherits the lead's model; the roster records
  `model:` but spawn resolution ignores it.

## Validate

The `frontmatter` check requires every `agents/*.md` to open with `name` and `description`:

```sh
jack plugin validate ./my-plugin
```
