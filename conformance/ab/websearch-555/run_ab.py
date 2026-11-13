#!/usr/bin/env python3
"""#555 §10 — the `WebSearch`-on-Squire A/B instrument, and the live acceptance run.

This directory is the instrument §10.5 specifies. It measures the three numbers §10.5 requires —
**answer quality** (claims carrying a URL), **pages opened per question** (§10.4's unit) and
**queries issued** — for two arms, and it is also the only place the §9.2 live observations can be
taken, because §9.2 names exactly two things no stub can stand in for:

  * the **solve actually succeeding** (§4) — a fake solver proves the ordering, not the solve;
  * a **real page truncating at a real length** (§6) with its true totals.

It never builds anything (#412: nothing compiles on the laptop) and it drives the **already-running
Squire on the Jetson** over its MCP SSE transport. It is not a crawler: one question, one result list,
human pace (§1, §5).

Arms (everything held fixed — same host, same profile, same questions):
    A = `JACK_WEBSEARCH_HUNCH_PICK` off  (the plain path — §10.2's shipped behaviour)
    B = `JACK_WEBSEARCH_HUNCH_PICK=1`    (Hunch picking, if a Hunch is provisioned)

**Arm B is expected to degrade to the plain path on a host with no Hunch provisioned, and that is a
SUCCESS, not an error** (§10.1: "If Hunch is unavailable … the counting still happens and the tool
still works"). The run records which path actually ran, so a degraded arm is visible as a recorded
fact rather than an assumed one.

**The captcha policy is one call, then the fallback (§4.0.1, operator ruling 2026-11).** A single
`playwright_captcha_solve` with Squire's internal round cap; a token means solved, and **no token
goes straight to the fallback engine**. The grid is **never retried** from this side: a pass costs
~50 s and a failure ~70 s ending in `retry_cap`, so a retry would spend another ~70 s to learn the
same thing. The grid is EXPERIMENTAL (passed live in 2 of 4 runs, headless) and the run records its
**outcome and elapsed seconds** so Jack's own headed-on-Xvfb rate is measured, not inherited.

The record this script emits is the §4.2 line the Rust seam parses, byte for byte:

    jack:websearch engine=google challenge=captcha solve=attempted fallback=no

so the ordering invariant `jack-dynmem::search_pick::fallback_is_ordered` can be checked against a
real run's record, not only against a synthetic list.

Modes
-----
  self-test   synthetic rows only; no Squire, no model, no network. Proves the scorer, the §4.3
              invariant checker and the §6.1 markers can actually FAIL (a check only ever seen to
              pass is not a gate).
  live        the acceptance run against the Squire on the Jetson (default host from
              `JACK_SQUIRE_ENDPOINT`, else the spec's `http://127.0.0.1:8477`).
  score       read a run directory and print the §10.5 numbers.
"""

import argparse
import json
import os
import queue
import re
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

DEFAULT_ENDPOINT = "http://127.0.0.1:8477"

# §3: Google primary; Bing, Brave, DuckDuckGo in that order. Deterministic order, not a set.
ENGINES = ("google", "bing", "brave", "duckduckgo")
ENGINE_URLS = {
    "google": "https://www.google.com/search?q={q}",
    "bing": "https://www.bing.com/search?q={q}",
    "brave": "https://search.brave.com/search?q={q}",
    "duckduckgo": "https://duckduckgo.com/?q={q}",
}

# §4.2's prefix, copied from `jack-dynmem::search_pick::SEARCH_RECORD_PREFIX`.
RECORD_PREFIX = "jack:websearch "

# §5: human pace. A person does not burst. The cap is per engine and the wait is stated in seconds.
RATE_CAP_PER_MIN = 6
RATE_WINDOW_SECS = 60

# §6.2: the existing result cap, kept, and it must MARK its cut.
MAX_RESULTS = 8

# §4 / the operator's reCAPTCHA ruling: the solver is asked FIRST and the rounds are capped.
# A grid cannot become an unbounded loop, and a failed solve always falls back.
SOLVE_ROUNDS = 4          # the ruling's budget: 1-4
SOLVE_TIMEOUT_SECS = 240  # a reCAPTCHA v2 grid solve was observed at 49s; leave room for retries


# ---------------------------------------------------------------------------------------------
# §4.2 record
# ---------------------------------------------------------------------------------------------

def record(engine, challenge, solve, fallback):
    """Emit one §4.2 record line, field order as tabled."""
    return (
        f"{RECORD_PREFIX}engine={engine} challenge={challenge} "
        f"solve={solve} fallback={'yes' if fallback else 'no'}"
    )


RECORD_RE = re.compile(
    r"^jack:websearch engine=(?P<engine>\w+) challenge=(?P<challenge>[\w-]+) "
    r"solve=(?P<solve>[\w-]+) fallback=(?P<fallback>yes|no)$"
)


def parse_record(line):
    """Parse a §4.2 line. `None` for anything unreadable — a parse miss, never a default."""
    m = RECORD_RE.match(line.strip())
    return m.groupdict() if m else None


def fallback_is_ordered(records):
    """§4.3: a `fallback=yes` attempt is legal only if some EARLIER attempt in the same call
    carries `solve=attempted` (whatever its outcome) or `challenge=hard-block`.

    Mirrors `jack-dynmem::search_pick::fallback_is_ordered`. `solve=failed` does NOT legalise a
    fallback: §4.3 says `attempted`, whatever the outcome — reading `failed` as sufficient would let
    "we never tried" pass as "we tried".
    """
    for i, r in enumerate(records):
        if r["fallback"] != "yes":
            continue
        earlier = records[:i]
        if not any(
            e["solve"] == "attempted" or e["challenge"] == "hard-block" for e in earlier
        ):
            return False
    return True


# ---------------------------------------------------------------------------------------------
# §5 rate cap
# ---------------------------------------------------------------------------------------------

class RateCap:
    """A queries-per-minute cap per engine, enforced here rather than left to judgement (§5).

    A burst is REFUSED, and the refusal carries engine, cap and wait — it is never a silent sleep
    and never a partial list presented as complete.
    """

    def __init__(self, cap=RATE_CAP_PER_MIN, window=RATE_WINDOW_SECS, clock=time.monotonic):
        self.cap = cap
        self.window = window
        self.clock = clock
        self.hits = {e: [] for e in ENGINES}

    def check(self, engine):
        """Return `None` when allowed, else the refusal text §5 pins."""
        now = self.clock()
        seen = [t for t in self.hits[engine] if now - t < self.window]
        self.hits[engine] = seen
        if len(seen) >= self.cap:
            wait = int(self.window - (now - seen[0])) + 1
            return (
                f"WebSearch: {engine} rate limit — at most {self.cap} queries/minute "
                f"(human pace). Retry in {wait}s."
            )
        seen.append(now)
        return None


# ---------------------------------------------------------------------------------------------
# §10.4 the page-opened unit
# ---------------------------------------------------------------------------------------------

def pages_opened(visits):
    """§10.4: distinct (question, resolved URL) pairs that were opened, engine pages excluded.

    Mirrors `jack-dynmem::search_pick::pages_opened`. A screenshot-only visit counts (rule 1); a
    screenshot on an already-counted page adds zero (rule 2); dedup across variants (rule 3); engine
    and result-list pages are not counted (rule 4).
    """
    seen = set()
    for v in visits:
        if not (v.get("extracted") or v.get("screenshotted")):
            continue
        if is_engine_page(v["url"]):
            continue
        seen.add((v["question"], v["url"]))
    return len(seen)


