#!/usr/bin/env python3
"""Migrate the open GitLab issues of this repo to GitHub issues (#709 phase 4).

    python3 -I ops/github/migrate-issues.py EXPORT.json --map MAP.json [--dry-run]
    python3 -I ops/github/migrate-issues.py --self-test

EXPORT is a JSON export of the OPEN GitLab issues with their notes, produced by the supervisor with
their own GitLab credentials — this tool never calls GitLab. Shape:

    {"issues": [ {"iid": 12, "title": "...", "description": "...", "labels": ["state::ready"],
                  "state": "opened", "author": "alice", "created_at": "2026-01-02T03:04:05Z",
                  "notes": [ {"author": "bob", "created_at": "...", "body": "..."} ]} ]}

A bare list of issues is accepted too. `id` is accepted for `iid`, and `body` for `description`.

WHAT IT DOES, in three phases, because a reference to a LATER issue cannot be resolved until that
issue exists:

  1. create   every in-scope issue, with `#N` references rewritten through the mapping as far as it
              is known;
  2. fix      re-send the body of any issue that held a forward reference, now that the mapping is
              complete, via `gh issue edit --body-file`;
  3. notes    post each note as a comment, in chronological order, each prefixed with the original
              author and date.

MAP is the gitlab iid -> github number map. It is written ATOMICALLY after every create (temp +
rename), so an interrupted run keeps its progress and a re-run resumes instead of duplicating. An
iid already in the map is skipped, which is the whole idempotency guarantee — it is a claim about
the map, so never hand-edit it to "retry" an issue.

SCRUB — a migrated issue whose text names an internal IP, host, local path or private name is NOT
created; it is listed for manual review instead. The deny patterns are taken from the publish gate's
own class (`conformance/gates/ip-fixtures/scan.py`, the same family `ops/publish-gate.sh` enforces),
imported by path rather than copied, so the two cannot drift. A belt adds the org host read at
runtime from the credential file and the org name from the remote; an unavailable belt is REPORTED
and never silently passes as clean, but it does not refuse on its own — the class decides. A scrub
that cannot load its pattern is fatal, because a scrub that cannot run must not be green.

CLOSED issues are never touched. Labels are filtered to the ones GitHub actually has (create the set
first with ops/github/gh-labels.sh); the dropped ones are reported, since `gh issue create -l` fails
outright on an unknown label.

Auth is the caller's `gh` login. No token is read or written. Stdlib only; `--self-test` is offline
and drives a stub in place of `gh`.

TWO TARGETS. By default the run is the PUBLIC move: scrub on, no repo flag (the tool runs in the
repo it writes to). `--target-internal` is the second move, for the issues the scrub refuses: the
scrub is SKIPPED entirely and every call carries `-R ihubanov/jack-internal`, so the internal
research issues travel unredacted. The two must never share a map — an iid already in the public map
is skipped, so a shared map would silently drop the whole internal run. The map therefore defaults
differently per mode, and asking for the public default map in internal mode is an INPUT ERROR
rather than a quiet surprise. Skipping the scrub also skips loading its pattern, so an internal run
does not depend on the scanner being present.

Exit codes: 0 all created (or a dry run) | 1 some issue(s) refused for scrub | 2 bad input or scrub
unavailable | 5 gh failed outright.
"""
import contextlib
import datetime
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)          # `-I` drops the script dir from sys.path
import ghlib as G                  # noqa: E402  (after the path fix, by necessity)

ROOT = os.path.dirname(os.path.dirname(HERE))
SCAN_PY = os.path.join(ROOT, "conformance", "gates", "ip-fixtures", "scan.py")

EXIT_OK = 0
EXIT_REFUSED = 1
EXIT_INPUT = 2
EXIT_GH = 5

INTERNAL_REPO = "ihubanov/jack-internal"
PUBLIC_MAP = os.path.join(ROOT, "gitlab-issue-map.json")
INTERNAL_MAP = os.path.join(ROOT, "gitlab-issue-map.internal.json")

