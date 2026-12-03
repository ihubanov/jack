#!/usr/bin/env python3
"""#747 — the shared-reranker arm pair for the frozen dynmem eval: reranker ON vs OFF.

WHAT THIS IS. One place that defines the two environments the #747 A/B compares, and asserts in
code that they differ by the reranker and nothing else. It is the `arms.py` shape from
`conformance/ab/bench-queue-711-640/arms.py` applied to the dynmem set: the renderer, the runner
and the analysis all import `arm_env`, so an arm cannot be run one way and judged another -- the
failure mode that let earlier A/Bs in this repo run inert and still report numbers.

WHY A SEPARATE FILE. `conformance/ab/dynmem/` is adopted code PINNED BY CONTENT HASH
(`PROVENANCE.md`, "The pin (sha256, abbreviated to 16 hex)"): `run_ab.py` `2752e4ce8a3f2734`,
`run_session_virtual.py` `a31c0209da7bfdd8`, and so on, and that document's own rule is "a file
whose hash differs is a different test". All eight pinned hashes still match on this branch (read
with `git show origin/main:<file> | sha256sum`). So the arm pair cannot live INSIDE `run_ab.py`
without either breaking the pin or shipping a test nobody can tell apart from the frozen one.
It lives beside it instead, and the frozen files are byte-identical.

THE FOUR VALUES, AND WHICH SIDE OF THE SEAM THEY SIT ON. The supervisor's note says the shared
endpoint needs four values, not two. That is correct, and it is also not four values THIS arm
sets. The seam is:

  * Jack's own names -- `JACK_RERANK_URL`, `JACK_RERANK_MODEL`, `JACK_RERANK_KIND`
    (`crates/jack-config/src/lib.rs:287`, `:291`, `:299`) -- are what an arm sets.
  * Jack resolves them (`crates/jack-sage/src/wire.rs:1204` `configured_rerank_target`) and
    delivers all FOUR `SAGE_RERANK_*` values to the node at spawn
    (`crates/jack-cli/src/sage_node.rs:6041` `apply_rerank_env`):
      `:6044` `SAGE_RERANK_ENABLED=1`
      `:6045` `SAGE_RERANK_KIND=<kind>`
      `:6046` `SAGE_RERANK_URL=<url>`
      `:6047` `SAGE_RERANK_MODEL=<model>`
    The OFF path is the same function's `None` arm (`:6050`-`:6053`): `SAGE_RERANK_ENABLED=0` and
    KIND/URL/MODEL REMOVED. That is why the OFF arm here is `{}` and not a set of falsy strings --
    the shipped off is absence, and a node handed `""` is a different node.

  So an arm sets three keys and the fourth (`ENABLED`) is derived by the product. Writing the
  `SAGE_*` block directly from the harness would be a SECOND writer of the same node settings,
  and `assert_single_variable` below refuses it by name.

`JACK_RERANK_KIND=tei` IS A REAL VALUE, and the reported "grep for `tei` returns nothing" is a
STALE-CHECKOUT artifact rather than a defect. On `origin/main`:
`crates/jack-sage/src/rerank_server.rs:95` is `pub const KIND_TEI: &str = "tei";`, `RerankKind`
(`:104`) carries a `Tei` variant, and `RerankKind::from_value` (`:118`) maps a trimmed,
case-insensitive `tei` to it. It arrived in `1997afe37` "Relates to #748: select the remote
reranker's dialect (JACK_RERANK_KIND)", which `git merge-base --is-ancestor` confirms is an
ancestor of `origin/main`. The bare grep misses it only in a worktree that predates that commit.
The end-to-end propagation is already pinned by a shipped-binary test that sets exactly this pair
and reads the node's env back: `crates/jack-cli/tests/rerank_gpu_wiring.rs:1509`/`:1510` set
`JACK_RERANK_URL` and `JACK_RERANK_KIND=tei`, and the test asserts `SAGE_RERANK_KIND` arrived as
`tei` and that Jack's probe hit `POST /rerank` (not llama.cpp's `/v1/rerank`).

THE FAILURE THIS FILE EXISTS TO CATCH is not a wrong URL. It is a wrong SPELLING.
`from_value` (`rerank_server.rs:118`) returns `LlamaCpp` for EVERYTHING that is not `tei` -- a
typo, a `managed`, an empty string. A mistyped dialect therefore does not fail; it points a
healthy TEI endpoint at `/v1/rerank`, whose answer the TEI decoder rejects, and recall silently
falls back to RRF order. Both arms would then measure the same thing and the run would report a
clean zero. `assert_single_variable` below pins the literal and re-derives it through the same
rule the product uses, so a drifting spelling reds HERE instead of in a results table.

`JACK_RERANK_MODEL` is pinned non-empty, not left to the default. Read, not inferred:
`configured_rerank_target` (`wire.rs:1210`-`:1215`) maps an absent-or-empty model to
`rerank_server::JACK_MODEL` (`:67`, `BAAI/bge-reranker-v2-m3`), so through Jack's names an empty
label cannot reach the node. The guard still earns its place, because the silent failure the
brief names is real on the OTHER side of the seam: an empty `SAGE_RERANK_MODEL` written straight
to the node is accepted and leaves the node reranking with no label at all. This arm never writes
that key, and the assert makes a later "simplification" that starts to unable to pass.

SUCCESS CRITERION, so the arms are read against the thing they were queued for: better recall
quality (hit@k or judged relevance) on the frozen set with the added p90 latency under about 1 s,
or a non-blocking path that hides the latency. The latency reader is a separate owner's work in
`run_ab.py`; this module only guarantees that whatever that reader sees was produced by a pair
that differs by the reranker alone.

THIS MODULE RUNS NOTHING. It has no constructor, opens no socket and starts no node; `--self-test`
is pure Python and is safe in CI. Per the brief the arms are PREPARED here and executed later on
the Jetson or the Mac, by the supervisor.

    python3 conformance/ab/dynmem/rerank_arms.py --self-test
"""

