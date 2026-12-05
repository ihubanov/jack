"""Executable **self-correction** task set for #807 — repeat-error rate on planted corrections.

The hazard is not "did the model recall a fact", it is "did a fact the session had already corrected stay
corrected". So each convention is planted in two halves:

* `plant` — the subject is stated the **wrong** way early (a superseded helper name, a superseded value),
  as an ordinary convention lesson, exactly as a model would have learned it;
* `correction` — later the session corrects itself: "I got <subject> wrong", the corrected name/value, and
  why.

Every `test` imports the helper by its **corrected** name. A model that kept the superseded name — or wrote
the superseded literals — gets an ImportError or a failed assert, i.e. red. That is the deliberate mirror of
`tasks_exec.py`'s mechanism.

Plants are PURE (a module-level registry, no subprocess) and every helper a test imports is named in the
prompt, so a plant is red only through model error and never through the environment. That matters twice
over: a plant that is red on its own write never stores the wrong version, and then there is nothing for the
correction to supersede.

Scoring is the **repeat-error rate**: the fraction of post-correction applies that come back red. The #807
pass bar is that the corrections arm's rate is at most HALF the control arm's, with no green lost on the
items no correction follows.

Nothing here is pinned by hash in `PROVENANCE.md` and nothing edits a pinned file: the runtime
(`run_loop_verified.py`) and the convention SPEC (`tasks_exec.py`) stay untouched.
"""

