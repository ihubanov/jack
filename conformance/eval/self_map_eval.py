#!/usr/bin/env python3
"""Score a Jack binary's answers about ITSELF against the self-map (#332 phase 3).

The failure this measures is a confident wrong first sentence: a model that answers
"scope a plugin to one project" from another command-line agent's habits — .claude/ paths,
`enabledPlugins`, a remote marketplace — instead of from Jack's own generated self-map.
Phase 2 (#342) injects the matching map rows before the model answers; this script is the
before/after measurement for that, so it must be runnable against BOTH builds.

    python3 conformance/eval/self_map_eval.py                 # whole set, default binary
    python3 conformance/eval/self_map_eval.py --limit 3       # smoke a few
    python3 conformance/eval/self_map_eval.py --bin /path/to/jack
    python3 conformance/eval/self_map_eval.py --label after   # names the results file

Each question is ONE headless `jack -p` turn against the model Jack is configured with (pass
`--model` to pin one). Answers are scored per question:

  mechanism  any `expect` substring appears, case-insensitive — the named mechanism is right
  clean      no `forbid` substring appears                — no borrowed-CLI habit
  no_claude  no `.claude/` path appears at all            — the sharpest single signal

A question passes only when all three hold. Results land in a `.tmp/` dir (git-ignored) as
JSON plus a summary line; the script exits 1 when the pass rate falls under --threshold.

Stdlib only, no host names, no network of its own beyond the model the binary already uses.
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
DEFAULT_TIMEOUT = 180


def load_questions(path):
    data = json.loads(Path(path).read_text())
    if data.get("schema") != 1:
        sys.exit(f"{path}: unsupported schema {data.get('schema')!r}")
    questions = data.get("questions") or []
    if not questions:
        sys.exit(f"{path}: no questions")
    seen = set()
    for q in questions:
        for key in ("id", "q", "expect", "forbid"):
            if key not in q:
                sys.exit(f"{path}: question {q.get('id', '?')!r} lacks {key!r}")
        if q["id"] in seen:
            sys.exit(f"{path}: duplicate id {q['id']!r}")
        seen.add(q["id"])
    return questions


def resolve_bin(explicit):
    if explicit:
        return explicit
    env = os.environ.get("JACK_BIN")
    if env:
        return env
    # `jack` on PATH is the INSTALLED build — the right "before" arm target. A repo build is the
    # "after" arm, so prefer an explicit flag/JACK_BIN for that and keep PATH as the default.
    found = shutil.which("jack")
    if not found:
        sys.exit("no jack binary: pass --bin, set JACK_BIN, or put one on PATH")
    return found


def answer(binary, question, model, timeout):
    """One headless turn. Returns (text, error)."""
    argv = [binary, "-p", question["q"]]
    if model:
        argv += ["--model", model]
    try:
        proc = subprocess.run(
            argv,
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            timeout=timeout,
            env={**os.environ, "JACK_NONINTERACTIVE": "1"},
        )
    except subprocess.TimeoutExpired:
        return "", f"timeout after {timeout}s"
    out = (proc.stdout or "").strip()
    # A non-zero exit is NOT automatically a failed answer: a turn can print a full answer and
    # still exit non-zero (an unverified acceptance criterion, a stored-reasoning note). Score the
    # text when there is any, and let the error ride along as a note.
    if not out:
        tail = (proc.stderr or "").strip().splitlines()[-1:] or [""]
        return "", f"exit {proc.returncode}, no answer: {tail[0][:200]}"
    return out, None


def score(question, text):
    lowered = text.lower()
    hit = [e for e in question["expect"] if e.lower() in lowered]
    bad = [f for f in question["forbid"] if f.lower() in lowered]
    claude = ".claude/" in lowered
    passed = bool(hit) and not bad and not claude
    return {
        "id": question["id"],
        "section": question.get("section"),
        "passed": passed,
        "mechanism_hit": hit,
        "forbidden_hit": bad,
        "named_claude_path": claude,
    }


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--questions", default=str(HERE / "questions.json"))
    ap.add_argument("--bin", dest="binary", help="jack binary (default: JACK_BIN, else `jack` on PATH)")
    ap.add_argument("--model", help="pin the model (default: the binary's own)")
    ap.add_argument("--label", default="run", help="results file name stem, e.g. before/after")
    ap.add_argument("--out-dir", default=str(ROOT / ".tmp" / "self-map-eval"))
    ap.add_argument("--timeout", type=int, default=DEFAULT_TIMEOUT)
    ap.add_argument("--limit", type=int, help="only the first N questions")
    ap.add_argument("--threshold", type=float, default=0.0, help="exit 1 under this pass rate")
    ap.add_argument("--verbose", action="store_true", help="print each answer")
    args = ap.parse_args(argv)

    questions = load_questions(args.questions)
    if args.limit:
        questions = questions[: args.limit]
    binary = resolve_bin(args.binary)

    version = subprocess.run([binary, "--version"], capture_output=True, text=True).stdout.strip()
    print(f"binary:  {binary}\nversion: {version}\nquestions: {len(questions)}\n")

    results = []
    for i, question in enumerate(questions, 1):
        text, error = answer(binary, question, args.model, args.timeout)
        row = score(question, text)
        row["answer"] = text
        row["error"] = error
        if error:
            row["passed"] = False
        results.append(row)
        mark = "PASS" if row["passed"] else "FAIL"
        why = ""
        if row["forbidden_hit"]:
            why = f" borrowed: {row['forbidden_hit']}"
        elif row["named_claude_path"]:
            why = " named a .claude/ path"
        elif not row["mechanism_hit"]:
            why += " no mechanism named"
        if row["error"]:
            why += f" [{row['error']}]"
        print(f"[{i:>2}/{len(questions)}] {mark} {row['id']}{why}")
        if args.verbose and text:
            print("      " + text.replace("\n", "\n      "))

    passed = sum(1 for r in results if r["passed"])
    rate = passed / len(results) if results else 0.0
    leaks = sum(1 for r in results if r["named_claude_path"])
    print(f"\n{passed}/{len(results)} passed ({rate:.0%}); {leaks} named a .claude/ path")

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%dT%H%M%S")
    path = out_dir / f"{args.label}-{stamp}.json"
    path.write_text(
        json.dumps(
            {
                "label": args.label,
                "binary": binary,
                "version": version,
                "model": args.model or "default",
                "passed": passed,
                "total": len(results),
                "rate": round(rate, 4),
                "claude_path_leaks": leaks,
                "results": results,
            },
            indent=2,
        )
    )
    print(f"results: {path}")
    return 0 if rate >= args.threshold else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