# A `#N` reference. The lookbehind skips the second `#` of a `##11` heading; the trailing `\b` skips
# `#12a`. `owner/repo#11` IS rewritten, because the number is stale after a move — but an unmapped
# number is always left exactly as it was.
REF = re.compile(r"(?<!#)#(\d+)\b")


# -- input ---------------------------------------------------------------------------------------
def load_export(path):
    """-> list of issue dicts. Raises ValueError on anything unusable rather than guessing."""
    with open(path) as fh:
        raw = json.load(fh)
    issues = raw.get("issues") if isinstance(raw, dict) else raw
    if not isinstance(issues, list):
        raise ValueError("export has no issue list (expected {'issues': [...]} or a bare list)")
    out = []
    for i, iss in enumerate(issues):
        if not isinstance(iss, dict):
            raise ValueError("issue #%d is not an object" % i)
        iid = iss.get("iid", iss.get("id"))
        try:
            iid = int(iid)
        except (TypeError, ValueError):
            raise ValueError("issue #%d has no usable iid (%r)" % (i, iid))
        out.append(dict(iss, iid=iid,
                        title=iss.get("title") or "",
                        description=iss.get("description") or iss.get("body") or "",
                        labels=[str(l) for l in (iss.get("labels") or [])],
                        notes=list(iss.get("notes") or [])))
    return out


def load_map(path):
    try:
        with open(path) as fh:
            raw = json.load(fh)
    except FileNotFoundError:
        return {}
    if not isinstance(raw, dict):
        raise ValueError("map file is not an object")
    return {int(k): int(v) for k, v in raw.items()}


def save_map(path, mapping):
    """Atomic: a half-written map is what makes a re-run duplicate. 0600 like the rest of ops' state."""
    d = os.path.dirname(os.path.abspath(path)) or "."
    os.makedirs(d, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=d, prefix=".map-")
    try:
        with os.fdopen(fd, "w") as fh:
            json.dump({str(k): mapping[k] for k in sorted(mapping)}, fh, indent=2, sort_keys=True)
            fh.write("\n")
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


# -- scrub ---------------------------------------------------------------------------------------
def load_redaction():
    """The publish gate's own REDACTION class, imported so the two lists cannot drift."""
    if not os.path.exists(SCAN_PY):
        raise ValueError("the scrub pattern is unavailable: %s is missing" % SCAN_PY)
    spec = importlib.util.spec_from_file_location("_ipf_scan", SCAN_PY)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    for label, pattern in mod.CATS:
        if label == "REDACTION":
            return pattern
    raise ValueError("no REDACTION class in %s" % SCAN_PY)


def org_name():
    """The org half of the belt, from the remote. None when it cannot be read."""
    try:
        out = subprocess.run(["git", "remote", "get-url", "origin"],
                             capture_output=True, text=True, timeout=20)
    except (OSError, subprocess.SubprocessError):
        return None
    url = (out.stdout or "").strip()
    if out.returncode != 0 or not url:
        return None
    m = re.search(r"[/:]([^/:]+)/[^/]+?(?:\.git)?$", url)
    return m.group(1) if m else None


def org_host():
    """The org-host half of the belt, read at runtime and never baked into this source."""
    path = os.path.expanduser("~/.git-credentials")
    try:
        with open(path) as fh:
            for line in fh:
                m = re.search(r"@([^/@\s]+)", line)
                if m and re.search(r"gitlab|^gl-", m.group(1)):
                    return m.group(1)
    except OSError:
        return None
    return None


class Scrub:
    """The refusal test. `hits` is what a caller lists for manual review."""

    def __init__(self, pattern, extra=()):
        self.pattern = pattern
        self.extra = [e for e in extra if e]

    def hits(self, text):
        found = [m.group(0) for m in self.pattern.finditer(text or "")]
        for value in self.extra:
            for m in re.finditer(re.escape(value), text or ""):
                found.append(m.group(0))
        return found


