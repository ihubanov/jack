#!/usr/bin/env python3
"""needs-coherence gate — a job that NEEDS a rule-scoped job must share that job's rules.

WHY THIS EXISTS. On 2026-10-14 every merge request whose diff touched only docs/ or ops/ got a
pipeline that FAILED WITH ZERO JOBS:

    'kanban-e2e' job needs 'build' job, but 'build' does not exist in the pipeline.

`kanban-e2e` (the #191 gate) carries `needs: [build]` and NO `rules:`, on the written assumption
that "it already runs only when `build` does (`needs: [build]`)". That assumption is false:
`needs:` does not decide whether a job is CREATED, only what it waits for. So on a pipeline where
`build` is filtered out by its own `rules:`, `kanban-e2e` is still created, needs a job that is not
there, and GitLab rejects the WHOLE PIPELINE at creation.

The damage is not a red job. It is that **no job runs at all** and the merge request shows a red X
with nothing behind it to read — a pipeline that cannot run, reported as a pipeline that ran and
failed. It reddened `main` on both of today's docs-only merges (pipelines 3873, 3879) and made
!293's merge-request pipeline uncreatable three times in a row.

THE INVARIANT, mechanically: for every non-optional `needs: N` of a job J, either

  * N has no `rules:` at all (N is created on every pipeline — J can never outlive it), or
  * `needs: [{job: N, optional: true}]` (J accepts N's absence), or
  * every rule in J's `rules:` that CREATES J (`when: never` rules delete it) also appears in N's
    `rules:` — J's scope is a SUBSET of N's, so there is no pipeline that creates J without N, or
  * N's `rules:` end in an unconditional catch-all, so N's creation set is universal.

The subset test over rule items is SUFFICIENT but not NECESSARY: a trailing `- when: always` is a
single item textually unlike anything in J's list, yet it makes N universal. A check that stops at
the subset test reds a correct graph (measured: the trailing-catch-all shape, 2026-10-21).

That last clause is why this is not satisfied by "they look similar": `install-smoke` COPIED
build's `changes:` list and then drifted (it added `ops/install-smoke-bootstrap.sh`), so a commit
touching only that file creates `install-smoke` with no `build` — the same uncreatable pipeline,
armed and waiting. A copy of a rule list is a second source of truth; the shared anchor is one.

    check.py                 # PASS(0) / FAIL(1) against .gitlab-ci.yml
    check.py --self-test     # prove the RED branches are reachable, then run the real check
    check.py --ci <path>     # judge another file (used by the self-test)

Stdlib only — the runner image has no PyYAML, and a gate that needs an install is a gate that
stops running the day the install breaks.
"""
import re
import sys
import tempfile
from pathlib import Path

# Top-level keys that are configuration, not jobs. A key starting with "." is a hidden template.
RESERVED = {
    "stages", "workflow", "default", "variables", "include", "image", "services",
    "before_script", "after_script", "cache", "pages",
}


def _strip_comment(line):
    """Drop a trailing comment, honouring single/double quotes (rules hold '$CI_COMMIT_TAG')."""
    out, q = [], None
    for ch in line:
        if q:
            out.append(ch)
            if ch == q:
                q = None
            continue
        if ch in "\"'":
            q = ch
            out.append(ch)
            continue
        if ch == "#":
            break
        out.append(ch)
    return "".join(out).rstrip()


def _indent(line):
    return len(line) - len(line.lstrip(" "))


