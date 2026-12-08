#!/usr/bin/env python3
"""platform-cfg-paths gate (#884) — the explicit platform-path list must match the cfg reality.

WHY THIS EXISTS. #884 narrows the merge-request arm that creates the macOS/arm64/SAGE builds
from `crates/**/*` down to an explicit list of Rust files that actually carry platform cfg,
because 22 of 23 open MRs touch crates/ and a bare glob therefore skips almost nothing. An
explicit list buys the saving and takes on one obligation: it has to STAY true. That is what
this gate enforces.

THE INVARIANT, mechanically: the crate files carrying a platform cfg (@DERIVE@) must be EXACTLY
the crates/ files named in the `.platform-inputs` `&platform-paths` arm as far as the direction
that hurts:

  * a derived file NOT listed  -> RED. A platform build that should have run did not: a darwin
    or arm64 break lands on main instead of on the MR. This is the dangerous direction.
  * a listed file no longer deriving -> RED too, but as its own finding. Cheap (builds only).

Direction 2 is reported rather than ignored because a stale entry silently re-widens the set, and
the whole point of the change was to stop paying for crates that cannot affect a platform build.
It is a cheaper mistake than a miss, so it is spelled differently.

`**/build.rs` and `*toolchain*` are GLOBS in the arm, not members: either can change target
output with no source file changing, so both are always-on and cannot go stale.

  check.py                    # judge .gitlab-ci.yml at the repo root
  check.py --self-test        # prove every check goes RED when it should

Exit: 0 clean; 1 a violation (or a self-test failure).
"""
import fnmatch
import re
import subprocess
import sys
import tempfile
from pathlib import Path

# The predicate from the issue, applied to crate Rust sources. Any boolean nest counts.
DERIVE = r"cfg\((all\(|any\(|not\()?(target_os|target_arch|target_family|unix|windows)"
DERIVE_NOTE = DERIVE

CI = ".gitlab-ci.yml"
ARM = "&platform-paths"


def derived(root):
    """The crates/ Rust files carrying a platform cfg. `git grep` so it is tracked files only."""
    out = subprocess.run(
        ["git", "-C", str(root), "grep", "-lE", DERIVE, "--", "crates/*.rs"],
        capture_output=True, text=True,
    )
    if out.returncode not in (0, 1):          # 1 = no match; anything else is a real failure
        raise RuntimeError(out.stderr.strip() or "git grep failed")
    return {p for p in out.stdout.split() if p}


def _codetext(text):
    """Comments cannot anchor the parse. The `small-gates` step comment names `&platform-paths`
    ABOVE the definition, so a raw `text.find` lands in that comment and captures a bracket from
    somewhere else entirely — which reported all 79 files MISSING. Strip comment-only lines."""
    return "\n".join(l for l in text.split("\n") if not l.lstrip().startswith("#"))


def _arms(text, narrow):
    """Every `changes:` flow list, split into (narrow, wide) by whether its arm carries an `if:`.

    /ci/lint caps one `changes:` at 50 entries, so BOTH sides are split across several arms. The
    discriminator is the line immediately preceding the list: a narrow arm is
    `- if: '$CI_PIPELINE_SOURCE == "merge_request_event"'`; a wide arm is a bare `- changes:`.
    Reading the list a line at a time cannot work — a wrapped list spans many lines.
    """
    out, i = [], 0
    while True:
        j = text.find("changes:", i)
        if j < 0:
            return out
        i = j + 1
        line_start = text.rfind("\n", 0, j) + 1
        prev = [l for l in text[max(0, line_start - 400):line_start].split("\n") if l.strip()]
        is_narrow = bool(prev) and "merge_request_event" in prev[-1]
        if is_narrow != narrow:
            continue
        open_at = text.find("[", j)
        if open_at < 0:
            continue
        k, depth = open_at, 0
        while k < len(text):
            if text[k] == "[":
                depth += 1
            elif text[k] == "]":
                depth -= 1
                if depth == 0:
                    break
            k += 1
        out.append(text[open_at:k + 1])