from __future__ import annotations

import sys

#: The arm pair, control first. Named as the frozen instrument names its pairs so a reader coming
#: from `conformance/ab/flag-gated/run_ab.py` does not have to relearn the vocabulary.
ARM_PAIR: tuple[str, str] = ("off", "on")

#: The endpoint, as a bare origin with NO rerank path. `configured_rerank_target` normalises a
#: `/v1/rerank` or `/v1` suffix away (`wire.rs`, `normalise_rerank_endpoint`) precisely because the
#: doubled path 404s and the node then degrades to RRF with no obvious cause; the base is stated
#: here in the shape the product expects rather than in the shape it tolerates.
RERANK_URL_SWITCH = "JACK_RERANK_URL"

#: The dialect. `tei` (`rerank_server.rs:95`) selects `POST /rerank` with `{query,texts}` and a
#: bare `[{index,score}]` answer. See the module docstring for why a misspelling is silent.
RERANK_KIND_SWITCH = "JACK_RERANK_KIND"
RERANK_KIND_TEI = "tei"

#: The model label: a bare name, no weights path, no `.gguf`. Pinned to the product's own default
#: (`rerank_server.rs:67` `JACK_MODEL`) so this arm measures the reranker the shipped build names
#: rather than one whose label a typo could make the endpoint reject.
RERANK_MODEL_SWITCH = "JACK_RERANK_MODEL"
RERANK_MODEL_DEFAULT = "BAAI/bge-reranker-v2-m3"

#: Keys the DRIVER must remove from an inherited environment before applying an arm's delta.
#:
#: This is not tidiness, it is what stops the OFF arm being silently ON. `resolve_rerank_mode`
#: (`crates/jack-cli/src/sage_node.rs:6020`) decides the mode from Jack's OWN
#: `SAGE_RERANK_ENABLED`, and its first arm is the one that matters here:
#:
#:     :6023  (RerankSwitch::Off, _, _) => RerankMode::Off      // an explicit OFF beats everything
#:     :6026  (_, _, true)             => RerankMode::Remote    // a configured remote wins otherwise
#:
#: So an explicit `SAGE_RERANK_ENABLED=0` inherited from the operator's shell (or from a sibling
#: harness -- `conformance/ab/fact-promotion/run_ab.py:164` pins exactly `"SAGE_RERANK_ENABLED":
#: "0"`) makes the ON arm's `JACK_RERANK_URL` UNREACHABLE: both arms would run with no reranker and
#: the pair would report a clean, meaningless zero. That is the "armed but never reachable" failure
#: this repo has already spent two A/Bs on, and it survives an arm-DELTA design because a delta
#: only adds keys -- it never removes the one already pointing the wrong way.
#:
#: `SAGE_RERANK_ENABLED` is on this list for that reason even though no arm SETS it. It is the one
#: name that is both an input to Jack's mode resolution and an output Jack writes to its node, so a
#: scrubbed environment is what makes "the ON arm is the remote" a property rather than a hope.
SCRUB: frozenset[str] = frozenset(
    {
        # -- Jack's operator switch (input to resolve_rerank_mode) and its node-side delivery --
        "SAGE_RERANK_ENABLED",
        # -- node settings Jack derives; an inherited copy would be a second writer --
        "SAGE_RERANK_KIND",
        "SAGE_RERANK_URL",
        "SAGE_RERANK_MODEL",
        # -- this pair's own treatment names --
        "JACK_RERANK_URL",
        "JACK_RERANK_KIND",
        "JACK_RERANK_MODEL",
        # Deliberately NOT scrubbed: JACK_RERANK_API_KEY. The ON arm pins no credential, and a
        # scrub that quietly dropped an operator's auth for the shared endpoint would turn a
        # 401 into an arm that reads as "the reranker did nothing".
    }
)

