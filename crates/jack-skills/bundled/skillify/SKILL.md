---
name: skillify
description: Turn a procedure just done in this session into a project skill under .jack/skills, with a verify step so the next session can follow it and prove it worked.
---

# Skillify — capture a procedure that worked, with its check

`/skillify <name>` takes a procedure that just worked and writes it down as a project skill. The
value is the *repeat*: the next session follows it instead of rediscovering it. The condition is
that it actually worked — skillify after doing, not instead of doing.

## What a skill is for

A procedure with stable steps and a way to tell you did it right. Not a fact (that is `/remember`)
and not a one-off. Three tests before you write:

- **Does it repeat?** If it runs once a month it is a fact or a note.
- **Are the steps stable?** Paths and commands you discovered, not a judgement call each time.
- **Can it be checked?** If there is no way to tell success from silent failure, it is advice, not
  a skill.

## Shape

Write `SKILL.md` in the **project** skills directory `<cwd>/.jack/skills/<name>/SKILL.md` — project,
because it is about this repository and belongs in the tree. The file opens with frontmatter:

```
---
name: <the name>
description: <one line, carrying the words a user's ask would actually use>
---
```

The description is the routing surface: it is all the model sees before loading the body. Write the
vocabulary of the *ask*, not a summary of the technique — a description that shares no word with how
someone phrases the request is never a candidate, and the body is never read.

## Body

1. **When it applies** — the trigger, and the near-miss where it does not.
2. **The steps**, in order, with the exact commands. Say what each one is *for*, so a reader can
   adapt a step when the environment differs.
3. **A verify step** — the command and the output that proves the step worked. Every step whose
   failure is quiet needs one; without it the next session believes it succeeded.
4. **The stop conditions** — what to check before anything irreversible, and what "done" looks like.

## Verify the skill itself

Before finishing, run it from the written file as though you had never done it. A step that only
makes sense with this session's context in your head is underspecified — put that context in the
body. Check the frontmatter parses (the name matches the directory, the description is non-empty)
and that the skill appears in the skills listing.