def is_engine_page(url):
    """§10.4 rule 4: a search-engine or result-list page is the query, not a result."""
    rest = url.split("://", 1)[1] if "://" in url else url
    host = re.split(r"[/?#]", rest, maxsplit=1)[0]
    host = host.rsplit("@", 1)[-1].split(":")[0].lower()
    if host.startswith("www."):
        host = host[4:]
    return host in ("google.com", "bing.com", "search.brave.com", "duckduckgo.com")


# ---------------------------------------------------------------------------------------------
# §6.1 markers: truncation is marked, a failure is never an empty page
# ---------------------------------------------------------------------------------------------

def list_marker(total, shown):
    """§6.1 case 1: a result list cut by the cap says so, with counts."""
    if total <= shown:
        return ""
    return f"showing {shown} of {total} results; {total - shown} more results omitted"


def page_marker(total_lines, shown_lines):
    """§6.1 case 1 for a page read: the cut is stated, with the page's own totals."""
    if total_lines <= shown_lines:
        return ""
    return f"showing lines 1-{shown_lines} of {total_lines}"


def load_failure(status, engine, url):
    """§6.1 case 2: a failed load is NAMED, carrying status, engine and URL. Never `No results`."""
    return f"WebSearch: page did not load — {status} from {engine} at {url}."


def unreachable(endpoint, setting, error):
    """§7: an unreachable host names the endpoint, the setting verbatim, and the transport error."""
    return (
        f"WebSearch: Squire unreachable — {endpoint} ({setting}) — {type(error).__name__}: {error}"
    )


# ---------------------------------------------------------------------------------------------
# Squire MCP over SSE
# ---------------------------------------------------------------------------------------------