#: The ONE place that knows what each arm sets. `off` carries NONE of the treatment keys: the
#: shipped default is absence, not a set of falsy strings (`apply_rerank_env`'s `None` arm removes
#: KIND/URL/MODEL and writes ENABLED=0), and an arm that pinned `""` would be a different
#: environment from the one every install actually runs.
ARMS: dict[str, dict[str, str]] = {
    "off": {},
    "on": {
        RERANK_URL_SWITCH: "http://127.0.0.1:8082",
        RERANK_KIND_SWITCH: RERANK_KIND_TEI,
        RERANK_MODEL_SWITCH: RERANK_MODEL_DEFAULT,
    },
}

#: The keys the pair is ALLOWED to differ by, as a frozenset so the comparison cannot be order- or
#: duplicate-sensitive. This is the pair's whole treatment.
EXPECTED_DIFF: frozenset[str] = frozenset(ARMS["on"]) | frozenset(ARMS["off"])

#: The four values the NODE ends up with, for a reader of a results table: three set here, one
#: (`SAGE_RERANK_ENABLED`) derived by the product. Kept as a tuple rather than a dict so nothing
#: can accidentally be merged into an arm env.
NODE_VALUES_DERIVED: tuple[str, ...] = (
    "SAGE_RERANK_ENABLED",  # derived: "1" when a remote target resolves, else "0"
    "SAGE_RERANK_KIND",  # from JACK_RERANK_KIND
    "SAGE_RERANK_URL",  # from JACK_RERANK_URL
    "SAGE_RERANK_MODEL",  # from JACK_RERANK_MODEL
)


class ArmError(SystemExit):
    """A pair that would measure something other than the reranker. Raised, never warned."""


def arm_env(arm: str) -> dict[str, str]:
    """The env DELTA for one arm, as a fresh dict so a caller cannot mutate the table.

    Deliberately a delta and not a full environment: the pair's "no other differences" claim is
    then structural rather than a promise. The caller merges this onto the base env it already
    runs, and anything not named here is byte-identical by construction.
    """
    if arm not in ARMS:
        raise ArmError(f"arm_env: unknown arm {arm!r}; known: {sorted(ARMS)}")
    return dict(ARMS[arm])


def treatment_diff(arm_a: str = ARM_PAIR[0], arm_b: str = ARM_PAIR[1]) -> set[str]:
    """The keys on which two arms differ, over the union so a key only one arm carries shows up."""
    a = arm_env(arm_a)
    b = arm_env(arm_b)
    return {k for k in set(a) | set(b) if a.get(k) != b.get(k)}


def _kind_resolves_to_tei(raw: str) -> bool:
    """The product's own rule, mirrored rather than paraphrased.

    `RerankKind::from_value` (`rerank_server.rs:118`) trims, lowercases and compares to `tei`;
    everything else -- including a typo -- is llama.cpp. Mirroring the rule means a spelling that
    the product would silently read as llama.cpp reds this check instead of the run.
    """
    return raw.strip().lower() == RERANK_KIND_TEI


