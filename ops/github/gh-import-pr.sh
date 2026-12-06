#!/usr/bin/env bash
# Contributor PR import: a MERGED PR on the public product repo becomes a PR on the internal repo
# (#709 phase 3, step 2 of the cutover).
#
#   ops/github/gh-import-pr.sh <public-pr-number>            # import it as an internal PR
#   ops/github/gh-import-pr.sh <public-pr-number> --dry-run   # print the plan, write nothing
#   ops/github/gh-import-pr.sh --self-test                    # every branch, offline
#
# WHY THIS EXISTS: the fleet develops in ihubanov/jack-internal, and the clean product tree is
# auto-exported to ihubanov/jack. Contributors open PRs on the public repo, where they cannot see
# internal files. This applies a merged contributor PR to the FULL internal tree so it goes through
# the full internal CI — which is the point: the public tree cannot run the jobs that need internal
# fixtures, and a change is not proven until those have run.
#
# WHAT IT GUARANTEES:
#   * the patch is applied to the internal tree, but only if every path it touches EXISTS IN THE
#     PRODUCT TREE — a contributor cannot have edited an internal-only file, so a patch naming one
#     is a signal the PR was built somewhere else and is REFUSED rather than half-applied
#   * the contributor keeps the authorship: their commit identity rides as a `Co-authored-by:`
#     trailer on the import commit, and the body credits the source PR
#   * the title stays `Relates to #N: …` with N MAPED to the internal issue through the issue map
#     (a public number is meaningless internally), never `Closes` — GitHub auto-closes on all three
#     of title/body/commit, so the architect keeps the closure (#709 §10)
#   * the PR is labelled `by-jack`, so the supervisor's merge gate owns it after internal CI
#   * IDEMPOTENT: an already-imported PR is skipped, by a state file AND by scanning the internal
#     repo for the marker line, so losing the state file does not duplicate
#
# The script runs INSIDE a jack-internal checkout (the repo it imports into), like the other ops
# tools run in the repo they supervise. Only reads cross to the public repo, and they carry an
# explicit `-R`, because that is the one place the two repos differ.
#
# Exit codes: 0 imported or already imported | 1 refused | 2 input error | 5 gh failed
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 - "$HERE" "$@" <<'PY'
import json, os, re, shutil, subprocess, sys, tempfile

HERE = sys.argv[1]
sys.path.insert(0, HERE)
import ghlib as G

PUBLIC = "ihubanov/jack"
INTERNAL = "ihubanov/jack-internal"
STATE = os.path.join(os.path.dirname(os.path.dirname(HERE)), "gh-import-state.json")

EXIT_INPUT = 2

FIELDS = "number,state,title,body,author,mergedAt,mergeCommit,baseRefName,headRefOid,url,commits"

# Copied from the public PR so the internal one is reconstructible from itself.
MARKER = "Imported from %s#%%d." % PUBLIC
REF = re.compile(r"(?i)\brelates\s+to\s+#(\d+)")

# A diff line naming a path. `+++ b/p` and `--- a/p`, plus the rename target, are the only places a
# path appears; `/dev/null` is a delete or a create and is not a path.
PATH_LINE = re.compile(r"^(?:\+\+\+ b/|--- a/|rename to )(.+)$")


def marker(number):
    return MARKER % number


def diff_paths(patch):
    """Every path the patch adds, changes, deletes or renames. Deletes are included on purpose: a
    delete of a path the product tree still has is legitimate, a delete of one it does not is not."""
    out = []
    for line in patch.splitlines():
        m = PATH_LINE.match(line)
        if m and m.group(1) != "/dev/null":
            out.append(m.group(1).strip())
    return sorted(set(p for p in out if p))


def foreign(paths, tree):
    """Paths absent from the product tree. `tree` is the public repo's file list."""
    return sorted(p for p in paths if p not in tree)


def mapped_title(title, pub_map, intl_map):
    """-> (title with the issue number translated, internal number) or raises ValueError.

    The public map is gitlab-iid -> PUBLIC github number, so it is inverted to get the iid back;
    the internal map then gives that iid's INTERNAL github number. A number in neither is refused:
    the internal PR would otherwise point at a public number nobody there can open.
    """
    m = REF.search(title or "")
    if not m:
        raise ValueError("the title carries no 'Relates to #N' (%r)" % (title or ""))
    public_no = int(m.group(1))
    iids = [iid for iid, num in pub_map.items() if int(num) == public_no]
    if not iids:
        raise ValueError("public issue #%d is not in the public issue map" % public_no)
    internal = [intl_map.get(iid) for iid in iids if intl_map.get(iid)]
    if not internal:
        raise ValueError("public issue #%d maps to gitlab iid %s, which has no internal issue"
                         % (public_no, iids[0]))
    return REF.sub("Relates to #%d" % internal[0], title), internal[0]