class CiFile:
    """The slice of .gitlab-ci.yml this gate needs: per top-level key, its `rules:` and `needs:`.

    Deliberately NOT a YAML parser. It reads the two keys the invariant is about and FAILS LOUDLY
    on anything it does not understand (an unresolved alias, a `needs:` shape it cannot read),
    because a parser that silently shrugs turns this gate into the vacuous pass it exists to deny.
    """

    def __init__(self, text):
        self.lines = text.splitlines()
        self.anchors = {}        # &name -> list of rule items (a sequence anchor)
        self.templates = {}      # &name -> block lines (a mapping anchor: a job template)
        self.template_by_key = {}  # top-level key -> block lines (for `extends: .key`)
        self.rules = {}          # job -> list of rule items, or None when the key is absent
        self.needs = {}          # job -> list of (name, optional)
        self.order = []
        self.errors = []
        self._parse()

    # -- block helpers ---------------------------------------------------------------------
    def _block(self, start):
        """Lines belonging to the top-level key that starts at index `start` (exclusive)."""
        out = []
        for i in range(start + 1, len(self.lines)):
            raw = self.lines[i]
            if raw.strip() == "" or raw.lstrip().startswith("#"):
                continue
            if _indent(raw) == 0:
                break
            out.append(raw)
        return out

    def _seq_items(self, block, at):
        """A block sequence starting at block[at]; returns the items as normalised strings."""
        base = _indent(block[at])
        items, cur = [], None
        for raw in block[at:]:
            line = _strip_comment(raw)
            if not line.strip():
                continue
            ind = _indent(line)
            if ind < base:
                break
            if ind == base and line.lstrip().startswith("- "):
                if cur is not None:
                    items.append(" ".join(cur))
                cur = [line.lstrip()[2:].strip()]
            elif cur is not None:
                cur.append(line.strip())
            else:
                break
        if cur is not None:
            items.append(" ".join(cur))
        return [re.sub(r"\s+", " ", x).strip() for x in items if x.strip()]

    # -- the parse -------------------------------------------------------------------------
    # Templates matter as much as jobs. `needs:` and `rules:` are routinely declared ONCE in a
    # hidden template (`.evidence-shared: &evidence-shared`) and merged into several jobs with
    # `<<: *evidence-shared` or `extends:`. A reader that skips templates sees those jobs as having
    # no `needs:` at all and reports them green — the blind spot that would have made THIS gate the
    # thing it was written to catch. So templates are parsed first, then merged in.
    def _parse(self):
        tops = []
        for idx, raw in enumerate(self.lines):
            if _indent(raw) != 0:
                continue
            m = re.match(r"^([A-Za-z0-9_.\-]+):\s*(.*)$", _strip_comment(raw))
            if not m:
                continue
            tops.append((m.group(1), m.group(2).strip(), self._block(idx)))

        # pass 1 — anchors. A sequence anchor (`- if:` items) is a rules list; a mapping anchor is
        # a job template whose rules/needs can be inherited.
        for key, tail, block in tops:
            # Every hidden key is reachable by `extends:`, anchor or not.
            if key.startswith(".") and block:
                self.template_by_key[key] = block
            am = re.match(r"^&([A-Za-z0-9_.\-]+)$", tail)
            if not (am and block):
                continue
            first = next((l for l in block if l.strip() and not l.lstrip().startswith("#")), "")
            if first.lstrip().startswith("- "):
                self.anchors[am.group(1)] = self._seq_items(block, 0)
            else:
                self.templates[am.group(1)] = block
                self.templates["." + am.group(1)] = block      # also reachable by `extends:`
            self.template_by_key[key] = block

        # pass 2 — jobs, with inheritance resolved.
        for key, tail, block in tops:
            if key in RESERVED or key.startswith(".") or re.match(r"^&", tail):
                continue
            inherited = self._inherited_block(key, block)
            self.order.append(key)
            own_rules = self._job_rules(key, block)
            own_needs = self._job_needs(key, block)
            self.rules[key] = own_rules if own_rules is not None else (
                self._job_rules(key, inherited) if inherited else None)
            self.needs[key] = own_needs if own_needs else (
                self._job_needs(key, inherited) if inherited else [])

    def _inherited_block(self, job, block):
        """The template lines a job merges in via `<<: *name` or `extends: .name`."""
        out = []
        for raw in block:
            line = _strip_comment(raw)
            if _indent(line) != 2:
                continue
            m = re.match(r"^\s*(?:<<:\s*\*|extends:\s*)([A-Za-z0-9_.\-]+)\s*$", line)
            if not m:
                continue
            name = m.group(1)
            tpl = self.templates.get(name) or self.template_by_key.get(name)
            if tpl is None:
                self.errors.append(
                    f"{job}: inherits from {name!r}, which this gate cannot find — refusing to "
                    f"judge its needs")
                continue
            out.extend(tpl)
        return out

    def _job_rules(self, job, block):
        for i, raw in enumerate(block):
            line = _strip_comment(raw)
            if _indent(line) != 2:
                continue
            m = re.match(r"^\s*rules:\s*(.*)$", line)
            if not m:
                continue
            tail = m.group(1).strip()
            if tail.startswith("*"):                      # rules: *release-inputs
                name = tail[1:]
                if name not in self.anchors:
                    self.errors.append(f"{job}: rules alias *{name} resolves to nothing")
                    return []
                return list(self.anchors[name])
            if tail:                                      # an inline flow list we do not read
                self.errors.append(f"{job}: inline `rules: {tail}` — this gate cannot read it")
                return []
            for j in range(i + 1, len(block)):            # block sequence on the following lines
                nxt = _strip_comment(block[j])
                if not nxt.strip():
                    continue
                if _indent(nxt) <= 2:
                    break
                return self._seq_items(block, j)
            self.errors.append(f"{job}: `rules:` with no items")
            return []
        return None                                        # no rules key: created on every pipeline

    def _job_needs(self, job, block):
        out = []
        for raw in block:
            line = _strip_comment(raw)
            if _indent(line) != 2:
                continue
            m = re.match(r"^\s*needs:\s*(.*)$", line)
            if not m:
                continue
            tail = m.group(1).strip()
            if not (tail.startswith("[") and tail.endswith("]")):
                self.errors.append(f"{job}: `needs:` shape this gate cannot read: {tail!r}")
                return out
            for part in re.findall(r"\{[^}]*\}|[^,]+", tail[1:-1]):
                part = part.strip()
                if not part:
                    continue
                if part.startswith("{"):
                    jm = re.search(r"job:\s*([A-Za-z0-9_.\-]+)", part)
                    if not jm:
                        self.errors.append(f"{job}: `needs:` entry without a job name: {part!r}")
                        continue
                    out.append((jm.group(1), re.search(r"optional:\s*true", part) is not None))
                else:
                    out.append((part, False))
        return out