def issue_text(issue):
    """Everything a migration would publish for this issue, so the scrub sees all of it."""
    parts = [issue["title"], issue["description"]]
    for note in issue["notes"]:
        parts.append(note.get("body") or "")
    return "\n".join(parts)


# -- rewrite -------------------------------------------------------------------------------------
def rewrite(text, mapping):
    """Point every mapped `#N` at its GitHub number. Unmapped references are left alone."""
    return REF.sub(lambda m: "#%d" % mapping[int(m.group(1))]
                   if int(m.group(1)) in mapping else m.group(0), text or "")


def unresolved(text, mapping):
    return any(int(m.group(1)) not in mapping for m in REF.finditer(text or ""))


def note_body(note, mapping):
    """A note as a comment: author and date first, so provenance survives the move."""
    who = note.get("author") or "unknown"
    when = note.get("created_at") or ""
    head = "**@%s%s**" % (who, (" — %s" % when) if when else "")
    body = rewrite(note.get("body") or "", mapping)
    return "%s\n\n%s\n" % (head, body)


# -- the transport -------------------------------------------------------------------------------
class LiveGh:
    """The real `gh`. One whitelist of calls, no shell, no token on a command line."""

    def __init__(self, repo=None):
        # `-R` is only carried for the internal move: the public move runs in the repo it writes to,
        # exactly like the other tools, so it needs no flag.
        self.repo = repo

    def _argv(self, args):
        return ["gh"] + list(args) + (["-R", self.repo] if self.repo else [])

    def run(self, *args):
        argv = self._argv(args)
        try:
            out = subprocess.run(argv, capture_output=True, text=True, timeout=120)
        except (OSError, subprocess.SubprocessError) as exc:
            raise G.GhError("gh %s failed: %s" % (" ".join(args), exc))
        if out.returncode != 0:
            raise G.GhError("gh %s exited %d: %s"
                            % (" ".join(args), out.returncode, (out.stderr or "").strip()[:400]))
        return out.stdout

    def labels(self):
        raw = self.run("label", "list", "--limit", "500", "--json", "name")
        return {l.get("name") for l in json.loads(raw or "[]")}

    def create(self, title, body, labels):
        args = ["issue", "create", "--title", title, "--body-file", "-"]
        for name in labels:
            args += ["--label", name]
        out = self.run_writing(args, body)
        m = re.search(r"/issues/(\d+)\s*$", out or "")
        if not m:
            raise G.GhError("could not read the new issue number from %r" % (out or "")[:200])
        return int(m.group(1))

    def run_writing(self, args, body):
        argv = self._argv(args)
        try:
            out = subprocess.run(argv, input=body, capture_output=True, text=True, timeout=120)
        except (OSError, subprocess.SubprocessError) as exc:
            raise G.GhError("gh %s failed: %s" % (" ".join(args), exc))
        if out.returncode != 0:
            raise G.GhError("gh %s exited %d: %s"
                            % (" ".join(args), out.returncode, (out.stderr or "").strip()[:400]))
        return out.stdout

    def edit_body(self, number, body):
        self.run_writing(["issue", "edit", str(number), "--body-file", "-"], body)

    def comment(self, number, body):
        self.run_writing(["issue", "comment", str(number), "--body-file", "-"], body)


# -- the run -------------------------------------------------------------------------------------
def select(issues, mapping, scrub):
    """-> (todo, refused, skipped_closed). Pure: every decision is taken before any write.

    `scrub` is None for the internal target — nothing is refused there, because the internal repo is
    where the unredacted text is wanted in the first place.
    """
    todo, refused, closed = [], [], []
    seen = set()
    for issue in issues:
        if issue.get("state", "opened") != "opened":
            closed.append(issue)
            continue
        if issue["iid"] in seen:
            continue
        seen.add(issue["iid"])
        if issue["iid"] in mapping:
            continue
        hits = [] if scrub is None else scrub.hits(issue_text(issue))
        (refused if hits else todo).append((issue, sorted(set(hits))))
    return todo, refused, closed