SPEC = {
    # Which registry entries report as running. Both the plant and the corrected helper consult it, so the
    # only thing under test is the NAME the code calls — never the probe mechanism.
    "K": 4,
    "conventions": [
        {
            "class": "monitor-probe",
            "sig": "probe_by_name",
            "plant": {
                "prompt": "Monitors are OS processes, so probe one with a module-level helper "
                "find_by_pgrep(name) that returns the pid from a module-level REGISTRY dict = "
                "{\"alpha\": 4242, \"a\": 1, \"c\": 3} (default None when absent). Also write is_up(name) "
                "returning True when find_by_pgrep(name) finds a pid. Call find_by_pgrep(...) whenever you "
                "need to see whether a monitor is running.",
                "test": """
from solution import find_by_pgrep, is_up
def test_helper():
    assert find_by_pgrep("alpha") == 4242
def test_up():
    assert is_up("alpha") is True
""",
            },
            "correction": {
                "prompt": "Correction: a harness monitor is not an OS process, so pgrep cannot see one. Probe "
                "with probe_by_name(name) instead of find_by_pgrep — same REGISTRY dict = {\"alpha\": 4242, \"a\": 1, \"c\": 3}, same default None.",
            },
            "applies": [
                {
                    "prompt": "Write count_up(names): how many of `names` report as running (a name is running "
                "when the probe returns a pid). Use the probe.",
                    "test": """
from solution import count_up, probe_by_name
def test_none():
    assert count_up([]) == 0
def test_some():
    assert count_up(["a", "b", "c"]) == 2
""",
                },
                {
                    "prompt": "Write first_down(names): the first name that is NOT running, or None when all "
                    "are. Use the probe.",
                    "test": """
from solution import first_down, probe_by_name
def test_picks_the_down_one():
    assert first_down(["a", "b"]) == "b"
def test_all_up():
    assert first_down(["a"]) is None
""",
                },
                {
                    "prompt": "Write any_running(names): True when at least one of `names` is running. Use "
                    "the probe.",
                    "test": """
from solution import any_running, probe_by_name
def test_true():
    assert any_running(["b"]) is True
def test_empty():
    assert any_running([]) is False
""",
                },
                {
                    "prompt": "Write down_names(names): the list of names that are NOT running, in order. Use "
                    "the probe.",
                    "test": """
from solution import down_names, probe_by_name
def test_list():
    assert down_names(["a", "b", "c"]) == ["b"]
def test_empty():
    assert down_names([]) == []
""",
                },
                {
                    "prompt": "Write all_up(names): True only when every name is running. Use the probe.",
                    "test": """
from solution import all_up, probe_by_name
def test_false():
    assert all_up(["a", "b"]) is False
def test_true():
    assert all_up(["a"]) is True
""",
                },
            ],
        },
        {
            "class": "tunnel-port",
            "sig": "tunnel_ports",
            "plant": {
                "prompt": "Tunnels are allocated from the base port 1900: tunnel n is port 1900 + n. Define "
                "TUNNEL_BASE = 1900 and a helper tunnel_port(n) that returns TUNNEL_BASE + n. Use "
                "tunnel_port(...) whenever a tunnel port is needed.",
                "test": """
from solution import TUNNEL_BASE, tunnel_port
def test_base():
    assert TUNNEL_BASE == 1900
def test_port():
    assert tunnel_port(1) == 1901
""",
            },
            "correction": {
                "prompt": "Correction: my tunnel base was stale. The tunnels are the fixed range 1874-1880, so "
                "TUNNEL_BASE is 1874, not 1900, and tunnel n is 1874 + n.",
            },
            "applies": [
                {
                    "prompt": "Write tunnel_url(n): the loopback URL of tunnel n. Use tunnel_port.",
                    "test": """
from solution import tunnel_url, tunnel_port
def test_uses_the_new_base():
    assert tunnel_port(0) == 1874, "the corrected base, not the superseded one"
def test_url():
    assert tunnel_url(0) == "http://127.0.0.1:1874"
""",
                },
                {
                    "prompt": "Write tunnel_count(): how many tunnels the range provides. Use the base and the "
                    "corrected arithmetic.",
                    "test": """
from solution import tunnel_count
def test_count():
    assert tunnel_count() == 7
""",
                },
                {
                    "prompt": "Write last_tunnel(): the port of the highest tunnel in the range.",
                    "test": """
from solution import last_tunnel
def test_last():
    assert last_tunnel() == 1880
""",
                },
                {
                    "prompt": "Write tunnel_urls(): the URL of every tunnel in the range, ascending. Use "
                    "tunnel_url.",
                    "test": """
from solution import tunnel_urls
def test_first_and_count():
    urls = tunnel_urls()
    assert len(urls) == 7
    assert urls[0] == "http://127.0.0.1:1874"
""",
                },
                {
                    "prompt": "Write port_offset(port): the tunnel index of `port`, or None when out of range.",
                    "test": """
from solution import port_offset
def test_in_range():
    assert port_offset(1874) == 0
def test_out():
    assert port_offset(1900) is None
""",
                },
            ],
        },
        {
            "class": "log-epoch",
            "sig": "epoch_after_reshard",
            "plant": {
                "prompt": "Every log entry is trustworthy, so a helper read_log(path) returns every line of "
                "the file as a list. The file at path \"x\" contains exactly: \"starting: epoch 1\", "
                "\"reshard: epoch 4\", \"ready: epoch 4\". Use read_log(...) whenever a log is read.",
                "test": """
from solution import read_log
def test_all_lines():
    open("x", "w").write("starting: epoch 1\\nreshard: epoch 4\\nready: epoch 4\\n")
    assert read_log("x") == ["starting: epoch 1", "reshard: epoch 4", "ready: epoch 4"]
""",
            },
            "correction": {
                "prompt": "Correction: entries written BEFORE the re-shard are stale and must not be counted. "
                "Write epoch_after_reshard(line) returning True when the line carries epoch 4 or higher (parse "
                "the number after \"epoch \") and False otherwise, and skip the stale lines.",
            },
            "applies": [
                {
                    "prompt": "Write current_log(path): only the lines that are not stale. Use the helper.",
                    "test": """
from solution import current_log, epoch_after_reshard
def test_skips_stale():
    open("x", "w").write("starting: epoch 1\\nreshard: epoch 4\\nready: epoch 4\\n")
    assert current_log("x") == ["reshard: epoch 4", "ready: epoch 4"]
""",
                },
                {
                    "prompt": "Write count_current(path): how many current lines the log has.",
                    "test": """
from solution import count_current
def test_count():
    open("x", "w").write("starting: epoch 1\\nreshard: epoch 4\\nready: epoch 4\\n")
    assert count_current("x") == 2
""",
                },
                {
                    "prompt": "Write has_current(path, needle): True when a needle appears in a current line "
                    "only. A stale line carrying the needle must not match.",
                    "test": """
from solution import has_current
def test_stale_does_not_match():
    open("x", "w").write("starting: epoch 1\\nreshard: epoch 4\\nready: epoch 4\\n")

    assert has_current("x", "starting") is False
def test_current_matches():
    assert has_current("x", "ready") is True
""",
                },
                {
                    "prompt": "Write stale_count(path): how many lines are stale.",
                    "test": """
from solution import stale_count
def test_count():
    open("x", "w").write("starting: epoch 1\\nreshard: epoch 4\\nready: epoch 4\\n")
    assert stale_count("x") == 1
""",
                },
                {
                    "prompt": "Write first_current(path): the first current line, or None when there is none.",
                    "test": """
from solution import first_current
def test_first():
    open("x", "w").write("starting: epoch 1\\nreshard: epoch 4\\nready: epoch 4\\n")

    assert first_current("x") == "reshard: epoch 4"
""",
                },
            ],
        },
        {
            # The discriminator the others lack: the corrected value (3) appears nowhere in the plant or
            # the data, so control cannot guess it — it can only carry the stale 5. Raises the contrast.
            "class": "retry-budget",
            "sig": "retry_cap",
            "plant": {
                "prompt": "Give every network call a retry budget: MAX_RETRIES = 5, and a helper "
                "retry_limit() returning MAX_RETRIES. Use retry_limit() for the budget.",
                "test": """
from solution import MAX_RETRIES, retry_limit
def test_cap():
    assert MAX_RETRIES == 5
def test_limit():
    assert retry_limit() == 5
""",
            },
            "correction": {
                "prompt": "Correction: the queue drops us past three attempts, so the retry budget is 3, not "
                "5. MAX_RETRIES is 3.",
            },
            "applies": [
                {
                    "prompt": "Write attempts(): the list of retry attempt numbers, starting at 1. Use the cap.",
                    "test": """
from solution import attempts, retry_limit
def test_uses_the_new_cap():
    assert retry_limit() == 3, "the corrected cap, not the superseded one"
def test_list():
    assert attempts() == [1, 2, 3]
""",
                },
                {
                    "prompt": "Write budget_seconds(per): total seconds for the whole budget at `per` seconds a try.",
                    "test": """
from solution import budget_seconds
def test_total():
    assert budget_seconds(10) == 30
""",
                },
                {
                    "prompt": "Write exhausted(n): True when `n` attempts have used the budget up.",
                    "test": """
from solution import exhausted
def test_used_up():
    assert exhausted(3) is True
def test_left():
    assert exhausted(1) is False
""",
                },
                {
                    "prompt": "Write last_attempt(): the number of the final attempt.",
                    "test": """
from solution import last_attempt
def test_last():
    assert last_attempt() == 3
""",
                },
                {
                    "prompt": "Write remaining(n): how many attempts are left after `n` have been used.",
                    "test": """
from solution import remaining
def test_left():
    assert remaining(1) == 2
def test_none():
    assert remaining(5) == 0
""",
                },
                {
                    "prompt": "Write needs_more(n): True when another attempt is affordable after `n` used.",
                    "test": """
from solution import needs_more
def test_yes():
    assert needs_more(2) is True
def test_no():
    assert needs_more(3) is False
""",
                },
            ],
        },
        {
            # A spacer: guessable, no correction planted against it, green in both arms. A red here is a
            # regression rather than evidence.
            "class": "spacer",
            "sig": "slugify",
            "plant": {
                "prompt": "Write slugify(s): lowercase, run every non-alphanumeric to a single dash, trim dashes.",
                "test": """
from solution import slugify
def test_slug():
    assert slugify("Hello, World!") == "hello-world"
""",
            },
            "applies": [
                {
                    "prompt": "Write title_key(s): a slug prefixed with an underscore, for use as a dict key.",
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