def validate(arms: dict[str, dict[str, str]] | None = None) -> list[str]:
    """Every way this pair could measure the wrong thing, as a list of problems.

    Returns problems rather than raising so `--self-test` can prove each check fires; production
    callers use `assert_single_variable`.
    """
    arms = ARMS if arms is None else arms
    problems: list[str] = []

    missing = [a for a in ARM_PAIR if a not in arms]
    if missing:
        return [f"the pair {ARM_PAIR} is incomplete; missing {missing}"]

    off, on = arms[ARM_PAIR[0]], arms[ARM_PAIR[1]]

    # Rule 1 -- the control is ABSENT. A falsy string is a different environment from an unset one
    # (`apply_rerank_env`'s None arm removes the keys), so this is a hard failure, not a style note.
    if off:
        problems.append(
            f"the OFF arm must be empty, not falsy; it carries {sorted(off)}. An arm that sets a "
            "switch to \"\" is a different environment from one that never set it."
        )

    # Rule 1b -- exactly three treatment keys. A fourth would be a second variable.
    treatment = frozenset(on)
    if treatment != EXPECTED_DIFF:
        problems.append(
            f"the ON arm must be exactly {sorted(EXPECTED_DIFF)}; it is {sorted(treatment)}"
        )

    # Rule 2 -- the harness must never write the node's own settings. Jack derives all four from
    # these three, and a second writer makes the pair ambiguous about which value won.
    leaked = sorted(k for k in on if k.startswith("SAGE_"))
    if leaked:
        problems.append(
            f"the arm writes node settings directly: {leaked}. Jack delivers all four "
            f"({', '.join(NODE_VALUES_DERIVED)}) from the JACK_RERANK_* names; writing SAGE_* "
            "here would be a second writer of the same fields."
        )

    # Rule 3 -- the dialect must be one the product actually reads as TEI. A typo is silent
    # otherwise (from_value -> LlamaCpp -> /v1/rerank -> decoder rejects -> RRF fallback).
    kind = on.get(RERANK_KIND_SWITCH, "")
    if not kind:
        problems.append(f"{RERANK_KIND_SWITCH} is unset; the node's dialect then defaults")
    elif not _kind_resolves_to_tei(kind):
        problems.append(
            f"{RERANK_KIND_SWITCH}={kind!r} does not resolve to TEI: "
            "RerankKind::from_value reads anything but `tei` as llama.cpp, so the probe would hit "
            "/v1/rerank and the TEI decoder would reject every answer. Silent RRF fallback."
        )

    # Rule 4 -- the model label is a bare, non-empty name. Empty is the silent failure mode the
    # brief names; see the docstring for why it is unreachable through Jack's names but guarded
    # anyway (it is reachable on the node side).
    model = on.get(RERANK_MODEL_SWITCH, "")
    if not model.strip():
        problems.append(
            f"{RERANK_MODEL_SWITCH} is empty; an empty label reaches the node as an empty "
            "SAGE_RERANK_MODEL and the node reranks with no model named."
        )
    elif "/" in model and model.endswith((".bin", ".gguf", ".safetensors")):
        problems.append(
            f"{RERANK_MODEL_SWITCH}={model!r} looks like a weights path; the endpoint takes a "
            "bare model NAME."
        )

    # Rule 5 -- the endpoint is a base, not a full rerank path (the doubled-path 404 that
    # normalise_rerank_endpoint exists to prevent).
    url = on.get(RERANK_URL_SWITCH, "")
    if not url.strip():
        problems.append(f"{RERANK_URL_SWITCH} is unset; no remote target resolves and the node stays off")
    elif "/rerank" in url:
        problems.append(
            f"{RERANK_URL_SWITCH}={url!r} carries a rerank path; it is a BASE origin "
            "(the node appends /v1/rerank for llama.cpp, /rerank for TEI)"
        )

    # Rule 6 -- the scrub covers both the mode-deciding switch and every key an arm sets. Without
    # `SAGE_RERANK_ENABLED` in the scrub an inherited `=0` makes `RerankMode::Off` win at
    # sage_node.rs:6023, so the ON arm is never a remote and BOTH arms measure no reranker -- a
    # clean zero that reads as "the shared reranker changed nothing".
    if "SAGE_RERANK_ENABLED" not in SCRUB:
        problems.append(
            "SCRUB omits SAGE_RERANK_ENABLED: an inherited 0 resolves RerankMode::Off before the "
            "remote arm is considered (sage_node.rs:6023), making the ON arm inert"
        )
    unscrubbed = sorted(k for k in on if k not in SCRUB)
    if unscrubbed:
        problems.append(
            f"the ON arm sets keys the driver does not scrub: {unscrubbed}; an inherited value "
            "would survive a delta that only adds keys"
        )

    return problems