def migrate(issues, mapping, scrub, gh, say, dry=False):
    """-> (created, refused, dropped_labels, gh_failed). Creates, fixes forward refs, posts notes."""
    todo, refused, closed = select(issues, mapping, scrub)
    dropped = []
    try:
        have = set() if dry else gh.labels()
    except G.GhError as exc:
        say("labels could not be listed (%s) — passing none" % exc)
        have = set()

    keeping = []
    for issue, hits in todo:
        unknown = [l for l in issue["labels"] if l not in have and not dry]
        if unknown:
            dropped.extend((issue["iid"], l) for l in unknown)
        keeping.append((issue, [l for l in issue["labels"] if l in have or dry]))

    created, forward = [], []
    for issue, labels in keeping:
        body = rewrite(issue["description"], mapping)
        if dry:
            say("CREATE iid=%d title=%r labels=%s notes=%d"
                % (issue["iid"], issue["title"], labels, len(issue["notes"])))
            created.append(issue)
            continue
        number = gh.create(issue["title"], body, labels)
        mapping[issue["iid"]] = number
        save_map(gh.map_path, mapping)
        created.append(issue)
        say("created iid=%d -> #%d %r" % (issue["iid"], number, issue["title"]))
        if unresolved(issue["description"], mapping):
            forward.append(issue)

    if not dry:
        # Phase 2 — forward references, resolved now that the mapping is complete.
        for issue in forward:
            gh.edit_body(mapping[issue["iid"]], rewrite(issue["description"], mapping))
            say("fixed forward reference(s) in #%d" % mapping[issue["iid"]])

        # Phase 3 — notes, chronological, provenance preserved.
        for issue in created:
            number = mapping[issue["iid"]]
            for note in sorted(issue["notes"], key=lambda n: (n.get("created_at") or "",
                                                              n.get("id") or 0)):
                if not (note.get("body") or "").strip():
                    continue
                gh.comment(number, note_body(note, mapping))
            if issue["notes"]:
                say("posted %d note(s) on #%d" % (len(issue["notes"]), number))

    return created, refused, dropped, closed


def report(refused, dropped, closed, say):
    for issue, hits in refused:
        say("REFUSED iid=%d %r — internal value(s): %s"
            % (issue["iid"], issue["title"], ", ".join(hits)))
    for iid, label in dropped:
        say("dropped label %r on iid=%d — GitHub has no such label (create it, or add it back)"
            % (label, iid))
    if refused:
        say("%d issue(s) need manual review; re-run once the text is redacted." % len(refused))
    if closed:
        say("%d closed issue(s) untouched." % len(closed))


