---
name: plugin-skills
description: Ship skills, commands and output styles from a plugin — the SKILL.md frontmatter contract, the description that decides invocation, and where each payload is discovered.
---

# Plugin skills, commands and output styles — the prose payloads

Three top-level entries carry prose Jack loads and hands to the model:

| Entry | Path | Reaches the model as |
|---|---|---|
| `skills/` | `skills/<name>/SKILL.md` | a skill, loadable by name |
| `commands/` | `commands/<name>.md` | a slash command |
| `output-styles/` | `output-styles/<name>.md` | a selectable style |

All three are markdown with YAML frontmatter between `---` fences.

## Skills

A skill is **one directory per skill**, holding `SKILL.md`. The directory name is the skill name.

```markdown
---
name: my-skill
description: One sentence on WHAT it does and WHEN to use it — this is the invocation trigger.
---

The body is the procedure, loaded only when the skill is used.
```

The `description` is the whole basis on which the model decides whether to load the body, so it must
name the situation, not just the topic. "Parse a certificate bundle" is weak; "Extract and verify the
leaf from a misbehaving TLS chain when a fetch fails with an opaque handshake error" is a trigger.

Keep the body a procedure. Facts a later session could not re-derive belong in memory, not here.

## Commands

A command is a single `<name>.md`; its frontmatter `description` shows in the command list and the
body is the prompt the slash command expands to.

## Output styles

An output style is a single `<name>.md` changing how replies are voiced. Its frontmatter `name` and
`description` are what the picker shows.

## Frontmatter is mandatory

`jack plugin validate` fails any `SKILL.md` or `agents/*.md` that does not open with `name` and
`description`. It also fails a root with no loadable component at all.

```sh
jack plugin validate ./my-plugin
```

## Do not paste a credential

The `secrets` check refuses a pasted `sk-ant-`, `sk-proj-`, `AKIA`, `ghp_`, `gho_`, `xoxb-` or
`-----BEGIN ` on a line that is not already an environment lookup — reference it from the environment
instead (`${MY_TOKEN}`).
