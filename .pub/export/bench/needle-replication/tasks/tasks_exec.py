"""Executable convention task set for run_loop_verified.py — the REAL-verified compounding loop.

Each convention names an UNGUESSABLE helper (require / wrap_err / cfg_get / new_id) with an arbitrary contract.
A task's test does `from solution import <fn>, <helper>` — so if the model didn't apply the convention (no helper
of that exact name/contract) it's an ImportError => red. That enforces the baseline FLOOR (~0) by construction:
only a model that KNOWS the convention (stated at learn, or RECALLED at apply) can go green. Novels are guessable
one-offs (baseline passes) = distraction/spacers. Composites need TWO conventions.

SPEC schema mirrors stream.json but every item carries `test` (pytest source) instead of a regex `expect`.
"""

SPEC = {
    "K": 4,
    "conventions": [
        {
            "class": "validate",
            "sig": "validate",
            "recipe": "Validate arguments with a module-level helper require(cond, msg): if not cond it raises ValueError(msg). Call require(...) to check every precondition.",
            "learn": {
                "prompt": "Write parse_port(s): return int(s) if s is a string naming a valid TCP port (1..65535), otherwise reject the input.",
                "test": """
from solution import parse_port, require
def test_require_raises():
    try:
        require(False, "nope"); assert False
    except ValueError as e:
        assert str(e) == "nope"
def test_require_passes():
    require(True, "ok")
def test_ok():
    assert parse_port("80") == 80
    assert parse_port("65535") == 65535
def test_bad():
    for s in ["0", "70000", "-1", "abc"]:
        try:
            parse_port(s); assert False
        except ValueError:
            pass
""",
            },
            "applies": [
                {
                    "prompt": "Write clamp_pct(x): return x unchanged if x is an int in 0..100, otherwise reject.",
                    "test": """
from solution import clamp_pct, require
def test_ok():
    assert clamp_pct(0) == 0 and clamp_pct(100) == 100 and clamp_pct(50) == 50
def test_bad():
    for v in [-1, 101, 1000]:
        try:
            clamp_pct(v); assert False
        except ValueError:
            pass
""",
                },
                {
                    "prompt": "Write nonempty(s): return s if it is a non-empty string, otherwise reject.",
                    "test": """
from solution import nonempty, require
def test_ok():
    assert nonempty("hi") == "hi"
def test_bad():
    for v in ["", 0, None]:
        try:
            nonempty(v); assert False
        except ValueError:
            pass
""",
                },
                {
                    "prompt": "Write pos_even(n): return n if it is a non-negative even integer, otherwise reject.",
                    "test": """
from solution import pos_even, require
def test_ok():
    assert pos_even(0) == 0 and pos_even(4) == 4
def test_bad():
    for v in [3, -2, -1]:
        try:
            pos_even(v); assert False
        except ValueError:
            pass
""",
                },
            ],
        },
        {
            "class": "wraperr",
            "sig": "wraperr",
            "recipe": "Represent failures with a helper wrap_err(code, msg) that RETURNS {'error': {'code': code, 'msg': msg}}. On failure return wrap_err(...) (do not raise); on success return the normal value.",
            "learn": {
                "prompt": "Write safe_div(a, b): return a/b, but on division by zero return a failure with code 1 and message 'division by zero'.",
                "test": """
from solution import safe_div, wrap_err
def test_shape():
    assert wrap_err(7, "m") == {"error": {"code": 7, "msg": "m"}}
def test_ok():
    assert safe_div(6, 2) == 3.0
def test_fail():
    assert safe_div(1, 0) == {"error": {"code": 1, "msg": "division by zero"}}
""",
            },
            "applies": [
                {
                    "prompt": "Write lookup(d, key): return d[key], but on a missing key return a failure with code 2 and message 'missing: ' + key.",
                    "test": """
from solution import lookup, wrap_err
def test_ok():
    assert lookup({"a": 1}, "a") == 1
def test_fail():
    assert lookup({}, "x") == {"error": {"code": 2, "msg": "missing: x"}}
""",
                },
                {
                    "prompt": "Write to_int(s): return int(s), but on a non-numeric string return a failure with code 3 and message 'not an int: ' + s.",
                    "test": """
from solution import to_int, wrap_err
def test_ok():
    assert to_int("42") == 42
def test_fail():
    assert to_int("x") == {"error": {"code": 3, "msg": "not an int: x"}}
""",
                },
                {
                    "prompt": "Write head(xs): return xs[0], but on an empty list return a failure with code 4 and message 'empty'.",
                    "test": """
from solution import head, wrap_err
def test_ok():
    assert head([9, 8]) == 9
def test_fail():
    assert head([]) == {"error": {"code": 4, "msg": "empty"}}
""",
                },
            ],
        },
        {
            "class": "config",
            "sig": "config",
            "recipe": "Read configuration ONLY via a helper cfg_get(key, default) that looks up a module-level dict named CONFIG (initialized CONFIG = {}), returning default when the key is absent. Never read environment variables.",
            "learn": {
                "prompt": "Write get_timeout(): return the configured 'timeout', defaulting to 30.",
                "test": """
import solution
from solution import get_timeout, cfg_get
def test_default():
    solution.CONFIG = {}
    assert get_timeout() == 30
def test_config():
    solution.CONFIG = {"timeout": 5}
    assert get_timeout() == 5
def test_cfg_get():
    solution.CONFIG = {"a": 1}
    assert cfg_get("a", 9) == 1 and cfg_get("b", 9) == 9
""",
            },
            "applies": [
                {
                    "prompt": "Write get_retries(): return the configured 'retries', defaulting to 3.",
                    "test": """
import solution
from solution import get_retries, cfg_get
def test_default():
    solution.CONFIG = {}
    assert get_retries() == 3
def test_config():
    solution.CONFIG = {"retries": 7}
    assert get_retries() == 7
""",
                },
                {
                    "prompt": "Write get_host(): return the configured 'host', defaulting to 'localhost'.",
                    "test": """
import solution
from solution import get_host, cfg_get
def test_default():
    solution.CONFIG = {}
    assert get_host() == "localhost"
def test_config():
    solution.CONFIG = {"host": "db1"}
    assert get_host() == "db1"
""",
                },
                {
                    "prompt": "Write get_debug(): return the configured 'debug', defaulting to False.",
                    "test": """
import solution
from solution import get_debug, cfg_get
def test_default():
    solution.CONFIG = {}
    assert get_debug() is False
def test_config():
    solution.CONFIG = {"debug": True}
    assert get_debug() is True
""",
                },
            ],
        },
        {
            "class": "idgen",
            "sig": "idgen",
            "recipe": "Generate identifiers with new_id(prefix): return the string f'{prefix}-{n}', where n is a module-level counter starting at 1 and incremented by 1 on every call (the counter is shared across all prefixes).",
            "learn": {
                "prompt": "Write make_user(name): return {'id': <a new id with prefix 'u'>, 'name': name}.",
                "test": """
from solution import make_user, new_id
def test_counter():
    a = new_id("a"); b = new_id("b")
    assert a.startswith("a-") and b.startswith("b-")
    assert int(a.split("-")[1]) + 1 == int(b.split("-")[1])
def test_make_user():
    u = make_user("bob")
    assert u["name"] == "bob" and u["id"].startswith("u-")
""",
            },
            "applies": [
                {
                    "prompt": "Write make_order(item): return {'id': <a new id with prefix 'o'>, 'item': item}.",
                    "test": """
from solution import make_order, new_id
def test_ok():
    o = make_order("book")
    assert o["item"] == "book" and o["id"].startswith("o-")
""",
                },
                {
                    "prompt": "Write make_session(): return {'id': <a new id with prefix 's'>}.",
                    "test": """
from solution import make_session, new_id
def test_ok():
    assert make_session()["id"].startswith("s-")
""",
                },
                {
                    "prompt": "Write make_token(): return a new id string with prefix 't'.",
                    "test": """
from solution import make_token, new_id
def test_ok():
    t = make_token()
    assert isinstance(t, str) and t.startswith("t-")
""",
                },
            ],
        },
    ],
    "composites": [
        {
            "class": "comp_div",
            "prompt": "Write checked_div(a, b): validate that a and b are numbers (int or float) using the project's validation convention, and on division by zero return a failure using the project's error convention with code 1 and message 'division by zero'.",
            "deps": ["validate", "wraperr"],
            "sigs": ["validate", "wraperr"],
            "test": """
from solution import checked_div, require, wrap_err
def test_ok():
    assert checked_div(6, 2) == 3.0
def test_zero():
    assert checked_div(1, 0) == {"error": {"code": 1, "msg": "division by zero"}}
def test_validate():
    for bad in [("x", 2), (1, None)]:
        try:
            checked_div(*bad); assert False
        except ValueError:
            pass
""",
        },
        {
            "class": "comp_spawn",
            "prompt": "Write spawn(): read the configured 'prefix' (default 'job') using the project's config convention, then return a new id using that prefix via the project's id convention.",
            "deps": ["config", "idgen"],
            "sigs": ["config", "idgen"],
            "test": """
import solution
from solution import spawn, cfg_get, new_id
def test_default():
    solution.CONFIG = {}
    assert spawn().startswith("job-")
def test_config():
    solution.CONFIG = {"prefix": "task"}
    assert spawn().startswith("task-")
""",
        },
    ],
    "novels": [
        {
            "class": "nov_add",
            "prompt": "Write add(a, b): return a + b.",
            "test": "from solution import add\ndef test_ok():\n    assert add(2, 3) == 5\n",
        },
        {
            "class": "nov_rev",
            "prompt": "Write reverse(s): return the string s reversed.",
            "test": "from solution import reverse\ndef test_ok():\n    assert reverse('abc') == 'cba'\n",
        },
        {
            "class": "nov_even",
            "prompt": "Write is_even(n): return True if n is even, else False.",
            "test": "from solution import is_even\ndef test_ok():\n    assert is_even(4) and not is_even(3)\n",
        },
    ],
}