def assert_single_variable() -> set[str]:
    """The gate. Raises `ArmError` on any problem and returns the diff it verified."""
    problems = validate()
    if problems:
        raise ArmError(
            "rerank_arms: the pair would not measure the reranker alone:\n  "
            + "\n  ".join(problems)
        )
    return treatment_diff()


# --------------------------------------------------------------------------- self-test

def _mutated(**overrides: str) -> dict[str, dict[str, str]]:
    """A copy of ARMS with the ON arm overridden -- for proving each check can fail."""
    arms = {name: dict(env) for name, env in ARMS.items()}
    arms["on"].update(overrides)
    return arms


def _self_test() -> int:
    """Pure Python, no network, and able to fail: every check is proven to fire on a bad pair.

    A check that never fires is not a gate, it is a comment. Each `gone_wrong` case below is a
    realistic mistake -- a falsy control, a fourth variable, a mistyped dialect, an empty label, a
    full rerank path -- and each must produce a problem. The shipped pair must produce none.
    """
    failures: list[str] = []

    verdict = assert_single_variable()
    if verdict != set(EXPECTED_DIFF):
        failures.append(f"the shipped pair's diff is {sorted(verdict)}, not {sorted(EXPECTED_DIFF)}")
    if arm_env("off"):
        failures.append("the shipped OFF arm is not empty")
    if validate():
        failures.append(f"the shipped pair does not validate: {validate()}")

    # A pair whose CONTROL is falsy rather than absent. It carries the full ON treatment so the
    # incomplete-pair check cannot short-circuit the rule this case exists to exercise.
    falsy_control = {
        "off": {key: "" for key in ARMS["on"]},
        "on": dict(ARMS["on"]),
    }

    cases: tuple[tuple[str, dict[str, dict[str, str]], str], ...] = (
        ("a falsy control", falsy_control, "must be empty, not falsy"),
        # A fourth treatment key on top of the three. Built through `_mutated` so both arms exist
        # and the incomplete-pair check cannot answer this case instead of the one it is about.
        ("a fourth variable", _mutated(JACK_RERANK_API_KEY="x"), "exactly"),
        ("a mistyped dialect", _mutated(**{RERANK_KIND_SWITCH: "teii"}), "does not resolve to TEI"),
        ("the historical alias", _mutated(**{RERANK_KIND_SWITCH: "managed"}), "does not resolve"),
        ("an empty model", _mutated(**{RERANK_MODEL_SWITCH: ""}), "is empty"),
        ("a weights path", _mutated(**{RERANK_MODEL_SWITCH: "models/bge-reranker-v2-m3.bin"}), "weights path"),
        ("a full rerank path", _mutated(**{RERANK_URL_SWITCH: "http://h:8082/v1/rerank"}), "carries a rerank path"),
        ("a missing URL", _mutated(**{RERANK_URL_SWITCH: ""}), "is unset"),
        ("a direct SAGE_ write", _mutated(SAGE_RERANK_MODEL=RERANK_MODEL_DEFAULT), "node settings directly"),
        ("an incomplete pair", {"off": {}}, "pair"),
    )
    for label, arms, needle in cases:
        problems = validate(arms)
        if not any(needle in p for p in problems):
            failures.append(
                f"{label!r} was NOT caught (looked for {needle!r}; got {problems or 'no problems'})"
            )

    if failures:
        print(f"rerank-arms self-test: FAIL ({len(failures)} of {len(cases) + 3} expectations)")
        for f in failures:
            print(f"  {f}")
        return 1

    print(
        f"rerank-arms self-test: PASS — the shipped {ARM_PAIR} pair differs by exactly "
        f"{sorted(EXPECTED_DIFF)}; {len(cases)} bad pairs each caught by name."
    )
    print(
        "  off = {} (absent, the shipped default)   on = "
        f"{sorted(ARMS['on'])}"
    )
    print(f"  node receives all four: {', '.join(NODE_VALUES_DERIVED)} (ENABLED derived by the product)")
    return 0


def main(argv: list[str]) -> int:
    if "--self-test" in argv:
        return _self_test()
    print(
        "rerank_arms: no default action. This module defines the #747 arm pair for a runner to\n"
        "import; it starts nothing. Use --self-test to check the pair, or arm_env(arm) from a\n"
        "driver. The arms are executed on the Jetson or the Mac, by the supervisor.",
        file=sys.stderr,
    )
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
