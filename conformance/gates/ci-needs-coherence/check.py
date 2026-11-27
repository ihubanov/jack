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
  * that creating rule is a `changes:`-only arm whose path set is a SUBSET of one of N's
    `changes:` arms (added for #367): a commit matching J's narrower list also matches N's
    shared list, so N is created wherever J is. The literal item-text test would red this CORRECT
    graph — `judge-qualify` reads the judge's own inputs while `build` must still run for every
    `crates/**/*` change — so the inclusion is proven per-path (literal-vs-glob, subtree-vs-glob)
    and unprovable inclusion stays RED, or
  * a rule in N's `rules:` is UNCONDITIONAL — no `if:`/`changes:`, and any `exists:` it names
    resolves in this tree — so N's creation set is universal:
    `- when: always`, or `- exists: ["Cargo.toml"]` where Cargo.toml is present on every commit.

AND, orthogonally, for a non-optional edge: **N must not be interruptible.** Creation is only the
first way a needed job can be absent at run time. The second is cancellation: with
`auto_cancel: {on_new_commit: interruptible}` (`.gitlab-ci.yml:36`), a superseding commit cancels
every job that is not `interruptible: false`, and GitLab then SKIPS its dependents — `build` never
compiles, the pipeline terminates, and nothing is red. `interruptible` defaults to `true`, so an
ABSENT key is the hazard, not the exception (`fmt-clippy` today). A job is only exempt when it
declares `interruptible: false`, inherits it from a template, or the `default:` block sets it.

RULE-LEVEL PRECEDENCE, added 2026-10-24. GitLab accepts `interruptible:` INSIDE a `rules:` item
(measured: `POST /ci/lint` accepts `{if: ..., interruptible: true}` and rejects the misspelled key
and a non-boolean value, so the key is really parsed). A rule that MATCHES overrides the job-level
key, which means a job-level `interruptible: false` beside a default-branch arm carrying
`interruptible: true` is interruptible exactly where the artifact chain matters — the reading of
the job key alone is a vacuous GREEN for precisely the shape this clause is meant to catch. So the
question is asked of the arm that CREATES the job on the default branch: if any arm that can
create there resolves `true` (by its own rule-level key, or by the job-level/`default:` fallback
when it names none), the edge is unsafe. An arm scoped to merge-request pipelines does not decide
default-branch safety; being interruptible there is the point of the split.
This applies to non-optional edges; `optional: true` accepts a job's ABSENCE from the pipeline, but
a created-then-canceled job still skips the dependent, so it is not a cure — it is simply out of
scope for the shape this gate was widened for (the `build: needs: [sage-node, fmt-clippy]` edge).

The subset test over rule items is SUFFICIENT but not NECESSARY: a trailing `- when: always` is a
single item textually unlike anything in J's list, yet it makes N universal; so is an `exists:`
rule naming a path the tree always has. A check that stops at the subset test reds a correct graph
(measured: the trailing-catch-all shape and the `.cargo-job` `exists:` shape, 2026-10-21).

That last clause is why this is not satisfied by "they look similar": `install-smoke` COPIED
build's `changes:` list and then drifted (it added `scripts/install-smoke-bootstrap.sh`), so a commit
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
        self.rule_items = {}     # &name -> ONE rule item (&name on a `- ...` sequence entry)
        self.templates = {}      # &name -> block lines (a mapping anchor: a job template)
        self.template_by_key = {}  # top-level key -> block lines (for `extends: .key`)
        self.rules = {}          # job -> list of rule items, or None when the key is absent
        self.needs = {}          # job -> list of (name, optional)
        self.interruptible = {}  # job -> bool, from its own key, a template, or `default:`
        self.default_interruptible = True   # GitLab's default when nothing says otherwise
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
                items = self._seq_items(block, 0)
                self.anchors[am.group(1)] = items
                # A job that must PREPEND a guard rule composes the shared rules by referencing
                # the individual items (`- *tag-rule`), so record the *name -> item text map.
                # Without this, such a job reads as "created by a rule build does not have" even
                # though every creating arm is the very same shared item.
                for it in items:
                    im = re.match(r"^&([A-Za-z0-9_.\-]+)\s+(.+)$", it)
                    if im:
                        self.rule_items[im.group(1)] = _bare(it)
            else:
                self.templates[am.group(1)] = block
                self.templates["." + am.group(1)] = block      # also reachable by `extends:`
            self.template_by_key[key] = block

        # `default:` is a job-shaped block that applies to every job (`.gitlab-ci.yml` sets
        # `interruptible: true` there), so it is the LAST fallback and the one an explicit key
        # overrides. Reading it is what makes an absent per-job key mean "interruptible" by policy.
        for key, _tail, block in tops:
            if key == "default":
                v = self._job_interruptible("default", block)
                if v is not None:
                    self.default_interruptible = v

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
            own_int = self._job_interruptible(key, block)
            inh_int = self._job_interruptible(key, inherited) if inherited else None
            self.interruptible[key] = own_int if own_int is not None else (
                inh_int if inh_int is not None else self.default_interruptible)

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
                return self._expand_rule_items(job, list(self.anchors[name]))
            if tail:                                      # an inline flow list we do not read
                self.errors.append(f"{job}: inline `rules: {tail}` — this gate cannot read it")
                return []
            for j in range(i + 1, len(block)):            # block sequence on the following lines
                nxt = _strip_comment(block[j])
                if not nxt.strip():
                    continue
                if _indent(nxt) <= 2:
                    break
                return self._expand_rule_items(job, self._seq_items(block, j))
            self.errors.append(f"{job}: `rules:` with no items")
            return []
        return None                                        # no rules key: created on every pipeline

    def _expand_rule_items(self, job, items):
        """Replace an item-level alias (`- *tag-rule`) with the shared rule item it names."""
        out = []
        for it in items:
            m = re.match(r"^\*([A-Za-z0-9_.\-]+)$", it)
            if not m:
                out.append(it)
                continue
            ref = self.rule_items.get(m.group(1))
            if ref is None:
                self.errors.append(f"{job}: rule alias *{m.group(1)} resolves to nothing")
                continue
            out.append(ref)
        return out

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
            for part in _split_flow_list(tail[1:-1]):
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

    def _job_interruptible(self, job, block):
        """The job's own `interruptible:` flag, or None when the block does not set one.

        GitLab's default is `true`, and this project's `default:` block repeats it. So the caller
        resolves own key → inherited template → `default:` → True. A rule-scoped job that omits the
        key IS interruptible, which is exactly the `fmt-clippy` shape the edge must not rely on.
        """
        for raw in block:
            line = _strip_comment(raw)
            if _indent(line) != 2:
                continue
            m = re.match(r"^\s*interruptible:\s*(true|false)\s*$", line)
            if m:
                return m.group(1) == "true"
        return None

    def _rule_interruptible(self, job, rule):
        """A rule item's own `interruptible:` flag: True/False, None when absent.

        Returns the string "unreadable" for a value that is not a literal boolean. GitLab rejects
        `interruptible: $VAR` in a rule, so that shape cannot be live — but the repair might be a
        variable-lookalike this gate would otherwise read as "absent" and pass. Refusing to judge
        is the only honest verdict for a shape we cannot evaluate.
        """
        val = _unquoted_field(rule, "interruptible")
        if val is None:
            return None
        if val not in ("true", "false"):
            self.errors.append(
                f"{job}: rule `interruptible: {val}` is not a literal boolean — this gate cannot "
                f"judge whether a supersede would cancel it and skip its dependents")
            return "unreadable"
        return val == "true"

    def _creates_on_default_branch(self, rule):
        """Whether this rule can create its job on a push to the default branch.

        Excluded only when the rule deletes (`when: never`) or is scoped to a merge-request
        pipeline. Everything else counts as capable — `changes:`, `exists:`, `when: always`, and
        any `if:` this gate cannot evaluate. That is the STRICT direction: wrongly treating an arm
        as default-branch capable can only red a file, while wrongly excluding one would let a
        rule-level `interruptible: true` through unnoticed.
        """
        if not _creates(rule):
            return False
        if "merge_request_event" in rule or "CI_MERGE_REQUEST_" in rule:
            return False
        return True

    def interruptible_on_default_branch(self, job):
        """(flag, provenance) — is `job` interruptible in a pipeline created by a default push?

        `flag` is True/False, or None when a rule's `interruptible:` is a shape this gate cannot
        read. A rule that CREATES the job on the default branch overrides the job-level key, so
        `flag` is True as soon as any such arm resolves True — by its own rule-level key, or by
        the job-level/template/`default:` fallback when it names none.
        """
        job_level = self.interruptible.get(job, self.default_interruptible)
        rules = self.rules.get(job)
        if not rules:
            return job_level, "job-level `interruptible:` (no `rules:`)"
        capable = [r for r in rules if self._creates_on_default_branch(r)]
        unreadable = False
        for rule in capable:
            flag = self._rule_interruptible(job, rule)
            if flag == "unreadable":
                unreadable = True
            elif flag is True:
                return True, f"default-branch rules arm `{rule[:90]}`"
        if unreadable:
            return None, "a default-branch rules arm sets a non-boolean `interruptible:`"
        if capable:
            return False, "every default-branch rules arm resolves false"
        return job_level, "no default-branch rules arm — job-level key decides"


def _unquoted_field(text, key):
    """The bare value of `key:` in a rule item, ignoring any occurrence inside a quoted string.

    `_seq_items` joins a rule's lines into one string, so `if: '... "x" ...'` and a sibling
    `interruptible: true` live in the same text. Blanking quoted regions keeps an
    `if:`-embedded word from being read as the job's own key.
    """
    bare, quote = [], None
    for ch in text:
        if quote:
            bare.append("\x00")
            if ch == quote:
                quote = None
            continue
        if ch in ("'", '"'):
            quote = ch
            bare.append("\x00")
            continue
        bare.append(ch)
    m = re.search(rf"\b{key}\s*:\s*([^\s,}}\]]+)", "".join(bare))
    return m.group(1) if m else None


def _split_flow_list(inner):
    """Split a YAML flow sequence at top-level commas (`{job: X, optional: true}` is one entry).

    The obvious `re.findall(r"\\{[^}]*\\}|[^,]+", ...)` mis-parses `[a, {job: b, optional: true}]`:
    the space before `{` is eaten by `[^,]+`, so the brace never opens at its own start and the
    entry splits into `{job: b` / `optional: true}` — a spurious MISSING job named
    `optional: true}`. Optional needs must be recognised in ANY position.
    """
    parts, cur, depth = [], [], 0
    for ch in inner:
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append("".join(cur).strip())
            cur = []
        else:
            cur.append(ch)
    parts.append("".join(cur).strip())
    return [p for p in parts if p]


def _bare(rule):
    """An item's text without a leading `&name` anchor token, so shared and literal arms compare."""
    return re.sub(r"^&[A-Za-z0-9_.\-]+\s+", "", rule)


def _creates(rule):
    """A rule creates the job unless it says `when: never` (which deletes it)."""
    return re.search(r"\bwhen:\s*never\b", rule) is None


def _conditional(rule):
    """A rule is scoped by a condition when it carries `if:`/`changes:`/`exists:`."""
    return re.search(r"\b(if|changes|exists):", rule) is not None


def _exists_paths(rule):
    """The `exists:` paths a rule names, or None when it names none."""
    m = re.search(r"\bexists:\s*(\[[^\]]*\]|\S+)", rule)
    if not m:
        return None
    raw = m.group(1).strip()
    if raw.startswith("[") and raw.endswith("]"):
        raw = raw[1:-1]
    return [p.strip().strip("\"'") for p in raw.split(",") if p.strip()]


def _exists_holds(paths, root):
    """GitLab resolves `exists:` against the COMMIT; a local run can only look at the tree.

    ROOT-RELATIVE BY CONSTRUCTION, and deliberately FAIL-CLOSED: with no root we cannot prove
    the path is there, so the rule is not treated as universal and the needs edge keeps being
    judged by the rule-subset test (RED, never a false green). A harness that imports `judge()`
    and calls it without `root=` will therefore see the `.cargo-job` `exists:` shape red — run
    the gate as the CLI inside the tree (which is what CI does) before concluding it is broken.
    """
    if root is None or not paths:
        return False
    return all(any(True for _ in Path(root).glob(p)) for p in paths)


_GLOB_SPECIAL = re.compile(r"[*?\[]")


def _glob_regex(pattern):
    """A GitLab `changes:` pattern as a regex (its glob: `**` spans directories, `*` one)."""
    out, i = [], 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif pattern.startswith("**", i):
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    return re.compile("(?s:" + "".join(out) + r")\Z")


def _pattern_covered(path, glob):
    """True when every path matching `path` also matches `glob` (set inclusion).

    SUFFICIENT ONLY and fail-closed: the provable shapes are a literal path against any glob,
    and a whole-subtree pattern (`dir/**/*`, `dir/**`) against a glob whose literal prefix it
    extends. Anything else says False, so the needs edge keeps being judged by the literal
    rule-subset test (RED, never a false green).
    """
    if path == glob:
        return True
    if not _GLOB_SPECIAL.search(path):
        return _glob_regex(glob).match(path) is not None
    if glob in ("*", "**", "**/*"):
        return True
    for suffix in ("/**/*", "/**"):
        if glob.endswith(suffix):
            return path.startswith(glob[: -len(suffix)] + "/")
    return False


def _changes_paths(rule):
    """The `changes:` path list a rule names, or None when it names none."""
    m = re.search(r"\bchanges:\s*(\[[^\]]*\]|\S+)", rule)
    if not m:
        return None
    raw = m.group(1).strip()
    if raw.startswith("[") and raw.endswith("]"):
        raw = raw[1:-1]
    return [p.strip().strip("\"'") for p in raw.split(",") if p.strip()]


def _changes_implied(rule, needed):
    """A NARROWED `changes:` arm is safe when its path set is a SUBSET of a shared arm's.

    This is the `changes:` analogue of the literal rule-subset test, and it exists because the
    literal test rejects the very shape #367 wants: `judge-qualify` reads the judge's own inputs
    while `build` must be created for `crates/**/*`. A commit matching any narrow path also
    matches the shared arm, so the needed job is created whenever the dependent is — the
    invariant holds. Scoped to `changes:`-only arms (an `if:`/`exists:` arm is a different
    condition and is not comparable without evaluating it), and unprovable inclusion says False.
    """
    mine = _changes_paths(rule)
    if mine is None or re.search(r"\b(if|exists):", rule):
        return False
    for n in needed:
        theirs = _changes_paths(n)
        if theirs is None or re.search(r"\b(if|exists):", n):
            continue
        if all(any(_pattern_covered(p, q) for q in theirs) for p in mine):
            return True
    return False


def _universal(rule, root):
    """True when this ONE rule matches every pipeline (first-match-wins decides the list)."""
    if re.search(r"\b(if|changes):", rule):
        return False                        # a branch/diff condition we cannot evaluate
    paths = _exists_paths(rule)
    if paths is None:
        return True                         # bare `when: ...` — matches everything
    return _exists_holds(paths, root)


def _creates_everywhere(rules, root=None):
    """True when this rule list creates the job on EVERY pipeline.

    A subset test over rule ITEMS cannot see this: `- when: always` is one item that is not
    textually equal to anything in the dependent's list, yet it makes the creation set universal;
    so does `- exists: ["Cargo.toml"]` when the tree always has that file (the `.cargo-job` shape).
    The test has to be sufficient-only for the safe direction, or it reds a correct graph.

    First-match-wins: a DELETING rule reached before the universal one carves pipelines out and
    the list is not universal (a `when: never` behind a catch-all is unreachable and harmless).
    """
    if not rules:
        return False
    for r in rules:
        if not _creates(r):
            return False                    # deletes on some pipelines before any universal match
        if _universal(r, root):
            return True
    return False


def judge(text, label="ci", root=None):
    """Returns (ok, lines). ok is False on any violation, unreadable shape, or a vacuous run."""
    ci = CiFile(text)
    out, bad = [], 0
    for e in ci.errors:
        out.append(f"  UNREADABLE  {e}")
        bad += 1
    def safe_ok(job, name, suffix):
        """A creatable edge is still unsafe when the needed job can be CANCELLED.

        `auto_cancel.on_new_commit: interruptible` cancels every interruptible job of the
        superseded pipeline; GitLab then SKIPS the jobs that need them. `build` therefore never
        runs, the pipeline terminates, and nothing reports red. `interruptible` defaults to TRUE,
        so the ABSENT key is the hazard (the current `fmt-clippy` shape).
        """
        flag, why = ci.interruptible_on_default_branch(name)
        if flag is None:
            out.append(f"  UNREADABLE  {job} needs {name}: {why}")
            return 1
        if flag:
            out.append(
                f"  UNSAFE      {job} needs {name}, which is interruptible on the default branch "
                f"({why}): a superseding commit CANCELS {name} and GitLab then SKIPS {job} — the "
                f"pipeline ends having never run it. Set `{name}: interruptible: false` on the arm "
                f"that creates it there"
            )
            return 1
        out.append(f"  ok          {job} needs {name} ({suffix}; {why})")
        return 0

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
                bad += safe_ok(job, name, "unconditional — always created")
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
            # Compare WITHOUT the `&anchor` tokens: a shared arm and a literal copy of the same
            # rule are the same creation scope, and the anchor name is not part of the rule.
            mine = [_bare(r) for r in mine]
            needed = [_bare(r) for r in ci.rules[name]]
            if _creates_everywhere(needed, root):
                bad += safe_ok(
                    job, name,
                    f"universal — {name} is created on every pipeline: an unconditional rule "
                    f"reaches every creation set")
                continue
            # A `when: never` rule DELETES the job; it can never be the rule that creates it here,
            # so it must not count as an unshared creation rule (that is the other false RED).
            # A narrower `changes:` arm is not an "unshared" rule: it is a SUBSET of a shared
            # arm, so the needed job is created wherever the dependent is (the #367 judge-inputs
            # shape — a literal text comparison would red a correct graph).
            extra = [r for r in mine if _creates(r) and r not in needed
                     and not _changes_implied(r, needed)]
            # But a conditional deletion in the NEEDED job carves pipelines out even when its
            # catch-all text is shared: first match wins, so `- if: X when: never` before a
            # `- when: always` means the job is absent wherever X holds, while the dependent —
            # which does not carry that deletion — is created there.
            # That hazard is only PROVABLE when the dependent itself is created everywhere; a
            # dependent scoped to `if: $CI_COMMIT_TAG` cannot be created on the deleted pipeline
            # either, and demanding it copy a deletion rule it can never reach would be a false RED.
            if not extra and _creates_everywhere(mine, root):
                extra = [r for r in needed if _conditional(r) and not _creates(r) and r not in mine]
            if extra:
                out.append(
                    f"  UNCREATABLE {job} is created by a rule '{name}' does not have: {extra[0][:90]} — "
                    f"that commit creates {job} with no {name}. Share {name}'s rules (one anchor, "
                    f"not a copy)"
                )
                bad += 1
                continue
            bad += safe_ok(job, name, "rules are a subset")
    # No needs: anywhere means this check proved nothing — that is the vacuous pass, so it FAILS.
    if pairs == 0:
        out.append("  FAIL        no job declares `needs:` — this check would be vacuous")
        return False, out
    if bad:
        out.append(f"needs-coherence: FAIL — {bad} violation(s) over {pairs} needs edge(s)")
        return False, out
    out.append(
        f"needs-coherence: PASS — {pairs} needs edge(s), every one creatable and every "
        f"non-optional upstream non-interruptible")
    return True, out


# ---- self-test: each RED branch must be reachable, or a green here means nothing ------------
CASES = [
    ("a: needs an unconditional job", True, """
build:
  interruptible: false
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
  interruptible: false
  rules: *inputs
  script: [x]
e2e:
  rules: *inputs
  needs: [build]
  script: [y]
"""),
    ("f: rules are a strict subset (tag-only job needing a tag-or-changes job)", True, """
build:
  interruptible: false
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
  interruptible: false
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
  interruptible: false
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
    # --- creation universal through `exists:` (the .cargo-job shape) ----------------------
    ("q: an optional need AFTER a plain one still parses (`[a, {job: b, optional: true}]`)", True, """
sage-node:
  interruptible: false
  script: [z]
fmt-clippy:
  rules:
    - exists: ["Cargo.toml"]
  script: [x]
build:
  rules:
    - changes: ["crates/**/*"]
  needs: [sage-node, {job: fmt-clippy, optional: true}]
  script: [y]
"""),
    ("r: needed job is universal through an `exists:` path the tree always has", True, """
fmt-clippy:
  interruptible: false
  rules:
    - exists: ["Cargo.toml"]
  script: [x]
build:
  rules:
    - changes: ["crates/**/*"]
  needs: [fmt-clippy]
  script: [y]
"""),
    ("s: same shape, but the `exists:` path is absent — the rule is NOT universal", False, """
fmt-clippy:
  rules:
    - exists: ["no-such-file.toml"]
  script: [x]
build:
  rules:
    - changes: ["crates/**/*"]
  needs: [fmt-clippy]
  script: [y]
"""),
    # --- the interruptible-upstream hazard: a cancel SKIPS the dependent -------------------
    ("t: needs an INTERRUPTIBLE lint job — a supersede cancels it and SKIPS build", False, """
fmt-clippy:
  script: [lint]
sage-node:
  interruptible: false
  script: [node]
build:
  interruptible: false
  needs: [sage-node, fmt-clippy]
  script: [x]
"""),
    ("u: the same edge with the lint job non-interruptible — the edge is safe", True, """
fmt-clippy:
  interruptible: false
  script: [lint]
sage-node:
  interruptible: false
  script: [node]
build:
  interruptible: false
  needs: [sage-node, fmt-clippy]
  script: [x]
"""),
    ("v: `default: interruptible: false` covers a job that has no key of its own", True, """
default:
  interruptible: false
fmt-clippy:
  script: [lint]
build:
  needs: [fmt-clippy]
  script: [x]
"""),
    ("w: an explicit `interruptible: true` is a hazard even beside a safe edge", False, """
fmt-clippy:
  interruptible: true
  script: [lint]
build:
  interruptible: false
  needs: [fmt-clippy]
  script: [x]
"""),
    # --- rule-level `interruptible:` overrides the job-level key (added 2026-10-24) --------
    ("x: a default-branch rules arm saying `true` beats a job-level `false`", False, """
build:
  interruptible: false
  rules:
    - when: always
      interruptible: true
  script: [x]
e2e:
  rules:
    - when: always
  needs: [build]
  script: [y]
"""),
    ("y: an MR arm may be interruptible when the default-branch arm says `false`", True, """
build:
  rules:
    - if: '$CI_PIPELINE_SOURCE == "merge_request_event"'
      interruptible: true
    - when: always
      interruptible: false
  script: [x]
e2e:
  rules:
    - when: always
  needs: [build]
  script: [y]
"""),
    ("z: a rule-level `false` is enough — no job-level key needed", True, """
build:
  rules:
    - when: always
      interruptible: false
  script: [x]
e2e:
  rules:
    - when: always
  needs: [build]
  script: [y]
"""),
    ("aa: a non-literal rule-level `interruptible:` is refused, never read as absent", False, """
build:
  rules:
    - when: always
      interruptible: $CI_FOO
  script: [x]
e2e:
  rules:
    - when: always
  needs: [build]
  script: [y]
"""),
    ("ab: an MR-only job with a rule-level `true` — no default-branch arm, job key decides", True, """
.inputs: &inputs
  - if: '$CI_PIPELINE_SOURCE == "merge_request_event"'
    interruptible: true
build:
  interruptible: false
  rules: *inputs
  script: [x]
e2e:
  rules: *inputs
  needs: [build]
  script: [y]
"""),
    ("ac: `interruptible:` written INSIDE a quoted `if:` is not the job's key", True, """
.inputs: &inputs
  - if: '$CI_COMMIT_MESSAGE =~ /interruptible: true/'
    interruptible: false
build:
  rules: *inputs
  script: [x]
e2e:
  rules: *inputs
  needs: [build]
  script: [y]
"""),
    # --- per-item anchors: a job PREPENDS its own guard, creating arms stay shared ----------
    ("ad: rules composed from per-item anchors — creating arms are the same shared items", True, """
.inputs: &inputs
  - &tag-rule
    if: '$CI_COMMIT_TAG'
  - &chg-rule
    changes: ["crates/**/*"]
build:
  interruptible: false
  rules: *inputs
  script: [x]
e2e:
  rules:
    - if: '$CI_PIPELINE_SOURCE == "merge_request_event"'
      when: never
    - *tag-rule
    - *chg-rule
  needs: [build]
  script: [y]
"""),
    ("ae: a rule-item alias that resolves to nothing", False, """
build:
  interruptible: false
  rules:
    - changes: ["crates/**/*"]
  script: [x]
e2e:
  rules:
    - *nosuch-rule
  needs: [build]
  script: [y]
"""),
    # --- `changes:` SUBSET: a dependent may narrow to what it actually reads (#367) -----------
    ("af: a narrowed changes: list that is a SUBSET of the needed job's list", True, """
.inputs: &inputs
  - &chg-rule
    changes: ["crates/**/*", "bench/**/*", "bundle.lock"]
build:
  interruptible: false
  rules: *inputs
  script: [x]
.judge: &judge
  - &judge-rule
    changes: ["crates/jack-dynmem/src/judge_child.rs", "bench/judge-qualify/**/*", "bundle.lock"]
judge:
  rules: *judge
  needs: [build]
  script: [y]
"""),
    ("ag: a changes: path the needed job's list does not cover", False, """
build:
  interruptible: false
  rules:
    - changes: ["docs/**/*"]
  script: [x]
judge:
  rules:
    - changes: ["crates/jack-tui/src/lib.rs"]
  needs: [build]
  script: [y]
"""),
]


def self_test():
    fails = 0
    with tempfile.TemporaryDirectory() as td:          # a tree with Cargo.toml at its root
        (Path(td) / "Cargo.toml").write_text("[workspace]\n")
        for label, want_ok, text in CASES:
            got_ok, _ = judge(text, label="synthetic", root=td)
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
    ok, lines = judge(path.read_text(), label=ci, root=root)
    for l in lines:
        print(l, file=(sys.stdout if ok else sys.stderr))
    sys.stdout.flush()
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
