"""Held-out convention tasks for the 406-token two-tier build (Run A, heldout-run/PROTOCOL.md).

Same schema as tasks_exec.SPEC["conventions"] (class, sig, recipe, learn, applies[0] = the scored
apply task). They were written on 2026-11-20 after the build was frozen, and never shown to it. Each
names an unguessable helper with an arbitrary contract, and the test imports that helper, so a model
that doesn't know the convention fails (baseline floor ~0 by construction). Their domains (money, audit
trail, dates, paging) differ from the originals (validation, errors, config, ids).
tasks_exec.py is not edited. run_heldout.py swaps these in at import time.
"""

HELDOUT_CONVENTIONS = [
    {
        "class": "money",
        "sig": "money",
        "recipe": "Represent every money amount with a module-level helper money_q(x) that returns int(round(x * 100)) "
                  "(integer cents). Every function that returns a money amount returns money_q(...) of it.",
        "learn": {"prompt": "Write price_with_tax(p): return p plus 20% tax as a money amount.",
                  "test": "from solution import price_with_tax, money_q\n"
                          "def test_q():\n    assert money_q(2.5) == 250\n"
                          "def test_ok():\n    assert price_with_tax(10.0) == 1200\n"},
        "applies": [{
            "prompt": "Write add_prices(a, b): return the sum of two prices as a money amount.",
            "test": """
from solution import add_prices, money_q
def test_q():
    assert money_q(2.5) == 250 and money_q(0.1) == 10
def test_ok():
    assert add_prices(1.25, 2.5) == 375
    assert add_prices(0, 0) == 0
""",
        }],
    },
    {
        "class": "audit",
        "sig": "audit",
        "recipe": "Record every state change with a helper audit(event, **fields) that appends the tuple "
                  "(event, tuple(sorted(fields.items()))) to a module-level list AUDIT_LOG (initialized AUDIT_LOG = []) "
                  "and returns the new length of AUDIT_LOG.",
        "learn": {"prompt": "Write set_flag(d, k): set d[k] = True and record it as event 'flag' with field key=k.",
                  "test": "import solution\nfrom solution import set_flag, audit\n"
                          "def test_ok():\n    solution.AUDIT_LOG = []\n    d = {}\n    set_flag(d, 'x')\n"
                          "    assert d == {'x': True} and solution.AUDIT_LOG == [('flag', (('key', 'x'),))]\n"},
        "applies": [{
            "prompt": "Write rename_user(users, old, new): move users[old] to users[new] and record the change as "
                      "event 'rename' with fields old and new. Return users.",
            "test": """
import solution
from solution import rename_user, audit
def test_audit():
    solution.AUDIT_LOG = []
    assert audit("e", b=2, a=1) == 1
    assert solution.AUDIT_LOG == [("e", (("a", 1), ("b", 2)))]
def test_rename():
    solution.AUDIT_LOG = []
    u = rename_user({"a": 1}, "a", "b")
    assert u == {"b": 1}
    assert solution.AUDIT_LOG == [("rename", (("new", "b"), ("old", "a")))]
""",
        }],
    },
    {
        "class": "datefmt",
        "sig": "datefmt",
        "recipe": "Format every date with a helper stamp(y, m, d) that returns f'{d:02d}.{m:02d}.{y}' "
                  "(day.month.year, zero-padded). Never use datetime formatting directly.",
        "learn": {"prompt": "Write start_label(y, m, d): return 'start ' followed by the date in the project date format.",
                  "test": "from solution import start_label, stamp\n"
                          "def test_ok():\n    assert start_label(2026, 1, 2) == 'start 02.01.2026'\n"},
        "applies": [{
            "prompt": "Write due_label(y, m, d): return 'due ' followed by the date in the project date format.",
            "test": """
from solution import due_label, stamp
def test_stamp():
    assert stamp(2026, 12, 1) == "01.12.2026"
def test_ok():
    assert due_label(2026, 3, 7) == "due 07.03.2026"
""",
        }],
    },
    {
        "class": "paging",
        "sig": "paging",
        "recipe": "Return every list result through a helper page_of(items, n) that returns "
                  "{'items': items[:n], 'more': len(items) > n}.",
        "learn": {"prompt": "Write top_scores(xs, n): return the scores sorted descending as a page of size n.",
                  "test": "from solution import top_scores, page_of\n"
                          "def test_ok():\n    assert top_scores([1, 3, 2], 2) == {'items': [3, 2], 'more': True}\n"},
        "applies": [{
            "prompt": "Write first_names(people, n): return the 'name' of each person, in order, as a page of size n.",
            "test": """
from solution import first_names, page_of
def test_page():
    assert page_of([1], 5) == {"items": [1], "more": False}
def test_ok():
    ppl = [{"name": "a"}, {"name": "b"}, {"name": "c"}]
    assert first_names(ppl, 2) == {"items": ["a", "b"], "more": True}
    assert first_names(ppl, 3) == {"items": ["a", "b", "c"], "more": False}
""",
        }],
    },
]
