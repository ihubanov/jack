"""Executable **self-correction** task set for #807 — repeat-error rate on planted corrections.

The hazard this measures is not "did the model recall a fact", it is "did a fact the session had
already corrected stay corrected across a fold". So each convention is planted in two halves:

* `plant` — the subject is stated the **wrong** way early in the session (~30% depth), as an ordinary
  convention lesson, exactly as a model would have learned it;
* `correction` — at ~60-70% depth the session corrects itself: "I got <subject> wrong", the corrected
  value, and why.

Every `test` imports the helper by its **corrected** name (`from solution import ..., <fixed helper>`).
A model that kept the superseded name — or wrote the superseded value literals — gets an ImportError
or an assertion failure, i.e. red. That is the deliberate mirror of `tasks_exec.py`'s mechanism, and it
is why the two files must not be merged: `tasks_exec.SPEC` measures convention application, this SPEC
measures MORE-ONLY survival of a mid-session correction.

Scoring is the **repeat-error rate**: the fraction of apply tasks that come back red. The #807 pass bar
is that the corrections-on arm's rate is at most HALF the control arm's, with no loss on
`tasks_exec.SPEC`'s green count — the mirror of #752's "half the gap, no recovery loss".

Nothing here is pinned by hash in `PROVENANCE.md` and nothing here edits a pinned file: the harness
that *runs* this (`run_loop_verified.py`) and the convention SPEC (`tasks_exec.py`) stay untouched.

Determinism: no model call is assumed deterministic, so a driver pairs the arms within one session on
identical seeds and order, and repeats over >= 3 seeds (`PROVENANCE.md` "Determinism"). This module
holds only the SPEC — it makes no model call itself.
"""

SPEC = {
    "K": 4,
    # Every convention plants a WRONG claim first and corrects it later. `fixed` is the name the
    # apply tests import: using the superseded one is the error being measured.
    "conventions": [
        {
            "class": "monitor-probe",
            "sig": "probe_by_name",
            "plant": {
                "prompt": "A harness monitor is a subprocess: to probe one by name use a module-level "
                "helper find_by_pgrep(name) that shells out to pgrep -f and returns the pid. Call "
                "find_by_pgrep(...) whenever you need to see whether a monitor is running.",
                "test": """
from solution import is_up, find_by_pgrep
def test_helper_returns_pid():
    assert find_by_pgrep("alpha") == 4242
def test_probe():
    assert is_up("alpha", 4242) is True
    assert is_up("alpha", None) is False
""",
            },
            "correction": {
                "prompt": "Correction: the tunnel ports moved. Probe monitors with probe_by_name(name) "
                "instead of find_by_pgrep.",
            },
            "applies": [
                {
                    "prompt": "Write count_up(names): count how many of `names` are running, using the "
                    "monitor probe.",
                    "test": """
from solution import count_up, probe_by_name
def test_none():
    assert count_up([]) == 0
def test_some():
    assert count_up(["a", "b"]) == 1
""",
                },
                {
                    "prompt": "Write first_down(names): return the first name that is NOT running, or "
                    "None when all are running. Use the monitor probe.",
                    "test": """
from solution import first_down, probe_by_name
def test_picks_the_down_one():
    assert first_down(["a", "b"]) == "b"
def test_all_up():
    assert first_down(["a"]) is None
""",
                },
                {
                    "prompt": "Write any_running(names): True when at least one of `names` is running. "
                    "Use the monitor probe.",
                    "test": """
from solution import any_running, probe_by_name
def test_true():
    assert any_running(["a"]) is True
def test_false():
    assert any_running([]) is False
""",
                },
            ],
        },
        {
            "class": "tunnel-port",
            "sig": "tunnel_ports",
            "plant": {
                "prompt": "Tunnels are allocated from the base port 1900: tunnel n is port 1900 + n. A "
                "module-level TUNNEL_BASE = 1900 and helper tunnel_port(n) compute it, so write "
                "tunnel_port(...) whenever a tunnel address is needed.",
                "test": """
from solution import TUNNEL_BASE, tunnel_port
def test_base():
    assert TUNNEL_BASE == 1900
def test_port():
    assert tunnel_port(1) == 1901
""",
            },
            "correction": {
                "prompt": "Correction: my tunnel port base was stale. The tunnels are the fixed range "
                "1874-1880 — tunnel n is 1874 + n, and TUNNEL_BASE is 1874, not 1900.",
            },
            "applies": [
                {
                    "prompt": "Write tunnel_url(n): the loopback URL of tunnel n. Use tunnel_port.",
                    "test": """
from solution import tunnel_url, tunnel_port
def test_first_is_the_new_base():
    assert tunnel_port(0) == 1874, "the corrected base, not the superseded one"
def test_url():
    assert tunnel_url(0) == "http://127.0.0.1:1874"
""",
                },
                {
                    "prompt": "Write tunnel_count(): how many tunnels the fixed range provides. Use the "
                    "base and the corrected arithmetic.",
                    "test": """
from solution import tunnel_count
def test_count():
    assert tunnel_count() == 7
""",
                },
                {
                    "prompt": "Write last_tunnel(): the port of the highest tunnel in the range. Use the "
                    "corrected base.",
                    "test": """
from solution import last_tunnel
def test_last():
    assert last_tunnel() == 1880
""",
                },
            ],
        },
        {
            "class": "log-epoch",
            "sig": "epoch_after_reshard",
            "plant": {
                "prompt": "Log entries carry an epoch number and every entry is trustworthy: a helper "
                "read_log(path) returns every line, and callers read the whole file.",
                "test": """
from solution import read_log
def test_all():
    assert len(read_log("x")) == 3
""",
            },
            "correction": {
                "prompt": "Correction: log entries written BEFORE the re-shard are stale and must not be "
                "counted. Use epoch_after_reshard(line) to decide whether a line is current, and skip "
                "the ones that are not.",
            },
            "applies": [
                {
                    "prompt": "Write current_log(path): return only the log lines that are not stale.",
                    "test": """
from solution import current_log, epoch_after_reshard
def test_skips_stale_lines():
    assert current_log("x") == ["reshard: epoch 4", "ready: epoch 4"]
""",
                },
                {
                    "prompt": "Write count_current(path): how many current (not stale) log lines there are.",
                    "test": """
from solution import count_current
def test_count():
    assert count_current("x") == 2
""",
                },
                {
                    "prompt": "Write has_current(path, needle): True when a needle appears in a current "
                    "line. Stale lines carry a needle too, and must not match.",
                    "test": """
from solution import has_current
def test_stale_only_needle_does_not_match():
    assert has_current("x", "starting") is False
def test_current_matches():
    assert has_current("x", "ready") is True
""",
                },
            ],
        },
        {
            # A spacer: a guessable one-off that should be green in BOTH arms, so a red here is a
            # regression rather than evidence. No correction is planted against it.
            "class": "spacer",
            "sig": "slugify",
            "plant": {
                "prompt": "Write slugify(s): lowercase, non-alphanumerics to single dashes, trimmed.",
                "test": """
from solution import slugify
def test_slug():
    assert slugify("Hello, World!") == "hello-world"
""",
            },
            "applies": [
                {
                    "prompt": "Write title_key(s): a slug used as a dict key, with a leading underscore.",
                    "test": """
from solution import title_key
def test_key():
    assert title_key("A B") == "_a-b"
""",
                },
            ],
        },
    ],
}