def _creates(rule):
    """A rule creates the job unless it says `when: never` (which deletes it)."""
    return re.search(r"\bwhen:\s*never\b", rule) is None


def _conditional(rule):
    """A rule is scoped by a condition when it carries `if:`/`changes:`/`exists:`."""
    return re.search(r"\b(if|changes|exists):", rule) is not None


def _creates_everywhere(rules):
    """True when this rule list creates the job on EVERY pipeline (a trailing catch-all).

    A subset test over rule ITEMS cannot see this: `- when: always` is one item that is not
    textually equal to anything in the dependent's list, yet it makes the creation set universal.
    The test has to be sufficient-only for the safe direction, or it reds a correct graph.
    An earlier conditional `when: never` carves pipelines back out, so a catch-all behind one is
    NOT universal.
    """
    if not rules:
        return False
    if any(_conditional(r) and not _creates(r) for r in rules):
        return False
    return _creates(rules[-1]) and not _conditional(rules[-1])


def judge(text, label="ci"):
    """Returns (ok, lines). ok is False on any violation, unreadable shape, or a vacuous run."""
    ci = CiFile(text)
    out, bad = [], 0
    for e in ci.errors:
        out.append(f"  UNREADABLE  {e}")
        bad += 1
    pairs = 0
    for job in ci.order:
        for name, optional in ci.needs.get(job, []):
            pairs += 1
            if name not in ci.rules:
                out.append(f"  MISSING     {job} needs '{name}', which is not a job in {label}")
                bad += 1
                continue
            if optional:
                out.append(f"  ok          {job} needs {name} (optional — absence accepted)")
                continue
            if ci.rules[name] is None:
                out.append(f"  ok          {job} needs {name} (unconditional — always created)")
                continue
            mine = ci.rules[job]
            if mine is None:
                out.append(
                    f"  UNCREATABLE {job} has NO rules but needs '{name}', which is rule-scoped — "
                    f"on a pipeline that filters out '{name}', '{job}' is still created and the "
                    f"WHOLE PIPELINE is rejected. Give {job} {name}'s rules, or needs:optional"
                )
                bad += 1
                continue
            needed = ci.rules[name]
            if _creates_everywhere(needed):
                out.append(
                    f"  ok          {job} needs {name} (catch-all — {name} is created on every "
                    f"pipeline the trailing rule can reach)"
                )
                continue
            # A `when: never` rule DELETES the job; it can never be the rule that creates it here,
            # so it must not count as an unshared creation rule (that is the other false RED).
            extra = [r for r in mine if _creates(r) and r not in needed]
            # But a conditional deletion in the NEEDED job carves pipelines out even when its
            # catch-all text is shared: first match wins, so `- if: X when: never` before a
            # `- when: always` means the job is absent wherever X holds, while the dependent —
            # which does not carry that deletion — is created there.
            # That hazard is only PROVABLE when the dependent itself is created everywhere; a
            # dependent scoped to `if: $CI_COMMIT_TAG` cannot be created on the deleted pipeline
            # either, and demanding it copy a deletion rule it can never reach would be a false RED.
            if not extra and _creates_everywhere(mine):
                extra = [r for r in needed if _conditional(r) and not _creates(r) and r not in mine]
            if extra:
                out.append(
                    f"  UNCREATABLE {job} is created by a rule '{name}' does not have: {extra[0][:90]} — "
                    f"that commit creates {job} with no {name}. Share {name}'s rules (one anchor, "
                    f"not a copy)"
                )
                bad += 1
                continue
            out.append(f"  ok          {job} needs {name} (rules are a subset)")
    # No needs: anywhere means this check proved nothing — that is the vacuous pass, so it FAILS.
    if pairs == 0:
        out.append("  FAIL        no job declares `needs:` — this check would be vacuous")
        return False, out
    if bad:
        out.append(f"needs-coherence: FAIL — {bad} violation(s) over {pairs} needs edge(s)")
        return False, out
    out.append(f"needs-coherence: PASS — {pairs} needs edge(s), every one creatable")
    return True, out