def _entries(arms):
    return {m.group(1) for a in arms for m in re.finditer(r'"([^"]+)"', a)}


def listed(text, root=None):
    """The crates/ entries of the narrow `&platform-paths` arm(s), as written. None if no arms.

    All narrow arms are unioned: the set is split by /ci/lint's 50-entry cap, and reading only the
    first would report every file in the other two as missing.
    """
    arms = _arms(_codetext(text), narrow=True)
    if not arms:
        return None
    return {e for e in _entries(arms) if e.startswith("crates/") and "*" not in e}


def listed_wide(text):
    """Entries of the wide backstop arms. None if there are none.

    The narrow set must stay a SUBSET of these: a path only in the narrow arm would create the
    narrowed jobs on a pipeline where `build`'s wide arm did not match, which is the dangling-
    `needs` wall #204 maps.
    """
    arms = _arms(_codetext(text), narrow=False)
    return _entries(arms) if arms else None


def judge(text, root):
    """Return (ok, lines). Findings say which file and which direction."""
    got = derived(root)
    lst = listed(text)
    if lst is None:
        return False, [f"FAIL: no `{ARM}` changes list in {CI} — the arm was renamed or cut; "
                       f"a missing list must never read as 'nothing missing'"]
    missing = sorted(got - lst)
    stale = sorted(lst - got)
    lines = []
    # The narrow list must stay a SUBSET of the wide `*release-paths` arm: a path only in the narrow
    # arm creates the narrowed jobs on a pipeline where `build`'s wide arm may not have matched,
    # which is the dangling-`needs` wall #204 maps. Cheap to assert, quiet to break.
    wide = listed_wide(text)
    if wide is not None:
        for f in sorted(e for e in lst if not any(fnmatch.fnmatch(e, w) for w in wide)):
            lines.append(f"OUTSIDE: {f} is in `{ARM}` but NOT in the wide `*release-paths` arm — the "
                         f"narrow set must be a subset or the narrowed jobs can outlive their needs")
    for f in missing:
        lines.append(f"MISSING: {f} carries a platform cfg and is NOT in `{ARM}` — add it, or "
                     f"its darwin/arm64 break lands on main instead of this MR")
    for f in stale:
        lines.append(f"STALE: {f} is listed but carries no platform cfg — drop it")
    if lines:
        return False, lines
    return True, [f"platform-cfg-paths: PASS — all {len(got)} crate file(s) carrying a platform "
                  f"cfg are in `{ARM}`, and every listed file still carries one"]


def _seed(tmp):
    subprocess.run(["git", "init", "-q", str(tmp)], check=True)
    subprocess.run(["git", "-C", str(tmp), "config", "user.email", "g@x"], check=True)
    subprocess.run(["git", "-C", str(tmp), "config", "user.name", "g"], check=True)


def _arm(entries, wide=None):
    """A synthetic arm. `wide` adds the wide `*release-paths` arm the subset check compares to."""
    mr = "$CI_PIPELINE_SOURCE == \"merge_request_event\""
    out = (".platform-inputs: &platform-inputs\n"
           "  - if: '" + mr + "'\n"
           "    changes: &platform-paths [" + ", ".join(f'"{e}"' for e in entries) + "]\n")
    if wide is not None:
        out += "  - changes: &release-paths [" + ", ".join(f'"{w}"' for w in wide) + "]\n"
    return out