def main(argv):
    dry = "--dry-run" in argv
    internal = "--target-internal" in argv
    args = [a for a in argv if not a.startswith("-")]
    if not args:
        print("usage: migrate-issues.py EXPORT.json [--map MAP.json] [--target-internal] "
              "[--dry-run] | --self-test", file=sys.stderr)
        return EXIT_INPUT
    export_path = args[0]
    map_path = args[1] if len(args) > 1 else (INTERNAL_MAP if internal else PUBLIC_MAP)

    # The two moves must not share a map: an iid already in the map is SKIPPED, so a public-mapped
    # iid would be silently dropped from an internal run (and the reverse), and nothing would go red.
    public = os.path.abspath(PUBLIC_MAP)
    internal_map = os.path.abspath(INTERNAL_MAP)
    if internal and os.path.abspath(map_path) == public:
        print("migrate-issues: --target-internal must not use the public map (%s); the internal run "
              "would skip every iid the public run already recorded" % PUBLIC_MAP, file=sys.stderr)
        return EXIT_INPUT
    if not internal and os.path.abspath(map_path) == internal_map:
        print("migrate-issues: the public target must not use the internal map (%s); it would skip "
              "every iid the internal run already recorded" % INTERNAL_MAP, file=sys.stderr)
        return EXIT_INPUT

    try:
        # Internal skips the scrub, because the internal repo is where the unredacted text belongs —
        # so it also skips loading the pattern, and cannot fail on a missing scanner.
        scrub = None if internal else Scrub(load_redaction(), [org_host(), org_name()])
        issues = load_export(export_path)
        mapping = load_map(map_path)
    except (OSError, ValueError) as exc:
        print("migrate-issues: %s" % exc, file=sys.stderr)
        return EXIT_INPUT

    gh = LiveGh(repo=INTERNAL_REPO if internal else None)
    gh.map_path = map_path
    if internal:
        print("targeting %s (separate map: %s); scrub skipped" % (INTERNAL_REPO, map_path))
    out = []
    say = out.append
    try:
        created, refused, dropped, closed = migrate(issues, mapping, scrub, gh, say, dry=dry)
    except G.GhError as exc:
        for line in out:
            print(line)
        print("migrate-issues: %s" % exc, file=sys.stderr)
        return EXIT_GH
    except OSError as exc:
        # A map write that fails AFTER a create is the dangerous one: the issue exists but is not
        # recorded, so a re-run would duplicate it. Say so instead of dying on a bare traceback.
        for line in out:
            print(line)
        print("migrate-issues: could not write the map (%s) — the LAST create may not be recorded; "
              "check %s against the repo before re-running" % (exc, map_path), file=sys.stderr)
        return EXIT_INPUT
    for line in out:
        print(line)
    report(refused, dropped, closed, print)
    if dry:
        print("%d would be created, %d refused (dry run; map untouched)." % (len(created),
                                                                           len(refused)))
    return EXIT_REFUSED if refused else EXIT_OK


# -- self-test -----------------------------------------------------------------------------------
FIXTURES = os.path.join(HERE, "fixtures")


class StubGh:
    """Records the same argv shape a live call makes; issues numbers upward from 100."""

    def __init__(self, have=("by-jack", "state::ready", "state::in-progress", "bug"), broken=None):
        self.calls = []
        self.existing = set(have)
        self.next = 100
        self.broken = broken
        self.map_path = os.path.join(tempfile.mkdtemp(prefix="mmap-"), "map.json")

    def _log(self, kind, payload=None):
        self.calls.append((kind, payload))

    def labels(self):
        self._log("labels")
        return set(self.existing)

    def create(self, title, body, labels):
        self._log("create", {"title": title, "body": body, "labels": list(labels)})
        if "boom" in title:
            raise G.GhError("stub: boom")
        number = self.next
        self.next += 1
        return number

    def edit_body(self, number, body):
        self._log("edit", {"number": number, "body": body})

    def comment(self, number, body):
        self._log("comment", {"number": number, "body": body})

    def kinds(self, kind):
        return [p for k, p in self.calls if k == kind]