def import_body(pr, internal_no):
    """The contributor's body, credited and marked. The trailer carries authorship on the commit,
    so the body says where this came from rather than duplicating the name."""
    author = (pr.get("author") or {}).get("login") or "unknown"
    parts = [marker(pr["number"]),
             "Imported from %s by @%s (%s)." % (pr.get("url") or "?", author, "public PR"),
             "",
             (pr.get("body") or "").strip(),
             "",
             "---",
             "Internal issue: #%d. Applied to the full tree; the full internal CI is the proof." % internal_no]
    return "\n".join(parts).strip() + "\n"


def co_author(pr):
    """A real `Co-authored-by:` TRAILER from the PR's own commits, so authorship survives the
    rebase and the contributor is credited on the internal commit. The login fallback is used when
    GitHub exposes no email (private profile). The trailer prefix is part of the returned line on
    purpose: a bare `Name <email>` in the body is inert, only the prefixed form is a trailer."""
    for c in pr.get("commits") or []:
        for a in c.get("authors") or []:
            if (a.get("email") or "").strip():
                return "Co-authored-by: %s <%s>" % (
                    a.get("name") or a.get("login") or "contributor", a["email"])
    login = (pr.get("author") or {}).get("login") or "contributor"
    return "Co-authored-by: %s <%s@users.noreply.github.com>" % (login, login)


# -- transport -----------------------------------------------------------------------------------
def pr_for_import(gh, number, key="import_pr"):
    """Parsed through `ghlib.parse_json`: a contributor's PR body is free text and may carry a raw
    control character (a tab or an ESC pasted in), which strict `json.loads` rejects."""
    return G.parse_json(gh._call(["pr", "view", str(number), "-R", PUBLIC, "--json", FIELDS], key),
                        "PR #%s" % number, want=dict)


def pr_diff(gh, number, key="import_diff"):
    return gh._call(["pr", "diff", str(number), "-R", PUBLIC], key)


def product_tree(gh, sha, key="product_tree"):
    """The public repo's file list at the merge head. `gh api` prints JSON text, so it is parsed
    here rather than assumed to be a dict. The path names PUBLIC explicitly: `{repo_path}` would
    spell in the internal repo, and this is the one call that must cross."""
    out = G.parse_json(
        gh._call(["api", "repos/%s/git/trees/%s?recursive=1" % (PUBLIC, sha)], key),
        "product tree at %s" % sha, want=dict)
    return {e["path"] for e in out.get("tree") or [] if e.get("type") == "blob"}


def find_imported(gh, number, key="internal_prs"):
    """The internal PR already carrying this marker, if any (open or merged)."""
    raw = gh._call(["pr", "list", "-R", INTERNAL, "--state", "all", "--limit", "200",
                    "--search", "in:body %s" % marker(number), "--json", "number,body,state"], key)
    want = marker(number)
    for pr in G.parse_json(raw, "search for %s" % want, want=list):
        if want in (pr.get("body") or ""):
            return pr
    return None


def state_path():
    return os.environ.get("IMPORT_STATE") or STATE


def load_state():
    """public number -> the internal PR it became. The map is a convenience; `find_imported` is the
    real guarantee, so a lost or hand-edited file costs a scan, not a duplicate."""
    try:
        with open(state_path()) as fh:
            return json.load(fh) or {}
    except (FileNotFoundError, json.JSONDecodeError):
        return {}


def save_state(number, url):
    """Atomic, 0600 — a half-written map is what makes a re-run duplicate."""
    path = state_path()
    st = load_state()
    st[str(number)] = url
    d = os.path.dirname(os.path.abspath(path)) or "."
    os.makedirs(d, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=d, prefix=".import-state-")
    with os.fdopen(fd, "w") as fh:
        json.dump(st, fh, indent=2, sort_keys=True)
        fh.write("\n")
    os.chmod(tmp, 0o600)
    os.replace(tmp, path)


