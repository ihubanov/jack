# #120 F1: a change-asking subtask that landed nothing is not accepted as done

## Observation

The #120 census of `~/.jack/debug/jack-*.txt` and `~/.jack/projects/*/*.graph.ndjson`
counted 82 graph subtasks: 53 of them landed nothing at all (zero `Edit`/`Write`
calls in the child transcript, no `gh pr create`). Of those 53, 14 briefs asked for a
change. Nine of the 14 gave up silently: the child ended with a clean
`outcome=EndTurn` and a 1.9k-5.2k character report, and no refusal of any kind. Three
of those nine were push-only briefs — the child ran `git push` and never opened the
PR. Four more were refused by a hook while editing, one hit the read budget, and none
were #419 untrusted-input refusals. Read budget was not the discriminator: 41 of the
53 zero-landing subtasks got a read-budget nudge against 20 of the 29 that landed.

## What the code did

The pool retired such a row `Done`. #723 (a) already covers the one case where the
read budget stopped the child (`Agent::exhausted_without_edits`), so a child that
ended cleanly of its own accord with nothing edited — the nine above — was recorded
as a finished subtask and its report folded back as a result.

## The rule this fix holds

A subtask whose brief asks for a change and which made **zero** `Edit`/`Write` calls
is not done. It is stamped `landed=none` and handed back to the lead as unfinished,
with the reason, so the lead can re-plan or do the work itself.

## Why the flag is typed (#702)

Whether a brief asks for a change is a property of the brief **record**, carried as a
typed flag set where the planner creates the graph subtask node. The end-of-subtask
decision reads that flag and the child's own tool-call count; it never scans the
brief's prose.
