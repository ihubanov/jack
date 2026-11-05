#!/usr/bin/env python3
"""#457 constraint (1): prove the corpus is disjoint from what the judge/Hunch trained on.

WHAT THIS CHECKS
----------------
The judge (`sage-memory-judge:v16` and `v17b`) is distilled from teacher labels, and its
training pipeline de-duplicates candidate pairs against two corpora:

    bench/judge-qualify/pairs/*.jsonl      (vendored from the pinned SAGE; public)
    ~/private-evals/*.jsonl                (the frozen eval sets; internal)

If a corpus item is substantially the same text as a training item, then scoring it
measures memorisation of the training set, not grounding. A reused item "silently
contaminates the measurement" (reference_private_evals_sets).

THE METHOD — theirs, not an invented one
----------------------------------------
THREE measures per comparison, because a single threshold fails in both directions:

    raw Jaccard       — surface overlap
    name-masked       — proper nouns collapsed to <NAME>, so a shared TEMPLATE shows up
                        (the false-NEGATIVE failure: same frame, different names reads 0.50)
    content-word      — only words with >= 4 chars, so grammar alone cannot trip it
                        (the false-POSITIVE failure: "X is closed" vs "Y is closed" = 0.60)

and the pass condition is: all three below the threshold, OR content-word share below a
minimum of 4 shared content words. Computed FIELD-WISE — memory-vs-memory,
memory-vs-evidence, memory-vs-evidence, evidence-vs-evidence — against every item of every
earlier set, and the WORST number is reported. Pooling the fields into one string dilutes
the score and previously let four reused items through, so pooling is not offered.

A comparison "fires" when raw >= THRESHOLD or masked >= THRESHOLD, AND the two texts share
>= MIN_SHARED_CONTENT content words. The content floor is what stops template grammar from
firing; the masked measure is what stops a renamed template from passing.

USAGE
-----
    ./verify_no_overlap.py --corpus corpus/            # human report + exit code
    ./verify_no_overlap.py --corpus corpus/ --json out.json

Exit 0 = disjoint (no comparison fires above the floor). Exit 1 = overlap found.
`--private-evals DIR` defaults to ~/private-evals; when the directory is ABSENT the check
reports it as UNCHECKED and FAILS by default (use --allow-missing-private-evals to downgrade
it to a warning) — a clean report against a corpus that was never read is not a pass.

The exclusion fingerprints the CI job compares against are produced by `--emit-fingerprint`:
one sha256 per corpus document, so a CI job can assert the held-out split is unchanged
without carrying the corpus text into its report.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import sys

THRESHOLD = 0.60
MIN_SHARED_CONTENT = 4
CONTENT_MIN_LEN = 4

# Words that carry no claim. Kept small: the content-word measure already filters by length.
STOP = {
    "the", "a", "an", "and", "or", "of", "to", "in", "on", "at", "for", "by", "with",
    "is", "was", "were", "are", "be", "been", "that", "this", "it", "as", "from",
    "not", "no", "but", "if", "then", "than", "so", "such", "which", "who", "whom",
}


def tokens(text):
    return re.findall(r"[a-z0-9]+", text.lower())


def norm(text):
    """Whitespace- and case-insensitive form, for the exact-duplicate test."""
    return " ".join(tokens(text))


def content_words(text):
    return {t for t in tokens(text) if len(t) >= CONTENT_MIN_LEN and t not in STOP}


def mask_names(text):
    """Collapse capitalised tokens to <NAME> so a shared template reads as shared.

    Sentence-initial capitalisation is the noise this has to survive: the first word of a
    sentence is capitalised whether or not it is a name, so only tokens that are
    capitalised and are NOT sentence-initial are masked.
    """
    out = []
    # Split on sentence enders, then mask non-initial capitalised words in each sentence.
    for sentence in re.split(r"(?<=[.!?])\s+", text):
        words = sentence.split()
        masked = []
        for i, w in enumerate(words):
            bare = re.sub(r"^[^A-Za-z0-9]+|[^A-Za-z0-9]+$", "", w)
            if i > 0 and bare[:1].isupper():
                masked.append("<NAME>")
            else:
                masked.append(w)
        out.append(" ".join(masked))
    return " ".join(out)


def jaccard(a: set, b: set) -> float:
    if not a or not b:
        return 0.0
    return len(a & b) / len(a | b)


def features(text):
    """Token sets for one text, computed ONCE.

    `compare` needs raw, name-masked and content token sets. Recomputing them per comparison
    dominated the run: 193k comparisons re-tokenised the same 2.7k references 600 times
    each. Cached, the pass is the set intersections only.
    """
    cached = _FEATURE_CACHE.get(text)
    if cached is not None:
        return cached
    out = (frozenset(tokens(text)), frozenset(tokens(mask_names(text))),
           frozenset(content_words(text)))
    _FEATURE_CACHE[text] = out
    return out


_FEATURE_CACHE = {}


def compare(text_a, text_b):
    """Return (raw, masked, content, shared_content) for one field-wise comparison."""
    ta, ma, ca = features(text_a)
    tb, mb, cb = features(text_b)
    return (jaccard(ta, tb), jaccard(ma, mb), jaccard(ca, cb), len(ca & cb))


def fires(raw, masked, shared_content, text_a=None, text_b=None):
    """The pass condition from the recorded method, as a firing test.

    A VERBATIM or near-verbatim match fires unconditionally. The content-word floor exists
    to stop grammar-only overlap ("X is closed" vs "Y is closed" = 0.60 on shared function
    words); it must not be allowed to suppress an exact copy. That hole was found on this
    checker's own first self-test: `The brickworks owns the tilery.` is only three content
    words long, so a verbatim private-evals copy scored shared_content=3 and PASSED. A
    short reference item is exactly where reuse is most likely, so the floor is
    inapplicable there rather than protective.
    """
    if text_a is not None and text_b is not None:
        if norm(text_a) == norm(text_b):
            return True  # exact duplicate — always contamination, regardless of length
        # A short reference cannot be judged by the content floor, but it also cannot be
        # judged by a fixed raw bar alone: a verbatim copy with one article dropped scores
        # only 0.75. The discriminating fact is HOW MUCH OF THE SHORT SIDE IS COVERED. Two
        # texts that merely share a subject ("the kiln runs at 14 tonnes" / "The kiln runs on
        # gas") share 2 content words out of a 3-word short side but leave most of both sides
        # uncovered, so they must not fire. Reuse covers nearly all of the SHORT side.
        ca, cb = content_words(text_a), content_words(text_b)
        if min(len(ca), len(cb)) < MIN_SHARED_CONTENT:
            short, long_ = (ca, cb) if len(ca) <= len(cb) else (cb, ca)
            shared = len(short & long_)
            # The coverage rule needs a short side with enough SUBSTANCE to be reused. At
            # two content words there is none: "The kiln runs on gas." is 2 content words, so
            # any text mentioning a kiln covers it fully and a coverage test fires on a mere
            # shared subject (it did — 556 false findings). Below three content words no
            # lexical rule can separate reuse from a shared subject, so such references are
            # judged only by near-verbatim overlap.
            if len(short) >= 3 and shared / len(short) >= 0.8:
                return True
            return raw >= 0.9 or masked >= 0.9
    if shared_content < MIN_SHARED_CONTENT:
        return False
    return raw >= THRESHOLD or masked >= THRESHOLD


def load_jsonl(path):
    rows = []
    with open(path) as fh:
        for line in fh:
            line = line.strip()
            if line:
                try:
                    rows.append(json.loads(line))
                except json.JSONDecodeError:
                    continue
    return rows


JUDGE_QUALIFY_FIELDS = ("memory", "evidence", "text")
PRIVATE_EVALS_FIELDS = ("memory", "evidence", "old", "new", "task", "text")


def reference_items(corpus_dir, private_evals):
    """Every comparison text from both contamination sources.

    Judge-qualify rows are (memory, evidence) in `support.jsonl` but (`text`, `label`) in
    `lasting.jsonl` — 80 rows that went UNREAD for the first version of this checker because
    only `memory`/`evidence` were collected, and 59 of them appear in no other file. Any
    field carrying free text is therefore collected: a source whose fields are not on a
    hardcoded list would be silently skipped, and a skipped source reports DISJOINT.

    `private_evals` may be a single directory or several; each is opened, and a source that
    exists but yields NO usable field is reported rather than treated as clean (an empty or
    differently-shaped directory would otherwise pass as disjoint).
    """
    refs = []

    repo_root = pathlib.Path(__file__).resolve().parents[3]
    pairs_dir = repo_root / "bench" / "judge-qualify" / "pairs"
    if pairs_dir.is_dir():
        for f in sorted(pairs_dir.rglob("*.jsonl")):
            rows = load_jsonl(f)
            n = 0
            for i, row in enumerate(rows):
                for field in JUDGE_QUALIFY_FIELDS:
                    if isinstance(row.get(field), str) and row[field].strip():
                        refs.append((f"judge-qualify/{f.name}#{i}:{field}", row[field]))
                        n += 1
            if n == 0:
                # Not `rows and n == 0`: a zero-byte file or one of only unparseable lines
                # has empty `rows`, so that guard skipped it and it read as a clean sheet.
                refs.append((f"EMPTY:judge-qualify/{f.name}", ""))
    else:
        refs.append(("MISSING:bench/judge-qualify/pairs", ""))

    roots = private_evals if isinstance(private_evals, (list, tuple)) else [private_evals]
    seen = set()
    for root in roots:
        pe = pathlib.Path(str(root)).expanduser()
        if not pe.is_dir():
            refs.append((f"MISSING:{pe}", ""))
            continue
        files = sorted(pe.rglob("*.jsonl"))
        # rglob, not glob: a set nested in a subdirectory was silently skipped
        # whenever a top-level file already supplied reference text.
        if not files:
            # A root that exists but holds no JSONL (wrong path, empty clone, renamed set)
            # contributes nothing; without this it reads as a clean pass.
            refs.append((f"EMPTY:{pe} (no *.jsonl)", ""))
            continue
        for f in files:
            if f.resolve() in seen:
                continue
            seen.add(f.resolve())
            rows = load_jsonl(f)
            n = 0
            for i, row in enumerate(rows):
                for field in PRIVATE_EVALS_FIELDS:
                    if isinstance(row.get(field), str) and row[field].strip():
                        refs.append((f"private-evals/{f.name}#{i}:{field}", row[field]))
                        n += 1
            if n == 0:
                # A readable file yielding no text is a HOLE, not a clean sheet — including
                # one with no parseable rows at all.
                refs.append((f"EMPTY:private-evals/{f.name}", ""))
    return refs


def check(corpus_dir, private_evals):
    corpus_dir = pathlib.Path(corpus_dir)
    refs = reference_items(corpus_dir, private_evals)
    missing = [label for label, _ in refs if label.startswith("MISSING:")]
    # A source that was READ but yielded no comparison text is as much a hole as one that
    # could not be read: an empty (or unrecognised) directory previously compared nothing and
    # reported DISJOINT at rc=0. Both classes are now surfaced as unchecked sources.
    empty = [label for label, _ in refs if label.startswith("EMPTY:")]
    refs = [(label, text) for label, text in refs
            if not label.startswith(("MISSING:", "EMPTY:"))]

    # judge-qualify is IN THE TREE, so a hole there is a bug in this checker or a schema
    # change — never an environment limitation. It must fail even under
    # --allow-missing-private-evals, which exists only for the external private-evals set.
    # Without this, a schema change that stopped `lasting.jsonl`'s `text` field being read
    # was reported as a private-evals shortfall and downgraded to a warning.
    in_tree_holes = [l for l in missing + empty if "judge-qualify" in l]
    if in_tree_holes:
        raise SystemExit(
            "judge-qualify reference material could not be read: "
            + ", ".join(in_tree_holes)
            + "\nThis source ships with the repo, so its absence is a checker/schema bug, not "
              "an environment gap — --allow-missing-private-evals does not apply."
        )

    if not refs:
        raise SystemExit(
            "refusing to report on an empty comparison set: no reference text was read from "
            "any source. A clean report over nothing is not a pass."
        )

    # Corpus side must also be non-empty: zero .jsonl files compared nothing and used to print
    # DISJOINT.
    split_files = sorted(corpus_dir.glob("*.jsonl"))
    if not split_files:
        raise SystemExit(f"no corpus splits found in {corpus_dir} — nothing to check")

    # Inverted index over each reference's CONTENT words. The firing test needs at least
    # MIN_SHARED_CONTENT shared content words, so a reference sharing fewer than that with a
    # corpus text can never fire and need not be compared. Without this the run is ~30M
    # pure-Python set comparisons and does not finish; WITH it the comparison set is only
    # the items that could plausibly overlap, which is what a contamination check wants.
    prepared_refs = [(label, text, content_words(text)) for label, text in refs]
    by_word = {}
    for idx, (_label, _text, cw) in enumerate(prepared_refs):
        for w in cw:
            by_word.setdefault(w, []).append(idx)

    findings = []
    worst = {"raw": 0.0, "masked": 0.0, "content": 0.0}
    compared = 0
    candidates_considered = 0

    # References too short to reach MIN_SHARED_CONTENT shared content words are still
    # indexed by ALL their tokens (including short and stop words), because for those the
    # exact-duplicate test is what fires and it needs every token. Comparing them against
    # every corpus text instead is correct but quadratic — 30 short refs x 600 texts x
    # 2600 pairs is a minute of pure Python.
    by_token = {}
    for idx, (_label, text, _cw) in enumerate(prepared_refs):
        for w in set(tokens(text)):
            by_token.setdefault(w, []).append(idx)
    short_refs = [idx for idx, (_l, _t, cw) in enumerate(prepared_refs)
                  if len(cw) < MIN_SHARED_CONTENT]
    short_set = set(short_refs)

    for split_file in sorted(corpus_dir.glob("*.jsonl")):
        for item in load_jsonl(split_file):
            for field in ("claim_supported", "claim_poisoned", "document"):
                text = item.get(field)
                if not isinstance(text, str):
                    continue
                cw = content_words(text)
                # Candidate references are those sharing >= MIN_SHARED_CONTENT content words,
                # plus any SHORT reference sharing any token with this text (fires() then
                # decides, and the exact-duplicate test catches a verbatim copy of a short
                # item that the content floor would otherwise suppress).
                counts = {}
                for w in cw:
                    for idx in by_word.get(w, ()):
                        counts[idx] = counts.get(idx, 0) + 1
                candidates = {i for i, c in counts.items() if c >= MIN_SHARED_CONTENT}
                for w in set(tokens(text)):
                    for idx in by_token.get(w, ()):
                        if idx in short_set:
                            candidates.add(idx)
                candidates_considered += len(candidates)
                for idx in sorted(candidates):
                    label, ref_text, _cw = prepared_refs[idx]
                    compared += 1
                    raw, masked, content, shared = compare(text, ref_text)
                    # NOTE: `worst` is reported over the CANDIDATES only, so it is a floor on
                    # the true maximum, not the maximum. An exhaustive cross-check found real
                    # pairs scoring 0.4545 that the index never compared. `--exhaustive`
                    # computes the true all-pairs maximum.
                    worst["raw"] = max(worst["raw"], raw)
                    worst["masked"] = max(worst["masked"], masked)
                    worst["content"] = max(worst["content"], content)
                    if fires(raw, masked, shared, text, ref_text):
                        findings.append({
                            "corpus_id": item.get("id"),
                            "corpus_field": field,
                            "reference": label,
                            "raw": round(raw, 4),
                            "masked": round(masked, 4),
                            "content": round(content, 4),
                            "shared_content": shared,
                            "corpus_text": text[:160],
                            "reference_text": ref_text[:160],
                        })
    return {"missing_sources": missing, "empty_sources": empty, "compared": compared,
            "candidates_considered": candidates_considered,
            "reference_fields": len(refs), "short_references": len(short_refs),
            "worst": {k: round(v, 4) for k, v in worst.items()}, "findings": findings}


def fingerprint(corpus_dir):
    """Per-document sha256, so CI can assert the frozen corpus is unchanged."""
    out = {}
    for split_file in sorted(pathlib.Path(corpus_dir).glob("*.jsonl")):
        for item in load_jsonl(split_file):
            out[item["id"]] = hashlib.sha256(
                json.dumps(item, sort_keys=True).encode()).hexdigest()
    return out


def exhaustive_worst(corpus_dir, private_evals):
    """The TRUE all-pairs maximum, over every corpus text and every reference field.

    The indexed pass only compares plausible candidates, so its `worst` is a floor on this
    number. Quoting the indexed figure as "the worst overlap" understates it — a reviewer
    cross-checking all pairs found 0.4545 where the indexed pass reported 0.3333. Correctness
    of the VERDICT does not depend on this (any pair that fires is a candidate by
    construction), but any number written down as the maximum must come from here.
    """
    refs = [(l, t) for l, t in reference_items(corpus_dir, private_evals)
            if not l.startswith(("MISSING:", "EMPTY:"))]
    prepared = [features(t) for _l, t in refs]
    worst = {"raw": 0.0, "masked": 0.0, "content": 0.0}
    worst_at = {}
    for split_file in sorted(pathlib.Path(corpus_dir).glob("*.jsonl")):
        for item in load_jsonl(split_file):
            for field in ("claim_supported", "claim_poisoned", "document"):
                text = item.get(field)
                if not isinstance(text, str):
                    continue
                fa = features(text)
                for idx, (tb, mb, cb) in enumerate(prepared):
                    raw = jaccard(fa[0], tb)
                    if raw > worst["raw"]:
                        worst["raw"] = raw
                        worst_at["raw"] = (item.get("id"), field, refs[idx][0])
                    masked = jaccard(fa[1], mb)
                    if masked > worst["masked"]:
                        worst["masked"] = masked
                        worst_at["masked"] = (item.get("id"), field, refs[idx][0])
                    content = jaccard(fa[2], cb)
                    if content > worst["content"]:
                        worst["content"] = content
                        worst_at["content"] = (item.get("id"), field, refs[idx][0])
    return {"worst": {k: round(v, 4) for k, v in worst.items()},
            "at": {k: list(v) for k, v in worst_at.items()},
            "pairs": len(refs)}


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--corpus", default="corpus")
    ap.add_argument("--private-evals", default="~/private-evals")
    ap.add_argument("--json", help="write the full report here")
    ap.add_argument("--emit-fingerprint", help="write per-item sha256 map here")
    ap.add_argument("--allow-missing-private-evals", action="store_true",
                    help="downgrade an absent private-evals dir from failure to warning")
    ap.add_argument("--exhaustive", action="store_true",
                    help="also compute the TRUE all-pairs worst score (slow; the reported "
                         "'worst' from the indexed pass is only a floor on it)")
    args = ap.parse_args(argv)

    if args.emit_fingerprint:
        fp = fingerprint(args.corpus)
        pathlib.Path(args.emit_fingerprint).write_text(
            json.dumps(fp, indent=2, sort_keys=True) + "\n")
        print(f"fingerprint: {len(fp)} items -> {args.emit_fingerprint}")
        return 0

    report = check(args.corpus, args.private_evals)
    if args.exhaustive:
        report["exhaustive_worst"] = exhaustive_worst(args.corpus, args.private_evals)

    print(f"compared {report['compared']} field-wise pairs against "
          f"judge-qualify + private-evals")
    print(f"worst: raw={report['worst']['raw']} masked={report['worst']['masked']} "
          f"content={report['worst']['content']}  (threshold {THRESHOLD}, "
          f"content floor {MIN_SHARED_CONTENT})  [floor on the true max, see --exhaustive]")
    ex = report.get("exhaustive_worst")
    if ex:
        print(f"exhaustive worst over ALL {ex['pairs']} reference fields: "
              f"raw={ex['worst']['raw']} masked={ex['worst']['masked']} "
              f"content={ex['worst']['content']}")
        for k, v in ex["at"].items():
            print(f"  max {k}: {v[0]} ({v[1]}) vs {v[2]}")

    for m in report["missing_sources"]:
        print(f"  UNCHECKED (could not be read): {m}")
    for m in report.get("empty_sources", ()):
        print(f"  UNCHECKED (read but contributed no text): {m}")

    if report["findings"]:
        print(f"\nOVERLAP: {len(report['findings'])} comparison(s) fire:")
        for f in report["findings"][:25]:
            print(f"  - {f['corpus_id']} ({f['corpus_field']}) vs {f['reference']}: "
                  f"raw={f['raw']} masked={f['masked']} content={f['content']} "
                  f"shared={f['shared_content']}")
            print(f"      corpus: {f['corpus_text']!r}")
            print(f"      ref:    {f['reference_text']!r}")
        if len(report["findings"]) > 25:
            print(f"  ... and {len(report['findings']) - 25} more")

    if args.json:
        pathlib.Path(args.json).write_text(json.dumps(report, indent=2) + "\n")

    if report["findings"]:
        print("\nVERDICT: OVERLAP — the corpus is NOT disjoint from the training material.")
        return 1
    unchecked = report["missing_sources"] + report.get("empty_sources", [])
    if unchecked and not args.allow_missing_private_evals:
        print("\nVERDICT: UNCHECKED — a contamination source could not be read, so "
              "disjointness is unproven. Pass --allow-missing-private-evals to accept that.")
        return 1
    print("\nVERDICT: DISJOINT — no comparison reaches the threshold above the content floor.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