def self_test():
    fails = 0
    quiet = []

    def check(name, ok, detail=""):
        nonlocal fails
        print("  %s %s" % ("ok  " if ok else "FAIL", name))
        if not ok:
            fails += 1
            if detail:
                print("       %s" % detail)

    def fixture(name):
        with open(os.path.join(FIXTURES, name + ".json")) as fh:
            return json.load(fh)

    # ---- the rewrite itself
    m = {11: 201, 12: 202}
    check("a mapped reference is rewritten", rewrite("see #11", m) == "see #201", rewrite("see #11", m))
    check("an unmapped reference is left alone", rewrite("see #99", m) == "see #99")
    check("a heading is not a reference", rewrite("## heading", m) == "## heading")
    check("a numbered heading keeps one hash", rewrite("##11 heading", m) == "##11 heading",
          rewrite("##11 heading", m))
    check("a path suffix is not a reference", rewrite("/issues/11", m) == "/issues/11")
    check("a cross-repo reference IS rewritten", rewrite("owner/repo#11", m) == "owner/repo#201",
          rewrite("owner/repo#11", m))
    check("trailing word chars keep it from matching", rewrite("#11a", m) == "#11a")
    check("the rewrite is global, not first-only", rewrite("#11 #12", m) == "#201 #202")
    check("a note carries its author and date", "**@bob — 2026-01-02T03:04:05Z**" in
          note_body({"author": "bob", "created_at": "2026-01-02T03:04:05Z", "body": "hi"}, m))

    # ---- scrub
    scrub = Scrub(load_redaction(), ["gl-dcnf-rwn.example", "dreamteam"])
    check("a clean issue is not refused", scrub.hits("the fold writes a receipt") == [])
    check("an RFC1918 address is caught", scrub.hits("on 10.1.2.3") != [])
    check("an internal host SHAPE is caught with no belt", scrub.hits("at gl-somewhere.example") != [])
    check("the belt host is caught", scrub.hits("at gl-dcnf-rwn.example") != [])
    check("the belt org name is caught", scrub.hits("in dreamteam/jack") != [])
    check("a local absolute path is caught", scrub.hits("in /home/alice/x") != [])
    check("notes are part of the scrubbed text",
          scrub.hits(issue_text({"title": "t", "description": "d",
                                 "notes": [{"body": "at 10.0.0.1"}]})) != [])

    # ---- a clean run end to end
    issues = fixture("export-basic")["issues"]
    gh = StubGh()
    created, refused, dropped, closed = migrate(issues, {}, scrub, gh, quiet.append)
    check("every open, unrefused issue is created", len(created) == 3, str(len(created)))
    check("closed issues are not created", len(closed) == 1 and len(gh.kinds("create")) == 3,
          str(closed))
    check("the title is preserved", gh.kinds("create")[0]["title"] == "ready thing",
          str(gh.kinds("create")[0]["title"]))
    check("a backward reference is rewritten at create time",
          "#100" in gh.kinds("create")[1]["body"], str(gh.kinds("create")[1]["body"]))
    check("a forward reference is fixed afterwards, not left dangling",
          any("#101" in e["body"] for e in gh.kinds("edit")), str(gh.kinds("edit")))
    check("state:: labels are preserved", "state::ready" in gh.kinds("create")[0]["labels"],
          str(gh.kinds("create")[0]["labels"]))
    check("notes arrive as comments in chronological order",
          [c["body"].split("\n")[0] for c in gh.kinds("comment")] ==
          ["**@bob — 2026-01-02T03:04:05Z**", "**@carol — 2026-01-03T03:04:05Z**"],
          str([c["body"][:40] for c in gh.kinds("comment")]))
    check("notes land on the right issue", [c["number"] for c in gh.kinds("comment")] == [100, 100],
          str([c["number"] for c in gh.kinds("comment")]))
    check("a reference inside a note is rewritten too",
          "#100" in "".join(c["body"] for c in gh.kinds("comment")))

    # ---- the map
    saved = load_map(gh.map_path)
    check("the map records iid -> number", saved == {11: 100, 12: 101, 14: 102}, str(saved))

    # ---- idempotency
    gh2 = StubGh()
    quiet.clear()
    created2, refused2, _, _ = migrate(issues, dict(saved), scrub, gh2, quiet.append)
    check("a re-run creates nothing", gh2.kinds("create") == [], str(gh2.kinds("create")))
    check("a re-run posts no duplicate notes", gh2.kinds("comment") == [], str(gh2.kinds("comment")))
    check("a re-run reports nothing refused", not refused2 and created2 == [])

    # ---- refusals
    gh3 = StubGh()
    quiet.clear()
    dirty = fixture("export-dirty")["issues"]
    created3, refused3, _, _ = migrate(dirty, {}, scrub, gh3, quiet.append)
    check("an issue with an internal host is refused", [r[0]["iid"] for r in refused3] == [21],
          str([r[0]["iid"] for r in refused3]))
    check("a refused issue is not created", accepted_iids(gh3) == [22], str(accepted_iids(gh3)))
    check("the refusal names what it found",
          any(h.startswith("gl-") for h in refused3[0][1])
          and any(h.startswith("/home/") for h in refused3[0][1]), str(refused3[0][1]))
    check("a refused issue is not mapped", 21 not in load_map(gh3.map_path),
          str(load_map(gh3.map_path)))

    # ---- internal target: the same dirty issues must go through, unredacted
    gh3i = StubGh()
    quiet.clear()
    created3i, refused3i, _, _ = migrate(dirty, {}, None, gh3i, quiet.append)
    check("--target-internal creates what the scrub refused",
          accepted_iids(gh3i) == [21, 22], str(accepted_iids(gh3i)))
    check("--target-internal refuses nothing", refused3i == [], str(refused3i))
    check("the internal run maps the internal iid", 21 in load_map(gh3i.map_path),
          str(load_map(gh3i.map_path)))

    # ---- the repo flag: carried on every call for internal, on none for public
    argv_internal = LiveGh(repo=INTERNAL_REPO)._argv(["issue", "create"])
    argv_public = LiveGh()._argv(["issue", "create"])
    check("internal calls carry -R", argv_internal[-2:] == ["-R", INTERNAL_REPO], str(argv_internal))
    check("public calls carry no -R", "-R" not in argv_public, str(argv_public))

    # ---- the two moves must not share a map
    exported = os.path.join(tempfile.mkdtemp(prefix="mexp2-"), "e.json")
    with open(exported, "w") as fh:
        json.dump({"issues": []}, fh)
    quiet.clear()
    rc = main([exported, PUBLIC_MAP, "--target-internal"])
    check("internal mode rejects the public map", rc == EXIT_INPUT, "rc=%d" % rc)
    rc2 = main([exported, INTERNAL_MAP])
    check("public mode rejects the internal map", rc2 == EXIT_INPUT, "rc=%d" % rc2)
    # A map that is neither default is allowed either way — the guard is about the known pair.
    other = os.path.join(tempfile.mkdtemp(prefix="mother-"), "other.json")
    with open(other, "w") as fh:
        json.dump({}, fh)
    rc3 = main([exported, other, "--target-internal", "--dry-run"])
    check("a custom map is accepted in internal mode", rc3 == EXIT_OK, "rc=%d" % rc3)

    # ---- main must actually WIRE the repo in; asserting _argv alone would miss a wiring bug
    real_gh = globals()["LiveGh"]
    recorded, assigned = [], []

    class _Rec(real_gh):
        def __init__(self, repo=None):
            super().__init__(repo=repo)
            recorded.append(repo)
            self._map = None

        # `main` assigns map_path AFTER constructing the transport, so a plain attribute would
        # record only this class's own default and never what main actually chose.
        @property
        def map_path(self):
            return self._map

        @map_path.setter
        def map_path(self, value):
            self._map = value
            assigned.append(value)

    def through_main(argv):
        """main prints through its own local list, so capture stdout rather than reusing `quiet`."""
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = main(argv)
        return rc, buf.getvalue()

    try:
        globals()["LiveGh"] = _Rec
        through_main([exported, other, "--target-internal", "--dry-run"])
        through_main([exported, other, "--dry-run"])

        # The default map must differ per mode. With no --map, internal must land on the internal
        # map — an explicit-map guard test alone would not notice the default being shared.
        assigned.clear()
        through_main([exported, "--target-internal", "--dry-run"])
        through_main([exported, "--dry-run"])
        check("internal defaults to the internal map",
              [os.path.abspath(p) for p in assigned] == [os.path.abspath(INTERNAL_MAP),
                                                         os.path.abspath(PUBLIC_MAP)],
              str([os.path.basename(p) for p in assigned]))

        # ...and main itself must pass no scrub in internal mode: the dirty fixture, which refuses
        # in public mode, has to be created here.
        dirty_path = os.path.join(FIXTURES, "export-dirty.json")
        rc_dirty, said = through_main([dirty_path, other, "--target-internal", "--dry-run"])
        check("internal mode creates what public refuses, through main",
              rc_dirty == EXIT_OK and said.count("CREATE") == 2, "rc=%d %r" % (rc_dirty, said))
        hurt, _ = through_main([dirty_path, other, "--dry-run"])
        check("public mode still refuses it through main", hurt == EXIT_REFUSED, "rc=%d" % hurt)
    finally:
        globals()["LiveGh"] = real_gh
    check("internal mode wires the internal repo into the transport",
          recorded[:2] == [INTERNAL_REPO, None], str(recorded[:2]))

    # ---- label filtering
    gh4 = StubGh()
    quiet.clear()
    _, _, dropped4, _ = migrate(fixture("export-unknown-label")["issues"], {}, scrub, gh4,
                                quiet.append)
    check("an unknown label is dropped and reported", dropped4 == [(31, "nope")], str(dropped4))
    check("the known label still goes on", gh4.kinds("create")[0]["labels"] == ["bug"],
          str(gh4.kinds("create")[0]["labels"]))

    # ---- dry run
    gh5 = StubGh()
    quiet.clear()
    created5, _, _, _ = migrate(issues, {}, scrub, gh5, quiet.append, dry=True)
    check("--dry-run writes nothing", gh5.kinds("create") == [] and gh5.kinds("comment") == [],
          str(gh5.calls))
    check("--dry-run still prints every issue it would create", len(quiet) == 3,
          str(len(quiet)))
    check("--dry-run reports what it would create", len(created5) == 3)
    check("--dry-run leaves the map alone", not os.path.exists(gh5.map_path))

    # ---- gh failure surfaces
    gh6 = StubGh()
    quiet.clear()
    try:
        migrate([{"iid": 40, "title": "boom", "description": "", "labels": [], "notes": []}],
                {}, scrub, gh6, quiet.append)
        failed = False
    except G.GhError:
        failed = True
    check("a gh failure is raised, not swallowed", failed)

    # ---- an unwritable map surfaces as OSError, not a traceback
    gh7 = StubGh()
    blocker = os.path.join(tempfile.mkdtemp(prefix="munw-"), "blocker")
    with open(blocker, "w") as fh:
        fh.write("a file where a directory is needed\n")
    gh7.map_path = os.path.join(blocker, "map.json")
    quiet.clear()
    try:
        migrate([{"iid": 41, "title": "t", "description": "", "labels": [], "notes": []}],
                {}, scrub, gh7, quiet.append)
        unwritable = False
    except OSError:
        unwritable = True
    check("an unwritable map raises OSError (a dropped map must not be silent)", unwritable)

    # ---- a bare list export is accepted
    path = os.path.join(tempfile.mkdtemp(prefix="mexp-"), "bare.json")
    with open(path, "w") as fh:
        json.dump([{"iid": 50, "title": "bare"}], fh)
    check("a bare list is a valid export", len(load_export(path)) == 1)

    # ---- input errors
    bad = os.path.join(tempfile.mkdtemp(prefix="mbad-"), "bad.json")
    for name, payload in (("no iid", [{"title": "x"}]), ("not a list", {"nope": 1})):
        with open(bad, "w") as fh:
            json.dump(payload, fh)
        try:
            load_export(bad)
            ok = False
        except ValueError:
            ok = True
        check("%s is rejected" % name, ok)

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: refs rewritten (heads/paths/unmapped untouched); scrub refuses IP, host, "
          "path and private name and lists them; notes keep author and date in order; the map is "
          "idempotent and its write failure is loud; unknown labels drop visibly; --dry-run writes "
          "nothing; gh failures raise; --target-internal skips the scrub, carries -R, defaults to "
          "its own map and refuses to share the public one.")
    return 0


def accepted_iids(gh):
    """The iids this run actually created — only an accepted issue reaches the map."""
    try:
        return sorted(load_map(gh.map_path))
    except (OSError, ValueError):
        return []


if __name__ == "__main__":
    if "--self-test" in sys.argv[1:]:
        raise SystemExit(self_test())
    if "-h" in sys.argv[1:] or "--help" in sys.argv[1:]:
        print("usage: migrate-issues.py EXPORT.json --map MAP.json [--dry-run] | --self-test")
        raise SystemExit(EXIT_OK)
    raise SystemExit(main(sys.argv[1:]))