def _case(label, contents, arm_entries, want_ok, want_pat=None, drop_ci=False, wide=None,
          preamble=""):
    """Build a throwaway repo with `contents` (path -> text), run the judge, compare."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        _seed(tmp)
        for f, txt in contents.items():
            p = tmp / f
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(txt)
        if not drop_ci:
            (tmp / CI).write_text(preamble + _arm(arm_entries, wide))
        subprocess.run(["git", "-C", str(tmp), "add", "-A"], check=True)
        text = "" if drop_ci else (tmp / CI).read_text()
        ok, lines = judge(text, tmp)
        blast = "\n".join(lines)
        if ok != want_ok:
            print(f"[self-test] {label:52} -> {'PASS' if ok else 'RED'}, want "
                  f"{'PASS' if want_ok else 'RED'}\n{blast}", file=sys.stderr)
            return False
        if want_pat and not re.search(want_pat, blast):
            print(f"[self-test] {label:52} -> right verdict, WRONG diagnosis:\n{blast}",
                  file=sys.stderr)
            return False
        print(f"[self-test] {label:52} -> {'PASS' if ok else 'RED'} ok")
        return True


CFG = '#[cfg(target_os = "macos")]\nfn f() {}\n'
PLAIN = "fn f() {}\n"
def self_test():
    ok = True
    X, Y, N = "crates/a/src/x.rs", "crates/a/src/y.rs", "crates/a/src/n.rs"
    # (a) the control: the one cfg file is listed -> GREEN. Without it every RED below is empty.
    ok &= _case("a listed cfg file", {X: CFG}, [X], True)
    # (b) THE live defect's exact shape: a crate file GAINS a cfg, nobody lists it -> RED, by name.
    ok &= _case("an unlisted cfg file", {X: CFG}, [], False, r"MISSING: crates/a/src/x\.rs")
    # (c) one listed, one unlisted -> still RED on the unlisted one (a list is not all-or-nothing).
    ok &= _case("one of two listed", {X: CFG, Y: CFG}, [X], False, r"MISSING: crates/a/src/y\.rs")
    # (d) a listed file with NO cfg -> RED as STALE, a different word from MISSING.
    ok &= _case("a stale entry", {X: CFG, Y: PLAIN}, [X, Y], False, r"STALE: crates/a/src/y\.rs")
    # (e) a plain crate file listed -> GREEN (logic is allowed to be listed).
    ok &= _case("a plain listed file", {X: CFG, Y: PLAIN}, [X], True)
    # (f) the arm renamed or cut -> RED, never "nothing missing".
    ok &= _case("no &platform-paths arm", {X: CFG}, [], False, r"no `&platform-paths`", drop_ci=True)
    # (h) THE BUG THIS GATE SHIPPED WITH: a comment ABOVE the arm names the anchor. A raw find
    # lands in that comment and captures the wrong bracket, reporting every file MISSING.
    ok &= _case("anchor named in a comment above the arm", {X: CFG}, [X], True,
                preamble="# the `&platform-paths` arm is below, see [notthis]\n")
    # (i) a narrow entry the wide arm does not carry -> RED OUTSIDE: the narrowed jobs would be
    # created on a pipeline where `build` is not, which is the dangling-`needs` wall (#204).
    ok &= _case("a narrow entry outside the wide arm", {X: CFG}, [X, "crates/a/src/z.rs"], False,
                r"OUTSIDE: crates/a/src/z\.rs", wide=["crates/a/src/x.rs"])
    # (j) the predicate is the issue's, in any nest: `all(...)` + `target_arch` still derives.
    ok &= _case("nested/target_arch cfg is derived too", {N: '#[cfg(all(target_arch = "aarch64", unix))]\n'},
                [], False, r"MISSING: crates/a/src/n\.rs")
    print("SELF-TEST PASS: missing is RED by name, stale is RED and spelled differently, a renamed "
          "arm is RED, and the nested predicate derives" if ok else "SELF-TEST FAIL", file=sys.stderr)
    return 0 if ok else 1


def main(argv):
    if "--self-test" in argv:
        return self_test()
    root = Path(__file__).resolve().parents[3]
    path = root / CI
    if not path.is_file():
        print(f"FAIL: {CI} is missing — a missing CI file must never read as 'nothing missing'",
              file=sys.stderr)
        return 1
    ok, lines = judge(path.read_text(), root)
    for l in lines:
        print(l, file=(sys.stdout if ok else sys.stderr))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
