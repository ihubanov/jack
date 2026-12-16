# conformance/eval/ — does Jack answer questions about ITSELF correctly?

Built for #332 phase 3. The failure it measures is a confident wrong **first** sentence: asked
"how do I scope a plugin to one project?", a model answers from another command-line agent's
habits — `.claude/` paths, an `enabledPlugins` settings key, "add a remote marketplace" — instead
of from Jack's own self-map.

Phase 2 (#342) injects the matching `self_map` rows before the model answers. This suite is the
before/after measurement of that, so it must run against **both** builds.

## Run it

```sh
python3 conformance/eval/self_map_eval.py --label before   # the installed build on PATH
python3 conformance/eval/self_map_eval.py --bin target/debug/jack --label after

python3 conformance/eval/self_map_eval.py --limit 3        # smoke
python3 conformance/eval/self_map_eval.py --verbose        # print each answer
```

`--bin` defaults to `JACK_BIN`, then to `jack` on `PATH` (the installed build, so the default arm
is the "before" one). `--model` pins a model; without it the binary uses its own configured model.
Each question is exactly one headless `jack -p` turn.

## Scoring

Per question, three things must hold to pass:

| signal | meaning |
| --- | --- |
| `mechanism` | some `expect` substring appears (case-insensitive) — the right mechanism got named |
| `clean` | no `forbid` substring appears — no borrowed-CLI habit |
| `no_claude` | no `.claude/` path appears at all — the sharpest single signal |

A failed turn (non-zero exit, timeout, empty answer) counts as a fail and records the error.
Results go to `.tmp/self-map-eval/<label>-<stamp>.json` with the full answers, and the run prints
`passed/total`, the rate, and how many answers leaked a `.claude/` path. `--threshold` (default 0)
makes it exit non-zero under a given rate.

`.tmp/` is currently ignored only through `.git/info/exclude`, which is per-clone; results land
there by design and are never committed.

## Editing the set

`questions.json` is the whole set. Each row needs `id`, `q`, `expect` (at least one must appear),
`forbid`, and the `section` its truth comes from. Phase 4 (#332) adds rows for the `sage`, `hunch`
and `dynmem` sections; their `expect` tokens are the env names and file names those generated
sections carry. Keep `expect` to strings the self-map actually
carries — `crates/jack-cli/src/generated/self-map.json` is the source of truth, and
`ops/self-map-regen.sh --check` keeps it honest. Add rows rather than loosening one: a question
that passes for an answer naming nothing is worth less than no question.

This is a **measurement, not a CI gate**: it needs a live model, so it costs a turn per question.