class Squire:
    """Minimal MCP client: SSE for the endpoint event and responses, POST for requests."""

    def __init__(self, base, timeout=45):
        self.base = base.rstrip("/")
        self.timeout = timeout
        self.q = queue.Queue()
        self.endpoint = None
        self._next_id = 0
        self._thread = None

    def connect(self):
        req = urllib.request.Request(
            self.base + "/sse", headers={"Accept": "text/event-stream"}
        )
        self._resp = urllib.request.urlopen(req, timeout=self.timeout)

        def pump():
            for raw in self._resp:
                line = raw.decode("utf-8", "replace").rstrip("\n")
                if line:
                    self.q.put(line)

        self._thread = threading.Thread(target=pump, daemon=True)
        self._thread.start()

        deadline = time.time() + 10
        while time.time() < deadline:
            try:
                line = self.q.get(timeout=1)
            except queue.Empty:
                continue
            if line.startswith("data:") and "/messages" in line:
                self.endpoint = line[5:].strip()
                break
        if not self.endpoint:
            raise RuntimeError("no endpoint event from Squire /sse")
        self._rpc("initialize", {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "jack-555-ab", "version": "0"},
        })
        self._notify("notifications/initialized")
        return self

    def _post(self, obj):
        req = urllib.request.Request(
            self.base + self.endpoint,
            data=json.dumps(obj).encode(),
            headers={"Content-Type": "application/json"},
        )
        urllib.request.urlopen(req, timeout=self.timeout)

    def _notify(self, method, params=None):
        body = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            body["params"] = params
        self._post(body)

    def _rpc(self, method, params, wait=60):
        self._next_id += 1
        rid = self._next_id
        self._post({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        deadline = time.time() + wait
        while time.time() < deadline:
            try:
                line = self.q.get(timeout=1)
            except queue.Empty:
                continue
            if not line.startswith("data:"):
                continue
            payload = line[5:].strip()
            try:
                obj = json.loads(payload)
            except ValueError:
                continue
            if obj.get("id") == rid:
                return obj
        raise TimeoutError(f"{method} timed out")

    def call(self, name, arguments, wait=90):
        """Call a tool and return its first text content, plus whether it reported an error."""
        resp = self._rpc("tools/call", {"name": name, "arguments": arguments}, wait=wait)
        result = resp.get("result", {})
        blocks = result.get("content") or []
        text = "\n".join(b.get("text", "") for b in blocks if b.get("type") == "text")
        return text, bool(result.get("isError"))

    def tools(self):
        resp = self._rpc("tools/list", {}, wait=60)
        return [t["name"] for t in resp.get("result", {}).get("tools", [])]


# JS run in the page to classify what we actually got and pull the result list.
#
# Two facts about real engine pages, both measured on the Jetson host and neither guessable from
# the spec, decide this script:
#
#   1. Google does NOT put the result URL in the anchor. The anchor's href is an opaque
#      `/goto?url=<token>&gsessionid=…` blob. Selecting `a[href^="http"]` therefore matches ZERO
#      result links on a page that plainly has nine of them (`#search h3` count 9, absolute
#      anchors 0). The first version of this probe did exactly that and reported every reachable
#      Google page as "unreadable page" — the instrument blaming the host for its own bug.
#   2. The readable destination on Google is the `cite` element inside the result block; on Bing
#      the result block is `li.b_algo`/`div.b_algo` with an `h2`, and its `cite` is truncated with
#      a literal `…`. So a recovered URL is a *displayed* URL, not always a fetchable one.
#
# That second point is why `url_is_fetchable` exists below: a claim may honestly carry the URL the
# engine showed without this instrument pretending it can open it. §3 ships a URL, it does not
# promise the instrument resolved one.
PROBE_JS = r"""
(() => {
  const href = location.href;
  const body = (document.body && document.body.innerText) || "";
  const lower = body.toLowerCase();
  const hasCaptchaForm = !!document.querySelector(
    '#captcha-form, .g-recaptcha, iframe[src*="recaptcha"], iframe[title*="captcha" i]'
  );
  const looksSorry = /\/sorry\//.test(href);
  const unusual = lower.includes("unusual traffic") || lower.includes("our systems have detected");
  const challenge = (hasCaptchaForm || looksSorry || unusual)
      ? (/recaptcha/i.test(document.documentElement.innerHTML) ? "captcha-recaptcha" : "captcha")
      : "none";

  const results = [], seen = new Set();
  function push(title, url) {
    title = (title || '').trim();
    url = (url || '').trim();
    if (!title || title.length < 3 || !url) return false;
    const k = title + '|' + url;
    if (seen.has(k)) return false;
    seen.add(k);
    results.push({ title: title.slice(0, 200), url: url.slice(0, 300) });
    return results.length >= 40;
  }

  // A displayed cite is a BREADCRUMB (`https://docs.redhat.com › html`), not something a browser
  // can open: Google and Bing truncate the intermediate path with a literal ellipsis. Prefer the
  // anchor's real href and fall back to the breadcrumb only when there is no usable link. The old
  // precedence did the opposite — `cite.innerText` was almost always non-empty, so the href branch
  // never ran, and all ten results came back as unfetchable strings. That is why §10.4 read 0.0
  // pages-per-question even while pages were being opened by hand.
  function pickUrl(a, cite) {
    const shown = cite ? cite.innerText.trim().split('\n')[0] : '';
    if (a) {
      try {
        const u = new URL(a.getAttribute('href') || a.href, location.href);
        // Search engines wrap some results in their own redirect: /url?q=… (Google), /goto?… (Bing).
        if (u.pathname === '/url' || u.pathname === '/goto') {
          const q = u.searchParams.get('q') || u.searchParams.get('url');
          if (q && /^https?:\/\//.test(q)) return q;
        }
        if (/^https?:$/.test(u.protocol) && !/google\.[a-z.]+\/(url|search)/.test(u.href)) {
          return u.href;
        }
      } catch (e) {}
    }
    return shown;
  }

  // Pass 1 — heading-anchored (Google, and Bing's markup): walk every h3, take its block's cite.
  for (const h of document.querySelectorAll('h3')) {
    const a = h.closest('a');
    const block = h.closest('div[data-ved], div.N54PNb, li.b_algo, div.b_algo, div.g');
    const cite = block ? block.querySelector('cite') : null;
    if (push(h.innerText, pickUrl(a, cite))) break;
  }
  // Pass 2 — result-block shape, for engines whose headings are h2 (Bing's b_algo).
  if (results.length === 0) {
    for (const b of document.querySelectorAll('li.b_algo, .b_algo, #links .result, .result')) {
      const h = b.querySelector('h2, h3');
      const a = h ? h.closest('a') : b.querySelector('a[href^="http"]');
      const cite = b.querySelector('cite');
      if (push(h ? h.innerText : '', pickUrl(a, cite))) break;
    }
  }
  return JSON.stringify({
    href, challenge, results,
    bodyChars: body.length,
    textLines: body.split('\n').length
  });
})()
"""


def url_is_fetchable(url):
    """A displayed engine URL is not always a URL one can open.

    Google and Bing both truncate the cite with a literal ellipsis (`https://docs.nvidia.com › ...`).
    Such a string is evidence of *which site* a result came from and is what the model would see,
    but it is not a URL this instrument can visit — so it is counted as a carried URL and flagged
    as not fetchable, rather than silently treated as resolved.
    """
    if not url:
        return False
    if any(tok in url for tok in ("…", " › ", "...", " ", "›")):
        return False
    return url.startswith("http")


def classify(text):
    """Extract the JS return value from a Squire `playwright_evaluate` reply.

    Squire does not hand back the bare value: it replies with a human wrapper —

        Script executed successfully.
        Result: {"href":"…","challenge":"none","results":[…]}

    so parsing the reply as-is is a parse miss on every successful call. That produced a run in
    which three reachable pages (Google answered 200) were all reported as "unreadable page" —
    the instrument blaming the host for its own bug. The wrapper is stripped here, and anything
    that is still not JSON stays a parse miss rather than a default.
    """
    s = text.strip()
    if not s:
        return None
    if "Result: " in s:
        s = s.split("Result: ", 1)[1].strip()
    try:
        v = json.loads(s)
    except ValueError:
        return None
    if isinstance(v, str):
        # A doubly-encoded reply (`Result: "{\"href\":…}"`) parses once more into its payload. But
        # a PLAIN page body is also a JSON string — `Result: "This domain is…\n…"` — and that must
        # be returned as text, not discarded. Returning None here made every successfully-navigated
        # page read as unreadable, which reported §10.4's pages-per-question as 0.0 while a page
        # had in fact been opened: the exact "number that meets the spec's shape while violating
        # its definition" this instrument exists to avoid.
        try:
            return json.loads(v)
        except ValueError:
            return v
    return v


HEADLESS_EXPRESSION = (
    "({ webdriver: navigator.webdriver === true,"
    " userAgent: navigator.userAgent || '',"
    " plugins: (navigator.plugins ? navigator.plugins.length : 0),"
    " languages: (navigator.languages ? navigator.languages.length : 0),"
    " outerWidth: window.outerWidth || 0,"
    " outerHeight: window.outerHeight || 0 })"
)


def headless_signals(sq):
    """What the page itself can see about the browser (#555).

    Field names mirror crates/jack-tools/src/browser_display.rs::HeadlessSignals one-for-one, so
    the live check and the Rust unit check assert the same set. A probe that fails returns the
    signals dict that FAILS every check, never an empty dict — "we could not ask" is not "it is
    clean", and only the second is safe to search with.
    """
    text, err = sq.call("playwright_evaluate", {"script": HEADLESS_EXPRESSION}, wait=60)
    if err or not text:
        return {"error": str(err or "no reply")}
    parsed = classify(text)
    return parsed if isinstance(parsed, dict) else {"error": f"unparseable probe: {text[:200]}"}


def headless_problems(signals):
    """Every headless tell in `signals`, ordered by how strongly it identifies headless.

    Mirrors browser_display::HeadlessSignals::problems so a disagreement between the Rust check
    and this instrument shows up as a failing live run rather than as a silently weaker test.
    """
    if "error" in signals:
        return [f"the check could not be performed ({signals['error']})"]
    problems = []
    if signals.get("webdriver"):
        problems.append("navigator.webdriver is true")
    if "HeadlessChrome" in (signals.get("userAgent") or ""):
        problems.append("the user agent contains HeadlessChrome")
    if not signals.get("plugins"):
        problems.append("navigator.plugins is empty")
    if not signals.get("languages"):
        problems.append("navigator.languages is empty")
    w, h = signals.get("outerWidth") or 0, signals.get("outerHeight") or 0
    if not w or not h:
        problems.append("the window reports no size")
    elif (w, h) == (800, 600):
        problems.append("the window is the 800x600 headless default")
    return problems


def search_engine(sq, engine, query, session_urls):
    """One engine attempt. Returns (record_line, probe, error_text_or_None)."""
    url = ENGINE_URLS[engine].format(q=urllib.parse.quote_plus(query.replace(" ", "+")))
    try:
        text, err = sq.call("playwright_navigate", {"url": url, "waitUntil": "domcontentloaded"}, wait=90)
    except Exception as e:  # unreachable / timeout / protocol error
        return None, None, unreachable(sq.base, "JACK_SQUIRE_ENDPOINT", e)
    if err:
        return None, None, load_failure("tool error", engine, url)
    ev, ev_err = sq.call("playwright_evaluate", {"script": PROBE_JS}, wait=90)
    probe = classify(ev)
    if probe is None:
        return None, None, load_failure("unreadable page", engine, url)
    return None, probe, None


# The solver's outcomes, read from Squire's own wording rather than guessed:
#   1.34.6 reCAPTCHA emits `Captcha recaptcha v2: pass`     (captcha-recaptcha.js:801)
#   1.34.6 dial solver emits `Solved in 12s.`               (captcha.js:622)
# `not solved` is tested before `solved in`, because the failure string contains the success one.
# The markers are anchored (`": pass"`, `"status":"pass"`) so "password" is not a solve — but the
# colon is preceded by the version tag ("v2: pass"), so the anchor must not eat the space before it.
SOLVE_SUCCESS = (": pass", '"status":"pass"', "solved in ")
SOLVE_NEGATED = ("not solved",)

# The grid is EXPERIMENTAL (operator ruling, 2026-11): its live proof is disputed and only unit
# tests cover it. So the live run records what ACTUALLY happened, never an implication that a
# unit-tested path was proven live. The three outcomes are mutually exclusive and all three are
# legitimate evidence — "never appeared" is not a failure of the run.
GRID_NEVER = "never-appeared"
GRID_PASSED = "passed"
GRID_FAILED = "failed"


def grid_outcome(challenge, reply):
    """Which grid outcome this solve attempt produced, named honestly.

    `challenge` is the classification from the page (`captcha`, `captcha:recaptcha`, ...) and
    `reply` is the solver's own wording. A run where no grid appeared is `never-appeared` — the
    common case on a checkbox page — and must not be reported as either a pass or a failure.
    """
    low = (reply or "").lower()
    saw_grid = "grid" in low or "tiles" in low or "needs_answer" in low
    if not saw_grid and "recaptcha" not in (challenge or "").lower():
        return GRID_NEVER
    if not saw_grid:
        # A reCAPTCHA page that produced no grid wording at all: the checkbox path, not the grid.
        return GRID_NEVER
    if "needs_answer" in low or "not solved" in low:
        return GRID_FAILED
    if any(ok in low for ok in SOLVE_SUCCESS):
        return GRID_PASSED
    return GRID_FAILED


def classify_solve(reply):
    """`attempted` (cleared), `failed` (ran, did not clear), or `absent` (no solver registered)."""
    low = (reply or "").lower()
    if any(marker in low for marker in ("no such tool", "unknown tool", "tool not found",
                                        "method not found")):
        return "absent"
    if any(neg in low for neg in SOLVE_NEGATED):
        return "failed"
    # Matched as the solvers emit them. A bare `"pass" in reply` would read "password field" or
    # "the challenge passed over" as a solve.
    if any(ok in low for ok in SOLVE_SUCCESS):
        return "attempted"
    # An empty reply is not a pass: it is a host whose solver does not recognise this challenge.
    # Measured on the live Jetson, which runs Squire 1.34.5 (dial-only) and answers a reCAPTCHA
    # page with nothing at all. Ran but said none of the above — an unverified v3 token, a
    # `needs_answer` grid, a `retry_cap`: all of them this attempt failing, never a claimed pass.
    return "failed"


def solve_captcha(sq, challenge):
    """ONE solve call, then the caller takes §4's mandatory fallback. Never a retry.

    Operator ruling (2026-11), from the verified run logs:

      - Squire's reCAPTCHA **image grid** passed live on Google's demo in **2 of 4** runs.
      - A pass takes about **50 s**; a failure takes about **70 s** and ends in `retry_cap` with
        **no token**.
      - Those runs were **headless**; ours is headed on Xvfb, so our own rate is measured here
        rather than assumed from theirs.

    So the policy is one call with **Squire's own internal round cap** (`maxAttempts`), and then:
    a token means the solve succeeded, and **no token means go straight to the fallback engine**.
    The grid is not retried from this side — a second call would spend another ~70 s to learn the
    same thing, and would turn a bounded failure into an unbounded one.
    """
    started = time.monotonic()
    try:
        reply, err = sq.call(
            "playwright_captcha_solve",
            {"provider": "auto", "maxAttempts": SOLVE_ROUNDS},
            wait=SOLVE_TIMEOUT_SECS,
        )
    except Exception as e:
        return "failed", f"solver unreachable: {e}", round(time.monotonic() - started, 1)
    elapsed = round(time.monotonic() - started, 1)
    if err:
        return classify_solve(err), f"solver error: {err[:120]}", elapsed
    outcome = classify_solve(reply)
    head = (reply or "").strip().splitlines()[:1]
    return outcome, (head[0][:120] if head else "no reply"), elapsed


# ---------------------------------------------------------------------------------------------
# self-test: prove the checks can FAIL
# ---------------------------------------------------------------------------------------------

def self_test():
    fails = []

    def check(name, cond):
        print(("  ok:   " if cond else "  FAIL: ") + name)
        if not cond:
            fails.append(name)

    print("== #555 the browser must not be detectable as headless ==")
    # The live run refuses to search when the page can tell it is a robot, so this check must be
    # shown to FIRE — a headless check that cannot fail is worse than none, because it reads as
    # proof that the browser is clean.
    headed = {"webdriver": False, "userAgent": "Mozilla/5.0 (X11; Linux x86_64) "
              "AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
              "plugins": 5, "languages": 2, "outerWidth": 1920, "outerHeight": 1080}
    headless = {"webdriver": True, "userAgent": "Mozilla/5.0 (X11; Linux x86_64) "
                "HeadlessChrome/131.0.0.0 Safari/537.36",
                "plugins": 0, "languages": 0, "outerWidth": 800, "outerHeight": 600}
    check("a headed browser passes", headless_problems(headed) == [])
    check("a headless browser is caught on every tell",
          len(headless_problems(headless)) == 5)
    check("it names navigator.webdriver", any("webdriver" in p
          for p in headless_problems(headless)))
    check("it names HeadlessChrome", any("HeadlessChrome" in p
          for p in headless_problems(headless)))
    check("it names the empty plugin list", any("plugins" in p
          for p in headless_problems(headless)))
    check("it names the empty languages", any("languages" in p
          for p in headless_problems(headless)))
    check("it names the 800x600 default window", any("headless default" in p
          for p in headless_problems(headless)))
    # One tell at a time must still be caught, or a single regression slips through.
    for field, value, needle in (("webdriver", True, "webdriver"),
                                 ("plugins", 0, "plugins"),
                                 ("languages", 0, "languages"),
                                 ("outerWidth", 0, "no size")):
        one = dict(headed)
        one[field] = value
        check(f"a lone `{field}` tell is caught",
              any(needle in p for p in headless_problems(one)))
    check("a lone HeadlessChrome token is caught",
          any("HeadlessChrome" in p for p in
              headless_problems({**headed, "userAgent": "Mozilla/5.0 HeadlessChrome/131.0"})))
    check("a lone 800x600 window is caught",
          any("headless default" in p for p in
              headless_problems({**headed, "outerWidth": 800, "outerHeight": 600})))
    # A real monitor can be 1024x768; only the specific headless default is a tell.
    check("a real 1024x768 window is not mistaken for headless",
          headless_problems({**headed, "outerWidth": 1024, "outerHeight": 768}) == [])
    # The dangerous one: a probe that could not run must REFUSE, not pass as clean.
    check("a probe that could not run refuses the search",
          headless_problems({"error": "timeout"}) != [])
    check("an empty reply refuses the search", headless_problems({}) != [])

    print("== #555 the grid outcome is reported honestly (it is EXPERIMENTAL) ==")
    # Operator ruling: the grid's live proof is disputed and only unit tests cover it. So the run
    # must be able to say "passed", "failed" or "never appeared", and must never let a unit-tested
    # path read as live-proven. These cases pin all three, because a classifier that can only
    # return one of them would hide a grid that never ran.
    check("a checkbox page with no grid wording never appeared",
          grid_outcome("captcha", "Captcha recaptcha v2: pass (49s)") == GRID_NEVER)
    check("a non-reCAPTCHA challenge never appeared",
          grid_outcome("captcha", "Solved in 12s.") == GRID_NEVER)
    check("a unit-tested grid pass is reported as passed",
          grid_outcome("captcha", '{"status":"pass","tiles":[0,2],"attempts":2}') == GRID_PASSED)
    check("a grid pass with no grid wording is not a grid pass",
          grid_outcome("captcha", '{"status":"pass"}') == GRID_NEVER)
    check("a needs_answer grid is reported as failed",
          grid_outcome("captcha", '{"status":"needs_answer"}') == GRID_FAILED)
    check("an unsolved grid is reported as failed",
          grid_outcome("captcha", "not solved: tiles could not be classified") == GRID_FAILED)
    check("the three outcomes are distinct",
          len({GRID_NEVER, GRID_PASSED, GRID_FAILED}) == 3)

    print("== #555 no-token means the fallback, not a grid retry ==")
    # Operator ruling, from the verified logs: a pass takes ~50 s, a failure takes ~70 s and ends in
    # `retry_cap` with no token. One call is the policy; a retry would spend another ~70 s to learn
    # the same thing, so the call site must have no loop. This pins the classification that decides
    # it: only a real token reads as `attempted`, and everything else hands over to the fallback.
    check("a retry_cap with no token is a failure, so the fallback runs",
          classify_solve("Captcha recaptcha v2: retry_cap\nno token") == "failed")
    check("a retry_cap is never read as a pass",
          classify_solve("retry_cap") == "failed")
    check("a token-less grid reply is a failure",
          classify_solve('{"status":"needs_answer","challenge":{}}') == "failed")
    check("a real token is the only attempt value",
          classify_solve('{"status":"pass","token":"03AOLTBL..."}') == "attempted")

    print("== §4.2 record round-trip ==")
    line = record("google", "captcha", "attempted", False)
    check(
        "record renders in the pinned field order",
        line == "jack:websearch engine=google challenge=captcha solve=attempted fallback=no",
    )
    check("record parses back", parse_record(line) == {
        "engine": "google", "challenge": "captcha", "solve": "attempted", "fallback": "no"})
    check("a missing field is a parse miss, not a default",
          parse_record("jack:websearch engine=google challenge=none solve=not-needed") is None)
    check("a foreign prefix is a parse miss",
          parse_record("engine=google challenge=none solve=not-needed fallback=no") is None)

    print("== §4 the solver's reply is read, not assumed (operator's reCAPTCHA ruling) ==")
    # The defect this pins: the run used to emit `solve=attempted` from the *challenge kind*
    # alone, without ever calling the solver — a record claiming an attempt that never happened.
    # These cases make "attempted" mean a real pass was read out of the solver's own reply.
    check("a real reCAPTCHA pass reads as attempted",
          classify_solve("Captcha recaptcha v2: pass (49s)\nclicked checkbox") == "attempted")
    check("the dial solver's success wording reads as attempted",
          classify_solve("Solved in 12s.\ndragged to 47.5\u00b0") == "attempted")
    check("a dial FAILURE does not read as success (it contains 'solved in')",
          classify_solve("Not solved in 30s.\nadjust angleScript") == "failed")
    check("an unverified v3 token is not a pass",
          classify_solve('Captcha recaptcha v3: unverified\n{"status":"unverified"}') == "failed")
    check("a needs_answer grid is this attempt failing, so it falls back",
          classify_solve('Captcha recaptcha v2: needs_answer\n{"status":"needs_answer"}') == "failed")
    check("an unregistered solver is 'absent', not 'failed'",
          classify_solve("Unknown tool \"playwright_captcha_solve\"") == "absent")
    check("an empty reply never reads as a pass",
          classify_solve("") == "failed" and classify_solve("  \n") == "failed")
    # The Jetson's measured behaviour: 1.34.5 is dial-only and answers a reCAPTCHA page with
    # nothing, so "absent" would be wrong (the tool IS registered) and "attempted" catastrophic.
    check("a registered-but-unrecognising solver is 'failed', not 'absent'",
          classify_solve("") == "failed")
    check("a loose 'pass' in prose is not a solve",
          classify_solve("typing into the password field") == "failed")

    print("== Squire's evaluate wrapper is stripped, not mistaken for a dead page ==")
    # This is the bug that made three reachable 200 pages read as "unreadable page": Squire answers
    # with a human wrapper, and a parser that ignores it reports the HOST as broken.
    wrapped = 'Script executed successfully.\nResult: {"href":"https://x.test/a","challenge":"none","results":[]}'
    check("a successful evaluate reply parses", classify(wrapped) is not None)
    check("the wrapper yields the real payload",
          (classify(wrapped) or {}).get("href") == "https://x.test/a")
    check("the wrapper is not misread as challenge",
          (classify(wrapped) or {}).get("challenge") == "none")
    check("a genuinely unreadable reply is still a parse miss",
          classify("Script executed successfully.\nResult: not json at all") is None)
    check("an empty reply is a parse miss, not a default", classify("") is None)
    # A PLAIN page body is a JSON string that does not itself contain JSON. It must come back as
    # text: returning None here made every opened page read as unreadable, so §10.4 reported 0.0
    # pages-per-question while a page had actually been visited.
    body = classify('Script executed successfully.\nResult: "This domain is for use in examples.\\n\\nMore text."')
    check("a plain page body is returned as text, not discarded", isinstance(body, str))
    check("that body is the page text itself, not the wrapper",
          body is not None and body.startswith("This domain"))

    print("== §4.3 ordering invariant, both ways ==")
    ok_solve = [parse_record(record("google", "captcha", "attempted", False)),
                parse_record(record("bing", "none", "not-needed", True))]
    check("a fallback after a solve attempt is ordered", fallback_is_ordered(ok_solve))
    ok_block = [parse_record(record("google", "hard-block", "not-needed", False)),
                parse_record(record("bing", "none", "not-needed", True))]
    check("a fallback after a hard block is ordered", fallback_is_ordered(ok_block))
    inverted = [parse_record(record("google", "captcha", "not-needed", False)),
                parse_record(record("bing", "none", "not-needed", True))]
    check("THE INVERSION IS CAUGHT (fallback with no solve attempt)", not fallback_is_ordered(inverted))
    first_fb = [parse_record(record("bing", "none", "not-needed", True))]
    check("a fallback as the first record is caught", not fallback_is_ordered(first_fb))
    never_tried = [parse_record(record("google", "captcha", "failed", False)),
                   parse_record(record("bing", "none", "not-needed", True))]
    check("a FAILED solve does not legalise a fallback", not fallback_is_ordered(never_tried))

    print("== §10.4 page-opened unit ==")
    check("a screenshot-only visit counts as 1",
          pages_opened([{"question": "q", "url": "https://a.test/x",
                         "extracted": False, "screenshotted": True}]) == 1)
    check("a screenshot on a counted page adds 0",
          pages_opened([{"question": "q", "url": "https://a.test/x", "extracted": True, "screenshotted": False},
                        {"question": "q", "url": "https://a.test/x", "extracted": False, "screenshotted": True}]) == 1)
    check("one URL for two questions is 2",
          pages_opened([{"question": "q1", "url": "https://a.test/x", "extracted": True},
                        {"question": "q2", "url": "https://a.test/x", "extracted": True}]) == 2)
    check("engine result pages are not counted",
          pages_opened([{"question": "q", "url": "https://www.google.com/search?q=x", "extracted": True},
                        {"question": "q", "url": "https://www.bing.com/search?q=x", "extracted": True}]) == 0)
    check("a lookalike host is NOT excluded",
          not is_engine_page("https://notgoogle.com/a"))

    print("== §5 rate refusal carries engine, cap and wait ==")
    t = {"v": 0.0}
    cap = RateCap(cap=2, window=60, clock=lambda: t["v"])
    check("first query allowed", cap.check("google") is None)
    check("second query allowed", cap.check("google") is None)
    refusal = cap.check("google")
    check("third is refused", refusal is not None)
    check("refusal names the engine", "google" in (refusal or ""))
    check("refusal states the cap", "2 queries/minute" in (refusal or ""))
    check("refusal states a concrete wait in seconds", re.search(r"Retry in \d+s\.", refusal or "") is not None)
    check("another engine is unaffected", cap.check("bing") is None)

    print("== §6.1 markers: truncation is stated, a failure is never empty ==")
    check("a cut list carries showing N of M",
          list_marker(23, 8) == "showing 8 of 23 results; 15 more results omitted")
    check("an uncut list carries no marker", list_marker(8, 8) == "")
    check("a cut page carries its own totals",
          page_marker(33417, 2000) == "showing lines 1-2000 of 33417")
    check("a failed load names status, engine and URL",
          load_failure("503", "google", "https://x.test") ==
          "WebSearch: page did not load — 503 from google at https://x.test.")
    check("a failed load never says No results", "No results" not in load_failure("503", "google", "u"))

    print("== §7 unreachable names the endpoint and the setting ==")
    msg = unreachable("http://127.0.0.1:8477", "JACK_SQUIRE_ENDPOINT", ConnectionRefusedError("refused"))
    check("names the endpoint in full", "http://127.0.0.1:8477" in msg)
    check("names the setting verbatim", "JACK_SQUIRE_ENDPOINT" in msg)
    check("carries a distinguishable transport error", "refused" in msg)

    print("== §10.5 scorer ==")
    rows = [
        {"arm": "A", "question": "q", "claims_with_url": 3, "claims": 5, "pages": 2, "queries": 1},
        {"arm": "A", "question": "r", "claims_with_url": 1, "claims": 4, "pages": 1, "queries": 2},
    ]
    s = score(rows)
    check("A answer quality is URL-carrying claims over claims",
          abs(s["A"]["answer_quality"] - (4 / 9)) < 1e-9)
    check("A pages per question is the mean",
          abs(s["A"]["pages_per_question"] - 1.5) < 1e-9)
    check("A queries issued is the mean", abs(s["A"]["queries_issued"] - 1.5) < 1e-9)

    print()
    if fails:
        print(f"SELF-TEST FAILED: {len(fails)} check(s): {fails}")
        return 1
    print("SELF-TEST OK: every check above ran, and the negative ones were shown to fire.")
    return 0


# ---------------------------------------------------------------------------------------------
# §10.5 scoring
# ---------------------------------------------------------------------------------------------

def score(rows):
    """§10.5's three numbers per arm. `answer_quality` is the fraction of claims carrying a URL
    (§3: a claim with no URL does not ship)."""
    arms = {}
    for arm in sorted({r["arm"] for r in rows}):
        sel = [r for r in rows if r["arm"] == arm]
        claims = sum(r["claims"] for r in sel)
        with_url = sum(r["claims_with_url"] for r in sel)
        n = len(sel) or 1
        arms[arm] = {
            "questions": len(sel),
            "answer_quality": (with_url / claims) if claims else 0.0,
            "pages_per_question": sum(r["pages"] for r in sel) / n,
            "queries_issued": sum(r["queries"] for r in sel) / n,
        }
    return arms


# ---------------------------------------------------------------------------------------------
# live run
# ---------------------------------------------------------------------------------------------

QUESTIONS = [
    "jetson agx orin default power mode",
    "nvidia nvpmodel jetson orin documentation",
    "linux cgroup v2 memory.max documentation",
]

# §7/§10.5: the gateway the session's own model uses. Answer generation is how "claims carrying a
# URL" (§10.5 axis 1) is actually counted, so it is a real step, not a decoration.
DEFAULT_CHAT_URL = "http://172.30.40.9:9510/v1/chat/completions"
DEFAULT_CHAT_MODEL = "nvidia/DeepSeek-V4.1-Flash-NVFP4"

# §10.5 requires the vision case be *recorded*, not skipped (§11.7: the capability-detection
# mechanism does not exist, and §11.7 also notes no page-screenshot tool is in the roster). The
# instrument records that absence rather than inventing a screenshot.
VISION_BLOCKER = (
    "unverified: §10.3/§11.7 — no mechanism exists to ask the configured model whether it sees "
    "images, and the Squire roster has no playwright_screenshot, so the vision channel cannot be "
    "entered. A text-only run is the only path that can ship; this is the §11.7 gap, not a pass."
)


def hunch_provisioned(endpoint):
    """Is a Hunch available to this run? §10.1 makes an absent Hunch a defined degradation.

    A Hunch here means the judge service the tree already knows (judge.rs: DEFAULT_JUDGE_URL
    http://127.0.0.1:8791, or JACK_JUDGE_URL). Nothing else counts as provisioned.

    **Probe the real protocol, not `/health`.** A `GET /health` returning 200 was the false
    positive this function first shipped with: 8791 answered 200 while running
    `vllm.entrypoints.openai.api_server --model gte-Qwen2-1.5B-instruct` — an embedding server,
    not a Hunch judge — so the run reported "Hunch provisioned" and then could not measure arm B.
    judge.rs sends `POST <url>/v1/judge`, so that is what is asked here. A 401 means something is
    listening but we hold no key (`JACK_JUDGE_API_KEY`, jack-config/src/lib.rs); that is "present
    but not measurable", which is a third answer and is reported as such rather than as True.
    """
    url = os.environ.get("JACK_JUDGE_URL", "http://127.0.0.1:8791").rstrip("/")
    body = json.dumps({"model": "", "context": "probe", "checks": {}}).encode()
    req = urllib.request.Request(
        url + "/v1/judge", data=body,
        headers={"Content-Type": "application/json"}, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=4) as resp:
            return True, url, f"POST /v1/judge -> {resp.status}"
    except urllib.error.HTTPError as e:
        if e.code in (401, 403):
            return False, url, (f"POST /v1/judge -> {e.code}: something is listening but we hold "
                                f"no key, so arm B is NOT MEASURABLE")
        if e.code == 404:
            return False, url, "POST /v1/judge -> 404: no judge route at this endpoint"
        return False, url, f"POST /v1/judge -> HTTP {e.code}"
    except Exception as e:
        return False, url, f"{type(e).__name__}: {e}"


def chat_claims(chat_url, model, question, results, timeout=120):
    """Ask the session's model to answer from the result list, then count §10.5 axis 1.

    The model is instructed to carry a URL on every claim and to answer "NO ANSWER" when the list
    does not support one — so a low count is a real quality reading and not an artifact of a prompt
    that forbids abstaining.
    """
    listing = "\n".join(f"- {r['title']} — {r['url']}" for r in results[:MAX_RESULTS]) or "(none)"
    body = {
        "model": model,
        "temperature": 0,
        "reasoning_effort": "none",
        "max_tokens": 400,
        "messages": [
            {"role": "system", "content":
             "Answer the user's question using ONLY the numbered search results given. "
             "Every factual claim you make must end with the source URL in parentheses. "
             "If the results do not support an answer, reply exactly: NO ANSWER"},
            {"role": "user", "content": f"Question: {question}\n\nSearch results:\n{listing}"},
        ],
    }
    try:
        req = urllib.request.Request(
            chat_url, data=json.dumps(body).encode(),
            headers={"Content-Type": "application/json"})
        d = json.load(urllib.request.urlopen(req, timeout=timeout))
        text = (d["choices"][0]["message"].get("content") or "").strip()
    except Exception as e:
        return 0, 0, f"answer unavailable — {type(e).__name__}: {e}"

    if text == "NO ANSWER" or not text:
        return 0, 0, None
    lines = [l.strip() for l in text.split("\n") if l.strip()]
    claims = [l for l in lines if len(l.split()) >= 4]
    with_url = [l for l in claims if "http" in l]
    return len(claims), len(with_url), None


def live(endpoint, out_dir, questions, chat_url=None, chat_model=None):
    os.makedirs(out_dir, exist_ok=True)
    chat_url = chat_url or os.environ.get("JACK_CHAT_URL", DEFAULT_CHAT_URL)
    chat_model = chat_model or os.environ.get("JACK_CHAT_MODEL", DEFAULT_CHAT_MODEL)
    evidence = {
        "endpoint": endpoint,
        "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "chat_url": chat_url,
        "vision": VISION_BLOCKER,
    }

    try:
        sq = Squire(endpoint).connect()
    except Exception as e:
        msg = unreachable(endpoint, "JACK_SQUIRE_ENDPOINT", e)
        evidence["unreachable"] = msg
        print(msg)
        with open(os.path.join(out_dir, "run.json"), "w") as f:
            json.dump(evidence, f, indent=2)
        return 2

    tools = sq.tools()
    evidence["tool_count"] = len(tools)
    evidence["has_captcha_solver"] = "playwright_captcha_solve" in tools
    evidence["hunch"] = hunch_provisioned(endpoint)[0]
    print(f"host reachable: {endpoint}; tools={len(tools)}; "
          f"captcha_solver={'PRESENT' if evidence['has_captcha_solver'] else 'ABSENT'}")
    ok, url, why = hunch_provisioned(endpoint)
    print(f"Hunch provisioned: {ok} ({url} — {why})")

    sq.call("create_session", {"platform": "web", "headless": False}, wait=120)

    # #555 operator ruling: never headless, never a visible window, never spoofed headers. The
    # launch arguments cannot prove any of that — a headed browser on the wrong display, or one
    # that quietly fell back to headless, looks identical from the outside. So ask the PAGE what
    # it sees, before spending an engine on it, and refuse to search if it can tell.
    signals = headless_signals(sq)
    evidence["headless_signals"] = signals
    problems = headless_problems(signals)
    evidence["headless_problems"] = problems
    if problems:
        msg = ("the browser is detectable as headless, so the live run is refused: "
               + "; ".join(problems))
        evidence["headless_refused"] = msg
        print(msg)
        with open(os.path.join(out_dir, "run.json"), "w") as f:
            json.dump(evidence, f, indent=2)
        return 3
    print(f"browser looks headed: webdriver={signals.get('webdriver')}, "
          f"plugins={signals.get('plugins')}, languages={signals.get('languages')}, "
          f"window={signals.get('outerWidth')}x{signals.get('outerHeight')}")

    cap = RateCap()
    rows, visits, all_records, truncations = [], [], [], []

    for q in questions:
        records, probed = [], None
        engine_used, fallback_used, queries, err_text = None, False, 0, None
        # Defined out here, not inside `if shown:` — a question whose engine returned nothing
        # still reaches the row below, and a name bound only on the non-empty path is a NameError
        # waiting for exactly the run where the engine blocks.
        carried = []

        refusal = cap.check("google")
        if refusal:
            print(refusal)
            rows.append({"arm": "A", "question": q, "claims": 0, "claims_with_url": 0,
                         "pages": 0, "queries": 0, "refused": refusal})
            continue
        queries += 1
        _, probe, err = search_engine(sq, "google", q, None)
        if err:
            err_text = err
            print(err)
            records.append(record("google", "hard-block", "not-needed", False))
        elif probe:
            probed = probe
            engine_used = "google"
            ch = probe.get("challenge", "none")
            if ch.startswith("captcha"):
                # §4 + the operator ruling: the Squire solver runs FIRST, and a fallback to
                # another engine is MANDATORY when it does not clear.
                #
                # The solve is actually CALLED. It used to be inferred from the challenge kind
                # (`"failed" if "recaptcha" in ch else "attempted"`), which emitted
                # `solve=attempted` on the dial path without ever asking the solver — a record
                # claiming an attempt that never happened, and the one thing §4.2's record exists
                # to prevent. Whether reCAPTCHA clears is now measured, not assumed.
                solve, detail, solve_secs = solve_captcha(sq, ch)
                records.append(record("google", "captcha", solve, False))
                print(f"  solve: {solve} ({detail}) in {solve_secs}s")
                # #555 operator ruling: the grid is EXPERIMENTAL and its live proof is disputed, so
                # report the outcome honestly — "passed", "failed" and "never-appeared" are all
                # legitimate, and none of them may be described as proven. Time is recorded because
                # the reference numbers (pass ~50 s, failure ~70 s ending in retry_cap) were measured
                # on a HEADLESS browser, and ours is headed on Xvfb, so our rate is measured, not
                # inherited.
                grid = grid_outcome(ch, detail)
                evidence.setdefault("grid_outcomes", []).append(
                    {"question": q, "outcome": grid, "seconds": solve_secs, "detail": detail})
                print(f"  grid: {grid} in {solve_secs}s (experimental — unit tests only; "
                      f"no live pass claimed)")
                # NO RETRY. One call, then §4's mandatory fallback: a second call would spend
                # another ~70 s to learn the same thing.
                if solve != "attempted":
                    fallback_used = True
                    queries += 1
                    fb = cap.check("bing")
                    if fb:
                        print(fb)
                    else:
                        _, probe2, err2 = search_engine(sq, "bing", q, None)
                        records.append(record("bing", "none", "not-needed", True))
                        if probe2 and not err2:
                            probed, engine_used = probe2, "bing"
            else:
                records.append(record("google", "none", "not-needed", False))

        results = (probed or {}).get("results") or []
        shown = results[:MAX_RESULTS]
        marker = list_marker(len(results), len(shown))

        # §10.4 counts pages *opened*, not results *listed*. Marking every listed result
        # `extracted: True` inflated pages-per-question to the length of the result list (7.67 on
        # the live run) when exactly one page had actually been navigated — a number that met the
        # spec's shape while violating its definition. A listed result that is never opened is
        # carried evidence (it is what the model sees and cites), not a visit.
        #
        # §6.1 / §9.2: a real page truncating at a real length, with its own totals. This is the
        # second live-only observation, and it is taken here rather than asserted. It is also the
        # only page this run opens, so it is where the §10.4 visit is recorded — after the read,
        # so a page that failed to load is not counted as opened.
        if shown:
            # §6.1/§10.4: only a URL that can actually be OPENED is a visit. Two things made this
            # read 0.0 while pages were in fact reachable:
            #   1. Google renders the cite as a breadcrumb with a literal ellipsis
            #      (`https://docs.redhat.com › html`) — evidence of which site answered, and what
            #      the model sees, but not navigable.
            #   2. Google's real link is a click-wrapper `/goto?url=CAES…` that answers
            #      `Error 400 (Bad Request)` when navigated to directly, and resolves ONLY on a
            #      real click (measured live: click -> apptainer.org/docs/user/1.0/cgroups.html).
            # So a genuine URL is navigated to, and a wrapper is clicked; both count as one visit
            # only when a body came back.
            carried = [r.get("url") for r in shown if not url_is_fetchable(r.get("url"))]
            target = next((r for r in shown if url_is_fetchable(r.get("url"))), None)
            if target is not None:
                landed, body_text, terr = open_result(sq, target["url"], engine_used or "google")
                if body_text:
                    lines = body_text.split("\n")
                    truncations.append({
                        "question": q, "url": landed,
                        "total_lines": len(lines), "shown_lines": 2000,
                        "marker": page_marker(len(lines), 2000),
                        "total_chars": len(body_text),
                    })
                    visits.append({"question": q, "url": landed,
                                   "extracted": True, "screenshotted": False})

        claims, with_url, aerr = chat_claims(chat_url, chat_model, q, shown)
        if aerr:
            print(aerr)

        rows.append({
            "arm": "A", "question": q, "engine": engine_used,
            "challenge": (probed or {}).get("challenge"), "fallback": fallback_used,
            "claims": claims, "claims_with_url": with_url,
            "pages": pages_opened([v for v in visits if v["question"] == q]),
            "queries": queries, "results_shown": len(shown), "results_total": len(results),
            "list_marker": marker, "load_error": err_text,
            "carried_cites": carried,
        })
        all_records.extend(records)
        print(f"[plain] {q!r}: engine={engine_used} "
              f"challenge={(probed or {}).get('challenge')} results={len(results)} "
              f"claims={claims} with_url={with_url} list_marker={marker!r}")

    evidence["records"] = all_records
    evidence["records_ordered"] = fallback_is_ordered(
        [parse_record(x) for x in all_records if parse_record(x)])
    evidence["rows"] = rows
    evidence["score"] = score(rows)
    evidence["truncations"] = truncations
    # §10.5 requires the Hunch arm. With no Hunch provisioned it cannot be measured, and §10.1 says
    # an absent Hunch degrades to the plain path rather than failing — so the arm is recorded as
    # NOT MEASURED with its reason. A fabricated second arm would be the one thing worse than a
    # missing one: it would report a win nobody measured.
    if ok:
        evidence["arm_b"] = "not measured in this run — a Hunch is provisioned, but this instrument " \
                            "drives Squire directly and does not yet call the picker; see §10.5 gap"
    else:
        evidence["arm_b"] = (f"NOT MEASURED — no Hunch provisioned on the host ({url}: {why}); "
                             f"per §10.1 the plain path is the defined behaviour, so only arm A "
                             f"is measured. This is a recorded absence, not a pass.")

    print("\n== §10.5 numbers (arm A, plain path) ==")
    print(json.dumps(evidence["score"], indent=2))
    print(f"§4.3 record ordered: {evidence['records_ordered']}")
    print(f"arm B: {evidence['arm_b']}")
    print(f"§10.3 vision: {VISION_BLOCKER}")
    with open(os.path.join(out_dir, "run.json"), "w") as f:
        json.dump(evidence, f, indent=2)
    with open(os.path.join(out_dir, "records.txt"), "w") as f:
        f.write("\n".join(all_records) + "\n")
    return 0 if evidence["records_ordered"] else 1


def is_engine_redirect(url):
    """An engine's own click-wrapper, not the destination.

    Google hands back `/goto?url=CAES…` — an opaque token that resolves ONLY through a real click.
    Navigating to it directly yields `Error 400 (Bad Request)` (measured live), so treating it as
    an openable URL silently loses the visit.
    """
    if not url:
        return False
    return any(m in url for m in ("google.com/goto?", "google.com/url?", "bing.com/ck/a")) or \
        ("google." in url and re.search(r"/(goto|url)\?", url)) is not None


CLICK_FIRST_RESULT_JS = r"""
(() => {
  const h = document.querySelector('h3');
  const a = h ? h.closest('a') : null;
  if (!a) return 'no-anchor';
  a.click();
  return 'clicked';
})()
"""

BODY_AND_HREF_JS = ("JSON.stringify({href: location.href, title: document.title || '',"
                    " text: ((document.body && document.body.innerText) || '')})")

# A click is a navigation; give it a real window rather than a fixed sleep that guesses.
CLICK_WAIT_SECS = 20


def open_result(sq, url, engine):
    """Open ONE result and return (landed_href, body_text, error_or_None).

    Two routes, because an engine gives two kinds of link. A genuine URL is navigated to. An
    engine click-wrapper is followed the only way it resolves — a real click on the result's
    anchor, after which the address bar holds the true destination.

    §10.4 counts pages *opened*, so both routes count, and neither is counted unless a body came
    back: a page that failed to load is not a visit.
    """
    if url_is_fetchable(url) and not is_engine_redirect(url):
        _, body, err = read_page(sq, url)
        return url, body, err

    clicked, cerr = sq.call("playwright_evaluate", {"script": CLICK_FIRST_RESULT_JS}, wait=90)
    if cerr or "clicked" not in (clicked or ""):
        return None, None, load_failure("tool error", engine, url)

    engine_host = urllib.parse.urlsplit(ENGINE_URLS[engine].format(q="x")).netloc
    deadline = time.monotonic() + CLICK_WAIT_SECS
    while time.monotonic() < deadline:
        ev, eerr = sq.call("playwright_evaluate", {"script": BODY_AND_HREF_JS}, wait=90)
        if not eerr:
            got = classify(ev)
            if isinstance(got, dict) and got.get("href") and engine_host not in got["href"]:
                body = got.get("text")
                return got["href"], (body if isinstance(body, str) and body else None), None
        time.sleep(1)
    return None, None, load_failure("page did not open", engine, url)


def read_page(sq, url):
    """Open a result page and return its extracted body text (for the §6.1 truncation reading)."""
    try:
        text, err = sq.call("playwright_navigate",
                            {"url": url, "waitUntil": "domcontentloaded"}, wait=90)
        if err:
            return None, None, load_failure("tool error", "page", url)
        ev, _ = sq.call("playwright_evaluate", {
            "script": "JSON.stringify((document.body && document.body.innerText) || '')"}, wait=90)
        body = classify(ev)
        return None, (body if isinstance(body, str) else None), None
    except Exception as e:
        return None, None, unreachable(sq.base, "JACK_SQUIRE_ENDPOINT", e)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("mode", choices=("self-test", "live", "score"))
    ap.add_argument("--out", default="results/live")
    ap.add_argument("--endpoint", default=os.environ.get("JACK_SQUIRE_ENDPOINT", DEFAULT_ENDPOINT))
    ap.add_argument("--questions", help="file with one question per line")
    args = ap.parse_args()

    if args.mode == "self-test":
        return self_test()
    if args.mode == "score":
        with open(os.path.join(args.out, "run.json")) as f:
            ev = json.load(f)
        print(json.dumps(ev.get("score", {}), indent=2))
        return 0
    qs = QUESTIONS
    if args.questions:
        with open(args.questions) as f:
            qs = [l.strip() for l in f if l.strip()]
    return live(args.endpoint, args.out, qs)


if __name__ == "__main__":
    import urllib.parse  # noqa: E402  (used by search_engine)
    sys.exit(main())