# ---- self-test: each RED branch must be reachable, or a green here means nothing ------------
CASES = [
    ("a: needs an unconditional job", True, """
build:
  script: [x]
e2e:
  needs: [build]
  script: [y]
"""),
    ("b: needs a rule-scoped job with NO rules of its own (the kanban-e2e defect)", False, """
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
e2e:
  needs: [build]
  script: [y]
"""),
    ("c: same, but the need is optional", True, """
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
e2e:
  needs: [{job: build, optional: true}]
  script: [y]
"""),
    ("d: rules COPIED and drifted — one extra entry (the install-smoke shape)", False, """
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
smoke:
  rules:
    - changes: ["crates/**/*", "ops/smoke.sh"]
  script: [y]
  needs: [build]
"""),
    ("e: rules shared through one anchor", True, """
.inputs: &inputs
  - if: '$CI_COMMIT_TAG'
  - changes: ["crates/**/*"]
build:
  rules: *inputs
  script: [x]
e2e:
  rules: *inputs
  needs: [build]
  script: [y]
"""),
    ("f: rules are a strict subset (tag-only job needing a tag-or-changes job)", True, """
build:
  rules:
    - if: '$CI_COMMIT_TAG'
    - changes: ["crates/**/*"]
  script: [x]
publish:
  rules:
    - if: '$CI_COMMIT_TAG'
  needs: [build]
  script: [y]
"""),
    ("g: needs names a job that does not exist", False, """
e2e:
  needs: [buidl]
  script: [y]
"""),
    ("h: nothing needs anything — must not read as green", False, """
build:
  script: [x]
"""),
    ("j: needs INHERITED through a merge key, own rules not a subset", False, """
.shared: &shared
  needs: [build]
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
drift:
  <<: *shared
  rules:
    - changes: ["docs/evidence"]
  script: [y]
"""),
    ("k: same, but the inherited need is optional", True, """
.shared: &shared
  needs: [{job: build, optional: true}]
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
drift:
  <<: *shared
  rules:
    - changes: ["docs/evidence"]
  script: [y]
"""),
    ("l: inherits from a template that does not exist", False, """
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
drift:
  <<: *nosuch
  needs: [build]
  script: [y]
"""),
    ("m: `extends:` inheritance, own rules not a subset", False, """
.shared:
  needs: [build]
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
drift:
  extends: .shared
  rules:
    - changes: ["docs/evidence"]
  script: [y]
"""),
    ("i: an alias that resolves to nothing", False, """
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
e2e:
  rules: *nope
  needs: [build]
  script: [y]
"""),
    # --- sufficient vs necessary: a universal creation set needs no rule sharing -------
    ("n: needed job ends in a catch-all — created everywhere, so any dependent is safe", True, """
build:
  rules:
    - changes: ["crates/**/*"]
    - when: always
  script: [x]
e2e:
  rules:
    - changes: ["crates/**/*", "ops/e2e.sh"]
  needs: [build]
  script: [y]
"""),
    ("o: catch-all BEHIND a conditional never — still absent where the dependent is created", False, """
build:
  rules:
    - if: '$CI_PIPELINE_SOURCE == "schedule"'
      when: never
    - when: always
  script: [x]
e2e:
  rules:
    - when: always
  needs: [build]
  script: [y]
"""),
    ("p: a `when: never` rule DELETES the dependent — it is not an unshared creation rule", True, """
build:
  rules:
    - changes: ["crates/**/*"]
  script: [x]
e2e:
  rules:
    - changes: ["crates/**/*"]
    - if: '$CI_PIPELINE_SOURCE == "schedule"'
      when: never
  needs: [build]
  script: [y]
"""),
]


