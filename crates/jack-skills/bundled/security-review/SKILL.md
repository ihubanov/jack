---
name: security-review
description: Security-review a change for secrets, injection, and permission mistakes, and report each finding with the attack it enables.
---

# Security review — vulnerabilities in a change

`/security-review [target]` takes the same **target** as `/review` — a path, a branch or commit
range, or nothing for the working diff (`git diff` plus staged changes) — and reviews it for
security defects rather than general correctness. Establish the actual change first, exactly as
`/review` does, and open by stating what range you are reviewing.

## The checklist

Walk each category and say which ones the change actually touches; "clean here" is a finding too.

- **Secrets** — an API key, token, password, or private key in the code, a test, a fixture, a log
  line, or a committed config. A secret that is already pushed is compromised, not just untidy:
  report it as blocking and name rotation as the fix.
- **Injection** — a command built from a string and handed to a shell, SQL assembled by
  concatenation, user text interpolated into HTML/JS (XSS), or an unvalidated path joined onto a
  root (traversal). The fix is a parameterised call or an allowlist, not escaping at the call site.
- **Permissions and trust boundaries** — a privileged operation reachable from untrusted input, a
  hook or policy that was made permissive to unblock something, a certificate or auth check that
  can be bypassed, or a validation that happens after the side effect instead of before it.
- **Data exposure** — a token, full request body, or personal datum written to a log, an error
  message, a report, or an artifact that outlives the session.
- **Destructive operations** — a recursive delete, an overwrite, a force-push, or a
  `--no-verify`-style bypass whose blast radius is larger than the task needed.

## Report the attack, not the smell

For each finding give `file:line`, the **concrete attack or failure it enables** (who can supply
the input, and what they get), its severity, and the smallest fix. A category you could not clear
but also could not demonstrate stays a **"worth checking"** item — flagged as unverified, never
smuggled in as a confirmed finding.

## Delegate the adversarial pass

- **`Explore`** (read-only) to trace where the untrusted input enters and which sinks it reaches.
- **`verification`** (read-only, adversarial) to try to break a non-trivial change: pass the target,
  the files changed, and **the diff pasted into the `prompt`** — the Agent tool has no diff
  parameter, so the change travels as text.

Read-only sub-agents have no Agent tool; do not instruct one to delegate further.

## When not to use it

This is a review, not an exploitation session: report and recommend, and change code only when the
user asks for the fix too. For a general correctness pass — logic, edge cases, naming — use
`/review`. A finding here that is also a plain bug should be reported once, by severity, not twice.