# -- plan ----------------------------------------------------------------------------------------
def plan(pr, patch, tree, pub_map, intl_map, number):
    """-> (title, body, co_author) or raises ValueError with the refusal. Pure."""
    if (pr.get("state") or "").upper() != "MERGED":
        raise ValueError("PR #%d is %s, not MERGED — an unmerged PR can still change"
                         % (number, pr.get("state")))
    if not (pr.get("mergeCommit") or {}).get("oid"):
        raise ValueError("PR #%d reports no merge commit" % number)
    bad = foreign(diff_paths(patch), tree)
    if bad:
        raise ValueError("the patch touches %d path(s) absent from the product tree: %s"
                         % (len(bad), ", ".join(bad[:8])))
    title, internal_no = mapped_title(pr.get("title") or "", pub_map, intl_map)
    return title, import_body(pr, internal_no), co_author(pr)


# -- git -----------------------------------------------------------------------------------------
def load_map(path):
    """gitlab-iid -> github number, as migrate-issues.py writes it. Absent is an input error here:
    an empty map would silently refuse every PR with the same unmapped message."""
    try:
        with open(path) as fh:
            raw = json.load(fh)
    except FileNotFoundError:
        raise G.GhError("issue map %s not found (set PUBLIC_MAP / INTERNAL_MAP)" % path)
    if not isinstance(raw, dict):
        raise G.GhError("issue map %s is not an object" % path)
    return {int(k): int(v) for k, v in raw.items()}


def git(*args, cwd=None):
    out = subprocess.run(["git"] + list(args), cwd=cwd, capture_output=True, text=True)
    if out.returncode != 0:
        raise G.GhError("git %s failed: %s" % (" ".join(args), (out.stderr or "").strip()[:300]))
    return out.stdout


def apply_import(number, pr, patch, title, body, author_line, branch, dry_run, say):
    """Worktree -> apply -> commit credited -> push -> PR labelled by-jack."""
    base = pr.get("baseRefName") or "main"
    if dry_run:
        say("[dry-run] would branch %s from origin/%s, apply %d path(s), commit with '%s', push, "
            "and open a PR" % (branch, base, len(diff_paths(patch)), author_line))
        say("[dry-run] title: %s" % title)
        return None
    git("fetch", "origin", base, "--quiet")
    tmp = tempfile.mkdtemp(prefix="import-%d-" % number)
    try:
        git("worktree", "add", "-B", branch, tmp, "origin/%s" % base)
        patch_file = os.path.join(tmp, ".import.patch")
        with open(patch_file, "w") as fh:
            fh.write(patch)
        git("apply", "--3way", ".import.patch", cwd=tmp)
        os.unlink(patch_file)
        msg = "%s\n\n%s" % (title, author_line)
        git("add", "-A", cwd=tmp)
        git("commit", "-q", "-m", msg, cwd=tmp)
        git("push", "-q", "-u", "origin", branch, cwd=tmp)
    finally:
        git("worktree", "remove", "--force", tmp)
        shutil.rmtree(tmp, ignore_errors=True)
    url = G.Gh()._call(["pr", "create", "-R", INTERNAL, "--base", base, "--head", branch,
                        "--title", title, "--body", body], "created")
    G.Gh()._call(["pr", "edit", url.strip(), "-R", INTERNAL, "--add-label", "by-jack"], "labelled")
    return url.strip()


def run(number, dry_run, fixture=None, log=None, say=print, pub_map=None, intl_map=None):
    gh = G.Gh(fixture=fixture, log=log)
    pr = pr_for_import(gh, number)
    already = find_imported(gh, number)
    if already:
        say("SKIP: already imported as #%s (%s)" % (already.get("number"), already.get("state")))
        return G.EXIT_OK
    known = load_state().get(str(number))
    if known:
        say("SKIP: the import state records this PR as %s" % known)
        return G.EXIT_OK
    patch = pr_diff(gh, number)
    tree = product_tree(gh, pr.get("headRefOid") or "")
    pub_map = pub_map or load_map(os.environ.get("PUBLIC_MAP") or "gitlab-issue-map.json")
    intl_map = intl_map or load_map(os.environ.get("INTERNAL_MAP") or "gitlab-issue-map.internal.json")
    try:
        title, body, author_line = plan(pr, patch, tree, pub_map, intl_map, number)
    except ValueError as exc:
        say("REFUSED: %s" % exc)
        return G.EXIT_CHECKLIST
    say("importing %s -> %s" % (pr.get("url") or number, title))
    url = apply_import(number, pr, patch, title, body, author_line,
                       "import/pr-%d" % number, dry_run, say)
    if url:
        save_state(number, url)
        say("OPENED %s" % url)
    return G.EXIT_OK