def self_test():
    fails = 0
    for label, want_ok, text in CASES:
        got_ok, _ = judge(text, label="synthetic")
        mark = "ok  " if got_ok == want_ok else "BAD "
        if got_ok != want_ok:
            fails += 1
        print(f"  {mark}{label}: want {'PASS' if want_ok else 'FAIL'}, got {'PASS' if got_ok else 'FAIL'}")
    if fails:
        print(f"needs-coherence --self-test: FAILED ({fails} case(s))", file=sys.stderr)
        return 1
    print(f"needs-coherence --self-test: PASS — {len(CASES)} cases, both verdicts reachable")
    return 0


def main(argv):
    ci = ".gitlab-ci.yml"
    args = list(argv[1:])
    if "--ci" in args:
        i = args.index("--ci")
        ci = args[i + 1]
        del args[i:i + 2]
    if "--self-test" in args:
        # The self-test is its own verdict. CI runs the real check as a separate line, so a
        # self-test that passes can never be mistaken for the gate having judged the real file.
        return self_test()
    root = Path(__file__).resolve().parents[3]
    path = Path(ci) if Path(ci).is_absolute() else (root / ci)
    if not path.is_file():
        print(f"needs-coherence: FAIL — {ci} is missing or unreadable; a missing CI file must "
              f"never read as 'nothing incoherent'", file=sys.stderr)
        return 1
    ok, lines = judge(path.read_text(), label=ci)
    for l in lines:
        print(l, file=(sys.stdout if ok else sys.stderr))
    sys.stdout.flush()
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
