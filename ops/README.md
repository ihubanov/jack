# ops — supervisor tooling (internal)

Not part of the Jack product; strip before any public release. Talks to herdr + the internal
GitLab to supervise the fleet.

    python3 ops/jack_ops.py status   # agents, registry, board, CI, commits
    python3 ops/jack_ops.py tick     # one line per ACTIONABLE event (for Monitor); silent otherwise
    python3 ops/jack_ops.py report   # evidence-graded report

**Grading rule:** progress counts only when an artifact proves it — a commit, an MR, a green
pipeline, a closed issue. An agent saying "done" is not evidence (local models announce-then-stop
and drop tool calls; see the plan's landmines).

**Two gotchas encoded here:** GitLab must be reached with `curl` (urllib gets Cloudflare 1010),
and a failed fetch returns `None` and is never treated as "empty" — otherwise the monitor would
flood false DOWN events.