# -- self-test -----------------------------------------------------------------------------------
def self_test(say=print):
    """Every refusal and the happy path, from recorded JSON. No network: `Gh` is fixture-driven."""
    fails = [0]

    def check(label, cond, detail=""):
        say(("ok    " if cond else "FAIL  ") + label + (("  <- " + detail) if not cond else ""))
        if not cond:
            fails[0] += 1

    # The records are a FILE, like the sibling tools' fixtures, so the shape under test is a
    # recorded gh payload rather than something only this test knows how to build.
    RECORDED = G.load_fixture("import-clean")
    PR, PATCH, TREE_RAW = RECORDED["pr"], RECORDED["diff"], RECORDED["tree"]
    TREE = {e["path"] for e in TREE_RAW["tree"] if e.get("type") == "blob"}
    PUBMAP, INTLMAP = {4: 33}, {4: 71}

    t, b, a = plan(PR, PATCH, TREE, PUBMAP, INTLMAP, 12)
    check("a clean merged PR plans; the issue number is TRANSLATED to the internal one",
          t == "Relates to #71: add a thing", t)
    check("the title says 'Relates to', never a closing keyword", not G.closing_hits(t) and
          not G.closing_hits(b), t)
    check("the body carries the marker and credits the contributor",
          marker(12) in b and "@contrib" in b, b)
    check("authorship rides as a Co-authored-by TRAILER from the commit",
          a == "Co-authored-by: Contrib <c@example.com>", a)

    for label, mut, needle in [
        ("an UNMERGED PR is refused", dict(state="OPEN"), "not MERGED"),
        ("a PR with no merge commit is refused", dict(mergeCommit={}), "no merge commit"),
        ("a patch touching a product-absent path is refused",
         dict(_patch="+++ b/internal/only.rs\n"), "absent from the product tree"),
        ("a title with no 'Relates to' is refused", dict(title="Add a thing"), "no 'Relates to"),
        ("an unmapped public issue is refused", dict(title="Relates to #99: x"), "not in the public"),
    ]:
        p = dict(PR, **{k: v for k, v in mut.items() if not k.startswith("_")})
        patch = mut.get("_patch", PATCH)
        try:
            plan(p, patch, TREE, PUBMAP, INTLMAP, 12)
            check(label, False, "no refusal")
        except ValueError as exc:
            check(label, needle in str(exc), str(exc))

    # a delete of a product path is fine; a rename carries both sides
    plan(PR, "--- a/src/a.rs\n+++ /dev/null\n", TREE, PUBMAP, INTLMAP, 12)
    check("a DELETE of a product path is allowed", True, "")

    check("diff_paths skips /dev/null and keeps both rename sides",
          diff_paths("--- a/o.rs\n+++ b/n.rs\nrename to n2.rs\n") == ["n.rs", "n2.rs", "o.rs"],
          str(diff_paths("--- a/o.rs\n+++ b/n.rs\nrename to n2.rs\n")))

    # idempotency: an internal PR already carrying the marker is skipped, before any write
    fx = {"import_pr": json.dumps(PR), "internal_prs": json.dumps([{"number": 5, "state": "OPEN",
                                                                  "body": marker(12)}])}
    log = []
    out = []
    code = run(12, False, fixture=fx, log=log, say=out.append,
               pub_map=PUBMAP, intl_map=INTLMAP)
    check("an already-imported PR is SKIPPED (exit 0), and nothing is written",
          code == 0 and any("SKIP" in l for l in out)
          and not any("pr" == a[0] and "create" in a for a in log), " | ".join(out))
    check("the skip still reports which internal PR holds it", any("#5" in l for l in out),
          " | ".join(out))

    # Transport shape. `Gh` appends `-R internal` to a call that has none, but import names PUBLIC
    # itself; gh honours the LAST -R, so a duplicated flag would quietly retarget every public read
    # to the internal repo and import would read the wrong PR.
    check("each call carries exactly ONE -R", all(a.count("-R") == 1 for a in log),
          " | ".join(" ".join(a) for a in log if a.count("-R") != 1))
    check("the public PR read names the PUBLIC repo",
          any("-R" in a and a[a.index("-R") + 1] == PUBLIC for a in log), " | ".join(map(str, log)))
    check("the internal marker search names the INTERNAL repo",
          any("list" in a and a[a.index("-R") + 1] == INTERNAL for a in log), "")

    # Rule 6: a contributor body is free text and can arrive with a raw control character in it.
    # This run reaches the tree fetch, so the cross-repo api path is checked here too.
    ctl = dict(PR, body=(PR.get("body") or "") + "\n\ttabbed\rand an ESC \x1b[0m here")
    fx = {"import_pr": json.dumps(ctl, ensure_ascii=False), "internal_prs": "[]",
          "import_diff": PATCH,
          "product_tree": json.dumps({"tree": [{"path": "src/a.rs", "type": "blob"}]})}
    log = []
    out = []
    code = run(12, True, fixture=fx, log=log, say=out.append, pub_map=PUBMAP, intl_map=INTLMAP)
    check("a PR body carrying raw control chars still parses and plans",
          code == G.EXIT_OK and any("would" in l for l in out), " | ".join(out))
    check("the tree read spells PUBLIC into the api path, not internal",
          any("repos/%s/" % PUBLIC in " ".join(a) for a in log)
          and not any("repos/%s/" % INTERNAL in " ".join(a) for a in log),
          " | ".join(" ".join(a) for a in log))

    # the state file is the second half: it catches a PR the search cannot see (unindexed body)
    st = tempfile.mkdtemp(prefix="import-state-")
    os.environ["IMPORT_STATE"] = os.path.join(st, "state.json")
    save_state(12, "%s/pull/5" % INTERNAL)
    with open(state_path()) as fh:
        check("the state file is JSON keyed by the public number", "12" in json.load(fh), "")
    log = []
    out = []
    fx = {"import_pr": json.dumps(PR), "internal_prs": "[]"}
    code = run(12, False, fixture=fx, log=log, say=out.append, pub_map=PUBMAP, intl_map=INTLMAP)
    check("a PR the state file records is SKIPPED even when the search finds nothing",
          code == 0 and any("state records" in l for l in out), " | ".join(out))
    os.unlink(state_path())
    check("a missing state file is not an error (the search is the real guarantee)",
          load_state() == {}, str(load_state()))

    # --dry-run: the plan is printed and nothing is written
    fx = {"import_pr": json.dumps(PR), "internal_prs": "[]", "import_diff": PATCH,
          "product_tree": json.dumps({"tree": [{"path": "src/a.rs", "type": "blob"}]})}
    log = []
    out = []
    code = run(12, True, fixture=fx, log=log, say=out.append, pub_map=PUBMAP, intl_map=INTLMAP)
    check("--dry-run prints the plan and opens nothing",
          code == 0 and any("would" in l for l in out)
          and not any("create" in a for a in log), " | ".join(out))
    check("--dry-run still shows the TRANSLATED title", any("Relates to #71" in l for l in out),
          " | ".join(out))
    shutil.rmtree(st, ignore_errors=True)

    if fails[0]:
        say("SELF-TEST FAIL: %d case(s)" % fails[0])
        return 1
    say("SELF-TEST PASS: unmerged/no-commit/foreign-path/unmapped/title refusals, the mapped "
        "title and credited body, the delete allowance, and marker-based idempotency.")
    return 0


if __name__ == "__main__":
    argv = sys.argv[2:]
    if not argv or argv[0] in ("-h", "--help"):
        print("usage: gh-import-pr.sh <public-pr-number> [--dry-run] | --self-test", file=sys.stderr)
        raise SystemExit(EXIT_INPUT)
    if argv[0] == "--self-test":
        raise SystemExit(self_test())
    num = argv[0]
    if not num.isdigit():
        print("gh-import-pr: %r is not a PR number" % num, file=sys.stderr)
        raise SystemExit(EXIT_INPUT)
    try:
        raise SystemExit(run(int(num), "--dry-run" in argv[1:]))
    except G.GhError as exc:
        print("gh-import-pr: %s" % exc, file=sys.stderr)
        raise SystemExit(G.EXIT_GH)
PY
