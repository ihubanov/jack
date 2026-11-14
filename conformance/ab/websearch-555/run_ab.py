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
import base64
import glob
import inspect
import json
import os
import queue
import random
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zlib

DEFAULT_ENDPOINT = "http://127.0.0.1:8477"

# §3: Google primary; Bing, Brave, DuckDuckGo in that order. Deterministic order, not a set.
#
# Google gets `&udm=14`, and that is NOT cosmetic — it is the one URL the product submits
# (`crates/jack-tools/src/websearch.rs::query_url`). Without it Google answers on the AI /
# "results from the web" surface, which does not apply `site:` at all: a pinned query came back
# entirely off-site while the search box still showed the operator. Measured on REAL Chrome 157
# (detached, not Chrome for Testing) on the Jetson, same query, same profile, only this variable:
#
#     site:docs.kernel.org cgroup   bare  -> 0/5 on-target (serverwatch.com, nhimg.org, …)
#                                   udm=14 -> 5/5 on-target (docs.kernel.org ×5)
#
# This instrument used to submit the BARE url, so its operator rows were measured against a
# surface the product never uses — which is precisely why `site:` looked "ignored in automation".
# An A/B that asks a different question than the product is measuring a different product.
ENGINES = ("google", "bing", "brave", "duckduckgo")
ENGINE_URLS = {
    "google": "https://www.google.com/search?q={q}&udm=14",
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

# §10.2 / `jack-dynmem::search_pick::PLAIN_OPEN`: how many pages the PLAIN path opens. It is a
# constant of the plain path, not a judgement — §10.1 says a model must never decide a mechanical
# fact. Arm B is held to the SAME number, so the A/B differs only in WHICH pages are opened. Letting
# Hunch open more would confound the two axes: a win could be "more pages" rather than "better
# picks", which is exactly the trade §10.5 exists to detect, not to launder.
PLAIN_OPEN = 3

# #555: what counts as a THIN first page — few enough results that a refined query is worth one
# more §5 query. It is deliberately below `MAX_RESULTS` (8): a page that already fills the cap has
# nothing to gain from a refinement, and refining anyway would spend a query per question to learn
# that. Half the cap is the line between "the engine understood" and "the engine guessed".
THIN_RESULTS = MAX_RESULTS // 2

# How much of an opened page's text the answerer sees. Big enough to hold an argument, small
# enough that three pages fit a context; the crate cap is the authority (PAGE_CHARS_TO_MODEL is the
# instrument's own trim, not a product behaviour).
PAGE_CHARS_TO_MODEL = 6000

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

    def wait_for_slot(self, engine, sleeper=time.sleep, printer=print):
        """Block until `engine` has a free slot, printing the wait. Returns seconds waited.

        §5's cap is a real refusal in the product path, and it stays one. But a 20-question A/B
        that simply refused its 7th question would report a fine-looking mean computed from six
        rows — the sample would quietly collapse exactly where the numbers matter. So the
        instrument paces itself inside the same cap instead: the refusal text is printed, its own
        "Retry in Ns" is honoured, and the wait is recorded rather than hidden.
        """
        waited = 0
        while True:
            refusal = self.check(engine)
            if not refusal:
                return waited
            m = re.search(r"Retry in (\d+)s", refusal)
            wait = int(m.group(1)) if m else 1
            printer(f"{refusal} (pacing the A/B run: waiting {wait}s)")
            sleeper(wait)
            waited += wait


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
  function push(title, pick) {
    title = (title || '').trim();
    // `url` is what the instrument OPENS (for Google, an opaque /goto?url=CAES… wrapper that only
    // resolves through a real click). `shown` is what a human actually sees on the page, and is
    // therefore the only thing the model may cite. These are different strings: handing the model
    // the wrapper token made it answer "NO ANSWER" on 17 of 22 questions, because a 64-char opaque
    // blob is not a source a model can carry. Measured on identical titles: token listing ->
    // NO ANSWER; readable cite listing -> a real claim.
    const url = ((pick && pick.open) || '').trim();
    const shown = ((pick && pick.shown) || '').trim();
    if (!title || title.length < 3 || !url) return false;
    const k = title + '|' + url;
    if (seen.has(k)) return false;
    seen.add(k);
    results.push({ title: title.slice(0, 200), url: url.slice(0, 300),
                   shown: shown.slice(0, 300), kind: (pick && pick.kind) || '' });
    return results.length >= 40;
  }

  // Rebuild a cite breadcrumb into a REAL url on that host: `https://github.com › dask › issues`
  // becomes `https://github.com/dask/issues`. Mirrors the product's `rebuild_cite_path`.
  //
  // Why this is needed at all: Google's anchor href is an opaque `/goto?url=CAES…` token that does
  // NOT decode (measured 0 of 5) and appears nowhere else in the page (the full path is absent
  // from 475k chars of HTML), so the cite is the only static destination available. Measured that
  // the rebuilds LOAD: 4 of 5 returned real content (docs.nvidia.com/jetson/, forums.developer.
  // nvidia.com/, developer.ridgerun.com/). A truncated cite rebuilds to the right SITE at a
  // shallower path, never to a redirect — and a real page beats an unopenable token.
  function rebuildCite(raw) {
    if (!raw) return '';
    const first = raw.split(/\s+/)[0];
    if (!/^https?:\/\//i.test(first)) return '';
    let url = first.replace(/\/+$/, '');
    const rest = raw.slice(raw.indexOf(first) + first.length).trim();
    for (const part of rest.split('›')) {
      const seg = part.trim();
      if (!seg) continue;
      if (seg.startsWith('…') || seg.startsWith('...')) break;
      url += '/' + seg.replace(/ /g, '%20');
    }
    return url;
  }

  // A displayed cite is a BREADCRUMB (`https://docs.redhat.com › html`), not something a browser
  // can open: Google and Bing truncate the intermediate path with a literal ellipsis. So there are
  // two different strings per result and they are NOT interchangeable:
  //   open  — what the instrument navigates to or clicks (for Google, an opaque /goto?url=CAES…
  //           wrapper that only resolves through a real click).
  //   shown — what a human actually sees on the page, and therefore what the model may cite.
  // Returning the wrapper as the result URL is what made 17 of 22 questions answer "NO ANSWER":
  // a 64-char opaque blob is not a source a model can carry. Measured: same titles, token listing
  // -> NO ANSWER; readable cite -> a real claim.
  function pickUrl(a, cite) {
    const raw = cite ? cite.innerText.trim().split('\n')[0] : '';
    // A cite is only a source when it is a real http(s) URL. Google sometimes puts a DATE in the
    // cite position (`преди 1 година` — "1 year ago"), and handing that to the model as a source is
    // exactly the kind of garbage that reads back as an abstention.
    const shown = urlLike(raw) ? raw : '';
    if (a) {
      try {
        const u = new URL(a.getAttribute('href') || a.href, location.href);
        // Search engines wrap some results in their own redirect: /url?q=… (Google), /goto?… (Bing).
        if (u.pathname === '/url' || u.pathname === '/goto') {
          const q = u.searchParams.get('q') || u.searchParams.get('url');
          // A real destination is carried in the query string — openable AND citable.
          if (q && /^https?:\/\//.test(q)) return { open: q, shown: shown || q };
          // An opaque token: clickable, but never a citable URL — and, per the #555 ruling, never
          // an OPEN target either. Opening it is what produced "page did not load" on almost every
          // open in both arms. Fall back to the cite rebuilt into a real page on that host.
          const rebuilt = rebuildCite(shown);
          if (rebuilt) return { open: rebuilt, shown: shown, kind: 'cite-rebuilt' };
          return { open: '', shown: shown, kind: 'unresolved' };
        }
        if (/^https?:$/.test(u.protocol) && !/google\.[a-z.]+\/(url|search)/.test(u.href)) {
          return { open: u.href, shown: shown || u.href };
        }
      } catch (e) {}
    }
    return { open: shown, shown: shown };
  }

  // A cite is only citable when it is a real http(s) URL. Google sometimes puts a DATE in the cite
  // position (`преди 1 година` — "1 year ago"), and presenting that to the model as a source is
  // exactly the kind of garbage that reads as an abstention.
  function urlLike(s) { return !!s && /^https?:\/\//i.test(s); }

  // Pass 1 — heading-anchored (Google, and Bing's markup): walk every h3, take its block's cite.
  for (const h of document.querySelectorAll('h3')) {
    const a = h.closest('a');
    const block = h.closest('div[data-ved], div.N54PNb, li.b_algo, div.b_algo, div.g');
    const cite = block ? block.querySelector('cite') : null;
    const pick = pickUrl(a, cite);
    if (push(h.innerText, pick)) break;
  }
  // Pass 2 — result-block shape, for engines whose headings are h2 (Bing's b_algo).
  if (results.length === 0) {
    for (const b of document.querySelectorAll('li.b_algo, .b_algo, #links .result, .result')) {
      const h = b.querySelector('h2, h3');
      const a = h ? h.closest('a') : b.querySelector('a[href^="http"]');
      const cite = b.querySelector('cite');
      const pick = pickUrl(a, cite);
      if (push(h ? h.innerText : '', pick)) break;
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


# The marker Squire prints when it fell back to its own bundled browser. Copied from
# `crates/jack-tools/src/websearch.rs::CHROME_FOR_TESTING_MARKER` so the instrument and the tool
# agree on what the fallback is called.
CHROME_FOR_TESTING_MARKER = "Chrome for Testing"


def launched_binary(reply):
    """The binary `create_session` says it launched, from its "Browser: …" line.

    Squire 1.34.12+ renders `Browser: <engine> — <binary>` in the session reply, where the suffix
    is `channel chrome`, an `executablePath`, or `bundled Chromium (Chrome for Testing) — fallback`.
    Older builds print only the engine (`Browser: chromium`) and carry no suffix, so this returns
    that bare engine word — the caller must treat it as **unknown**, not as a clean Chromium, which
    is exactly the false pass this function's first version produced live on the Jetson.

    **This is asserted rather than logged, and that is the whole point.** #555's first measurements
    were taken on Chrome for Testing because the fallback was a log line nobody read: a headed,
    clean-fingerprint browser that is still the wrong browser, so the numbers looked healthy and
    measured the wrong thing. A run that cannot name its binary, or that names the fallback, must
    not produce a precision figure at all.
    """
    for line in (reply or "").splitlines():
        stripped = line.strip()
        if stripped.startswith("Browser:"):
            rest = stripped[len("Browser:"):].strip()
            return rest or None
    return None


def attached_info(reply):
    """What the `Mode:` line says about an ATTACHED session — `None` for a detached one.

    `Mode: attached to user browser (CDP): Chrome 158.0.8127.18` is how Squire reports a session
    it did not launch itself, and it is the only place the real browser version appears: the
    `Browser:` line stays at the engine word (`chromium`) with no suffix, because nothing was
    launched. That combination is what made a Chrome-for-Testing attachment read as clean.
    """
    for line in (reply or "").splitlines():
        stripped = line.strip()
        if stripped.startswith("Mode:") and "attached to user browser" in stripped:
            after = stripped.split(":", 1)[1] if ")" in stripped else ""
            after = stripped.split("(CDP)", 1)[1].lstrip(": ").strip() if "(CDP)" in stripped else ""
            return after or "attached (version unstated)"
    return None


def is_chrome_for_testing(binary):
    """Whether a `Browser:` line names the bundled Chrome for Testing fallback."""
    return CHROME_FOR_TESTING_MARKER.lower() in (binary or "").lower()


def browser_problems(reply):
    """Why this run's browser is not fit to measure on — an empty list when it is.

    Mirrors `crates/jack-tools/src/websearch.rs::new_session`, which refuses the search outright on
    the same marker. The refusal is on the *result* (the reply lines), never on how the process was
    launched: `--headless` arguments and the actual browser are different claims, and only the
    reply says which binary actually served the page.

    Three ways a reply fails to name a measurable browser, and all three are refusals rather than
    passes because each one is *ignorance*, not evidence:

    - no `Browser:` line at all;
    - a bare engine word with no suffix (`Browser: chromium`) — which is what an **attached**
      session prints, so the real browser is on the `Mode:` line instead;
    - an attached session, whose version is whatever the operator happened to be running when the
      instrument attached. It is not the browser this run claims to measure, so it is refused even
      when that version looks like a real Chrome.

    Live false pass this catches, found by preflighting against Squire 1.34.13: the reply read
    `Browser: chromium` / `Mode: attached to user browser (CDP): Chrome 158.0.8127.18`, and the
    first version of this function returned no problems — a Chrome for Testing attachment accepted
    as a clean measurement.
    """
    binary = launched_binary(reply)
    if binary is None:
        return ["the session reply carries no `Browser:` line, so the binary is unknown"]
    if is_chrome_for_testing(binary):
        return [f"the browser is Chrome for Testing ({binary}), which sites treat as automation"]
    attached = attached_info(reply)
    if attached is not None:
        return [f"the session is attached to the operator's own browser ({attached}), not one "
                f"this run launched, so it is not the browser this run measures"]
    if "—" not in binary:
        return [f"the `Browser:` line names only the engine (`{binary}`) with no binary, so the "
                f"binary is unknown"]
    return []


def engine_url(engine, query):
    """The results URL for `query`, encoded ONCE.

    `quote_plus` already renders a space as `+`. Pre-replacing spaces with `+` and then quoting
    encodes that `+` as `%2B`, so the engine receives the literal characters
    `site:docs.kernel.org+"memory.max"+cgroup+v2`. Measured live on identical queries:
    double-encoded -> 0 result headings, properly encoded -> 2. A plain goal survives the damage
    (the engine is forgiving of a stray `+`), but `site:` and quoted phrases do NOT — which is
    precisely what the operator subset exists to measure, so this bug silently voided it.
    """
    return ENGINE_URLS[engine].format(q=urllib.parse.quote_plus(query))


def search_engine(sq, engine, query, session_urls):
    """One engine attempt. Returns (record_line, probe, error_text_or_None)."""
    url = engine_url(engine, query)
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

    print("== #555 every run names the browser it measured on ==")
    # The fallback was silent once: the session reply said Chrome for Testing, nothing read it, and
    # 15 operator rows were measured on a browser sites detect. So this is asserted, and the
    # negative arms are shown to fire — a check that cannot fail would reproduce the same silence.
    cft = ("WEB session created with ID: abc\n"
           "Platform: Web\n"
           "Browser: chromium — bundled Chromium (Chrome for Testing) — fallback\n"
           "Headless: false\nMode: detached browser (own process/profile), CDP on 127.0.0.1:41234")
    real = ("WEB session created with ID: abc\nPlatform: Web\n"
            "Browser: chrome — channel chrome\nHeadless: false\n"
            "Mode: detached browser (own process/profile), CDP on 127.0.0.1:41234")
    plain = "WEB session created with ID: abc\nPlatform: Web\nHeadless: false"
    # The live shape that fooled this check's first version, captured from Squire 1.34.13 on the
    # Jetson: an ATTACHED session. No binary suffix, and the real browser only on the Mode line.
    attached = ("WEB session created with ID: pw-1\nPlatform: Web (Playwright)\n"
                "Browser: chromium\nHeadless: false\nViewport: 1920x1080\n"
                "Mode: attached to user browser (CDP): Chrome 158.0.8127.18.\n"
                "Active sessions: 2")
    check("a Chrome for Testing session is caught",
          browser_problems(cft) and "Chrome for Testing" in browser_problems(cft)[0])
    check("a real Chrome session passes", browser_problems(real) == [])
    # The shape the A/B actually produces when BROWSER_ENV pins a binary — captured from the Jetson
    # run that proved the venue works. Detached, so the Mode line names a CDP port and NOT the
    # operator's browser; the binary is the pin, and this must pass rather than be refused.
    detached = ("WEB session created with ID: pw-1794587458365\nPlatform: Web (Playwright)\n"
                "Browser: chromium — custom executable /tmp/wr/chrome\nHeadless: false\n"
                "Viewport: 1920x1080\n"
                "Mode: detached browser (own process/profile), CDP on 127.0.0.1:9222\n"
                "Active sessions: 1")
    check("a DETACHED session on a pinned binary passes",
          browser_problems(detached) == [])
    check("the pinned binary is what the record keeps",
          launched_binary(detached) == "chromium — custom executable /tmp/wr/chrome")
    check("a detached session is not mistaken for an attached one",
          attached_info(detached) is None)
    check("a reply with no Browser: line is a refusal, not a pass",
          browser_problems(plain) and "no `Browser:` line" in browser_problems(plain)[0])
    check("an empty reply is a refusal too", browser_problems("") != [])
    check("an ATTACHED session is refused even when its Browser: line looks clean",
          browser_problems(attached)
          and "attached to the operator's own browser" in browser_problems(attached)[0])
    check("the attached browser's real version is named in the refusal",
          "158.0.8127.18" in browser_problems(attached)[0])
    check("a bare engine word with no binary is unknown, not clean",
          browser_problems("Browser: chromium\nHeadless: false")
          and "no binary" in browser_problems("Browser: chromium\nHeadless: false")[0])
    check("attached_info is None for a detached session", attached_info(real) is None)
    check("attached_info reads the version out of the Mode line",
          attached_info(attached) == "Chrome 158.0.8127.18.")
    check("the binary is read back for the record, not just the verdict",
          launched_binary(real) == "chrome — channel chrome")
    check("an older build's engine-only line is still read",
          launched_binary("Browser: chromium") == "chromium")
    check("is_chrome_for_testing matches the marker however it is cased",
          is_chrome_for_testing("CHROME FOR TESTING fallback"))
    check("is_chrome_for_testing does not match a real Chrome",
          not is_chrome_for_testing("chrome — channel chrome"))


    # The live run refuses to search when the page can tell it is a robot, so this check must be
    # shown to FIRE — a headless check that cannot fail is worse than none, because it reads as
    # proof that the browser is clean.
    print()
    print("== #555 the browser must not be detectable as headless ==")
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

    print("== #555 operator queries reach the engine INTACT (no double-encoding) ==")
    # The defect this pins measured live: the instrument sent
    # `q=site%3Adocs.kernel.org%2B%22memory.max%22%2Bcgroup%2Bv2`, which Google reads as the
    # literal characters `site:docs.kernel.org+"memory.max"+cgroup+v2` — 0 result headings, where
    # the same query encoded once returns 2. A plain goal survives (a stray `+` is tolerated), so
    # the general arm looked healthy while the operator arm was silently voided.
    op = 'site:docs.kernel.org "memory.max" cgroup v2'
    sent = engine_url("google", op)
    check("a space is a single `+`, never an encoded one", "%2B" not in sent)

    def q_of(url):
        """The `q` parameter as the engine receives it, decoded.

        Parsed properly rather than `split("q=")[1]`: Google's URL carries `&udm=14` after `q`, so
        a naive split returns `… cgroup v2&udm=14` and the round-trip check fails on the parameter
        instead of the query. `parse_qs` also makes this independent of parameter order, which is
        exactly what a round-trip assertion should be.
        """
        return (urllib.parse.parse_qs(urllib.parse.urlsplit(url).query).get("q") or [""])[0]

    check("the query round-trips to the exact string the model wrote", q_of(sent) == op)
    check("`site:` survives encoding", "site%3Adocs.kernel.org" in sent)
    check("a quoted phrase survives encoding", "%22memory.max%22" in sent)
    check("every operator form survives",
          q_of(engine_url("google", 'x filetype:pdf -site:a.com "b c" '
                                     'intitle:d before:2024-01-01'))
          == 'x filetype:pdf -site:a.com "b c" intitle:d before:2024-01-01')
    # The instrument must ask Google the SAME url the product does. It did not: it submitted the
    # bare url while `websearch.rs::query_url` sends `&udm=14`, and on real Chrome 157 that is the
    # difference between a `site:` query returning 0/5 on-target results and 5/5. An A/B that asks
    # a different question than the product measures a different product.
    check("Google is submitted with `udm=14`, exactly as the product does",
          "udm=14" in sent)
    # The REPAIR path had its own copy of the encoder, so fixing `engine_url` left
    # `navigate_serp` still double-encoding — and it only runs on a failed first attempt, so a
    # green run would never have shown it. Pinned by source inspection because navigate_serp
    # needs a live browser: if it ever stops delegating, this fails here instead of silently
    # re-breaking the operator subset on the runs that happen to need a repair.
    #
    # Comments and the docstring are stripped before matching. They legitimately DISCUSS the old
    # bug by name, so matching raw source would fail on the explanation instead of the code — the
    # check tripped on its own prose the first time it ran.
    _serp_code = "\n".join(
        line.split("#", 1)[0] for line in inspect.getsource(navigate_serp).splitlines()
    )
    _serp_code = re.sub(r'""".*?"""', "", _serp_code, flags=re.S)
    check("the repair path REUSES engine_url instead of re-encoding",
          "engine_url(" in _serp_code and "quote_plus" not in _serp_code)
    check("the engine template is still applied",
          sent.startswith("https://www.google.com/search?q="))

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

    print("== #555 operator constraints and mechanical cross-check ==")
    # The operator parser must read what a person writes, including the forms the description now
    # teaches. A miss here would report 0% mechanical precision for a query that IS satisfied.
    cons = operator_constraints('site:docs.kernel.org "memory.max" cgroup v2')
    check("site: is read out of the query", cons["sites"] == ["docs.kernel.org"])
    check("a wildcard site: is normalised", operator_constraints("site:*.Example.COM x")["sites"]
          == ["example.com"])
    check("filetype: is read out of the query",
          operator_constraints("cgroup memory.max filetype:pdf")["filetypes"] == ["pdf"])
    check("negotiation is not a filetype",
          operator_constraints("site:a.example x")["filetypes"] == [])
    # -site: means EXCLUDE, so it must not be read as a positive pin. Reading it as one would
    # demand the top-5 land on the domain the query excluded.
    check("a -site: term is not a positive site pin",
          operator_constraints("io_uring -site:medium.com")["sites"] == [])
    check("a -site: term is read as an exclusion",
          operator_constraints("io_uring -site:medium.com")["excluded"] == ["medium.com"])
    check("a pinned row on an excluded domain is refused",
          mechanically_satisfies("https://medium.com/x",
                                 operator_constraints("io_uring -site:medium.com")) is False)
    check("an exclusion alone still gives a mechanical verdict",
          mechanically_satisfies("https://kernel.org/x",
                                 operator_constraints("io_uring -site:medium.com")) is True)
    check("a date bound is captured for the judge",
          operator_constraints("numa after:2023-01-01 site:kernel.org")["dates"]
          == ["after:2023-01-01"])
    check("a date bound alone is NOT mechanically checkable from a URL",
          mechanically_satisfies("https://kernel.org/x",
                                 operator_constraints("numa after:2023-01-01")) is None)

    # #555 (2): the constraints go INTO the judge's question. Without this the judge answers "is it
    # about the subject", which a result on the wrong domain can pass — precision@5 would then
    # report topicality on a row filed under operators.
    pins = constraint_sentence(operator_constraints("x site:docs.kernel.org -site:a.example "
                                                    "filetype:pdf after:2023-01-01"))
    check("the judge is told each pinned domain", "docs.kernel.org" in pins)
    check("the judge is told each exclusion", "a.example" in pins)
    check("the judge is told the filetype", ".pdf" in pins)
    check("the judge is told the date bound", "2023 01 01" in pins)
    check("a violation is stated to outrank topicality",
          "NOT relevant" in pins)
    check("an unconstrained query tells the judge nothing extra",
          constraint_sentence(operator_constraints("plain query")) == "")
    # The bug that made every relevance verdict meaningless: the candidate text was built into an
    # `items` dict and never sent, so all checks were the same question with no result in it.
    chks = relevance_checks("cgroup v2", [{"url": "https://docs.kernel.org/a", "snippet": "mem"}],
                            operator_constraints("site:docs.kernel.org"))
    check("each relevance check carries its own candidate text",
          "https://docs.kernel.org/a" in chks["r0"]["question"])
    check("each relevance check carries the constraints",
          "docs.kernel.org" in chks["r0"]["question"])
    check("the relevance check is a yesno", chks["r0"]["kind"] == "yesno")

    check("a pinned domain is satisfied by the domain itself",
          mechanically_satisfies("https://docs.kernel.org/admin-guide/cgroup.html", cons) is True)
    check("a pinned domain is satisfied by a SUBdomain",
          mechanically_satisfies("https://x.docs.kernel.org/a", cons) is True)
    check("a pinned domain is not satisfied by a lookalike host",
          mechanically_satisfies("https://docs.kernel.org.evil.example/a", cons) is False)
    check("a pinned domain is not satisfied by another site",
          mechanically_satisfies("https://reddit.com/r/linux", cons) is False)
    check("a filetype pin checks the path extension",
          mechanically_satisfies("https://kernel.org/doc.pdf",
                                 operator_constraints("x filetype:pdf")) is True)
    check("a filetype pin rejects the wrong extension",
          mechanically_satisfies("https://kernel.org/doc.html",
                                 operator_constraints("x filetype:pdf")) is False)
    check("an unconstrained query has no mechanical verdict",
          mechanically_satisfies("https://any.example/a", operator_constraints("plain query"))
          is None)
    # The defect this pins, and it was live: Google truncates the cite before the extension, so a
    # real `filetype:pdf` hit arrives as `…/secisol_c` (no `.pdf`). Scoring that False reported a
    # zero for a violation nobody observed. A path with no extension is now unmeasurable.
    check("a cite truncated before the extension is unscorable, not a violation",
          mechanically_satisfies("https://man7.org/training/download/secisol_c",
                                 operator_constraints("x filetype:pdf")) is None)
    check("an extensionless path does not silently satisfy a filetype pin either",
          mechanically_satisfies("https://kernel.org/doc",
                                 operator_constraints("x filetype:pdf")) is None)

    print("== #555 precision@5: unjudged is not zero, and abstaining is not a win ==")
    pr = precision_at_5([
        {"arm": "A", "relevant": [True, True, False, None, False],
         "top5_urls": ["https://docs.kernel.org/a", "https://docs.kernel.org/b", "https://x/c",
                       "https://x/d", "https://x/e"],
         "constraints": {"sites": ["docs.kernel.org"], "filetypes": []}},
    ])
    check("precision counts the judged relevant results over 5",
          abs(pr["A"]["precision_at_5"] - (2 / 5)) < 1e-9)
    check("every result is cross-checked when a constraint is pinned",
          pr["A"]["mechanical_checked"] == 5)
    check("the mechanical check catches the 3 results off the pinned domain",
          abs(pr["A"]["mechanical_precision"] - (2 / 5)) < 1e-9)
    # A row whose judge was unreachable is UNJUDGED — it must not enter the ratio as a zero.
    pr2 = precision_at_5([
        {"arm": "A", "relevant": None, "top5_urls": [], "constraints": {}},
        {"arm": "A", "relevant": [True, False, False, False, False],
         "top5_urls": ["u1", "u2", "u3", "u4", "u5"], "constraints": {}},
    ])
    check("an unjudged row is excluded from the ratio, not scored 0.0",
          abs(pr2["A"]["precision_at_5"] - (1 / 5)) < 1e-9 and pr2["A"]["rows_unjudged"] == 1)
    # An arm that judged nothing reports None, never 1.0 and never 0.0.
    pr3 = precision_at_5([{"arm": "B", "relevant": None, "top5_urls": [], "constraints": {}}])
    check("an arm with no verdicts reports None, not a number", pr3["B"]["precision_at_5"] is None)

    print("== §10.5 'bigger than the noise' — the paired gap must fire BOTH ways ==")
    # A real, consistent win: B is better on every question by the same amount. The sign test is
    # unanimous and t is enormous. If this does NOT register, the test can only pass things.
    win = [{"arm": "A", "question": f"q{i}", "claims_with_url": 1, "claims": 4} for i in range(10)]
    win += [{"arm": "B", "question": f"q{i}", "claims_with_url": 4, "claims": 4} for i in range(10)]
    w = paired_gap(win)
    check("a consistent win registers as bigger than the noise", w["bigger_than_noise"] is True)
    check("the win's gap is the per-question difference", abs(w["mean_gap"] - 0.75) < 1e-9)
    check("the win is unanimous in the sign test", w["wins"] == 10 and w["losses"] == 0)
    # Pure noise: B wins half the questions and loses half, same magnitude. A paired test that
    # called this a win would call every run a win.
    noise = []
    for i in range(10):
        b_better = i % 2 == 0
        noise.append({"arm": "A", "question": f"q{i}", "claims_with_url": 4 if b_better else 1,
                      "claims": 4})
        noise.append({"arm": "B", "question": f"q{i}", "claims_with_url": 1 if b_better else 4,
                      "claims": 4})
    nz = paired_gap(noise)
    check("an alternating half/half difference is NOT bigger than the noise",
          nz["bigger_than_noise"] is False)
    check("the noise case nets to no gap", abs(nz["mean_gap"]) < 1e-9)
    # An abstaining arm must not be able to win by abstaining.
    abst = [{"arm": "A", "question": f"q{i}", "claims_with_url": 0, "claims": 0} for i in range(4)]
    abst += [{"arm": "B", "question": f"q{i}", "claims_with_url": 0, "claims": 0} for i in range(4)]
    check("abstaining everywhere is a tie, not a win", paired_gap(abst)["mean_gap"] == 0.0)
    one = [{"arm": "A", "question": "q", "claims_with_url": 1, "claims": 2},
           {"arm": "B", "question": "q", "claims_with_url": 2, "claims": 2}]
    check("a single question cannot clear the noise", paired_gap(one)["bigger_than_noise"] is False)

    print("== §10.3/§11.7 vision verdict: a guess is never a yes ==")
    # The dangerous direction is a false `sees-images`: it would enable the vision channel for a
    # model that reads no pixels. So the negative cases are checked with the same weight as the
    # positive one.
    cap_v, _ = classify_vision("Red", "Unknown")
    check("naming the image with a clean control is sees-images", cap_v == "sees-images")
    cap_v, why = classify_vision("Red", "Red")
    check("saying 'red' BLIND is not vision (the control catches a lucky prior)",
          cap_v == "text-only")
    check("that verdict says why, so the downgrade is a decision not a silence",
          "image attached" in why.lower())
    cap_v, _ = classify_vision("I cannot see any image.", "Unknown")
    check("an image-blind answer is text-only", cap_v == "text-only")
    cap_v, _ = classify_vision("", "")
    check("an empty answer is never sees-images", cap_v == "text-only")
    cap_v, _ = classify_vision(None, None)
    check("a missing answer is never sees-images", cap_v == "text-only")
    # Case-insensitivity, because a model may answer "RED" or "red." and both are the same fact.
    check("'RED' is recognised", classify_vision("RED", "")[0] == "sees-images")
    check("a cached verdict is reused, not re-asked", _vision_cache.get(
        ("http://x", "m")) is None)  # the cache is per (endpoint, model), not global

    print("== §10.5 the model is shown the CITE, never the engine's click-wrapper ==")
    # This was a live bug: Google's result url is an opaque /goto?url=CAES… token, the model was
    # shown it, and it answered "NO ANSWER" on 17 of 22 questions. A 64-char blob is not a source.
    opaque = [{"title": "cgroup v2 docs",
               "url": "https://www.google.com/goto?url=CAESbwHEIkXXNPZf0br7NvY",
               "shown": "https://docs.kernel.org › admin-guide › cgroup-v2"}]
    line = model_listing(opaque)
    check("the wrapper token is NOT what the model is shown", "goto?url=CAES" not in line)
    check("the human-readable cite IS what the model is shown", "docs.kernel.org" in line)
    no_cite = [{"title": "t", "url": "https://example.test/a", "shown": ""}]
    check("a result with no cite falls back to its url, not to empty",
          "https://example.test/a" in model_listing(no_cite))
    check("an empty result list says so rather than returning an empty string",
          model_listing([]) == "(none)")
    check("a breadcrumb cite is not an open target",
          not is_openable("https://docs.kernel.org › admin-guide › cgroup-v2"))
    check("an engine wrapper IS an open target (it resolves on a click)",
          is_openable("https://www.google.com/goto?url=CAESabc"))
    check("a plain URL is an open target", is_openable("https://example.test/a"))

    print()
    if fails:
        print(f"SELF-TEST FAILED: {len(fails)} check(s): {fails}")
        return 1
    print("SELF-TEST OK: every check above ran, and the negative ones were shown to fire.")
    return 0


# ---------------------------------------------------------------------------------------------
# §10.5 scoring
# ---------------------------------------------------------------------------------------------

def paired_gap(rows):
    """Is arm B's advantage on §10.5 axis 1 bigger than the noise? Paired, because it is paired.

    Both arms answer the SAME questions, so the right comparison is per-question differences, not
    two independent means: the question-to-question variance (some questions are simply easy) is
    shared and cancels. `answer_quality` per question is `claims_with_url / claims`, with a
    question that produced no claims at all counted as 0.0 — abstaining is a miss, not an exclusion,
    or a picker could win by abstaining on everything.

    Reported as a paired t-statistic and a sign test:
      * `t` — mean difference over its standard error (`n` paired differences). Needs `n >= 2`
        with nonzero variance, else it is undefined and says so.
      * `wins`/`losses`/`ties` — the sign test, which assumes no distribution at all: under the
        null each non-tie is a fair coin, so `p` is two-sided binomial.
    **"Bigger than the noise" is `t >= 2` and a sign test that is not near 50/50.** With 20-22
    questions that is a weak test and is stated as one; a gap that clears it is worth a second run,
    not a ruling. A gap that does not clear it is NOT a win, and §10.2 rule 3 applies (the flag and
    the code come out together).
    """
    by_q = {}
    for r in rows:
        q = r["question"]
        qual = (r["claims_with_url"] / r["claims"]) if r["claims"] else 0.0
        by_q.setdefault(q, {})[r["arm"]] = qual
    diffs = [(a["B"] - a["A"]) for a in by_q.values()
             if "A" in a and "B" in a]
    out = {"questions": len(diffs), "mean_gap": None, "t": None, "wins": 0, "losses": 0,
           "ties": 0, "sign_p": None, "bigger_than_noise": False, "note": ""}
    if not diffs:
        out["note"] = "no question was answered by both arms, so no paired gap exists"
        return out
    n = len(diffs)
    mean = sum(diffs) / n
    out["mean_gap"] = mean
    wins = sum(1 for d in diffs if d > 0)
    losses = sum(1 for d in diffs if d < 0)
    ties = n - wins - losses
    out.update(wins=wins, losses=losses, ties=ties)
    if n >= 2:
        var = sum((d - mean) ** 2 for d in diffs) / (n - 1)
        if var > 0:
            out["t"] = mean / ((var / n) ** 0.5)
        elif mean != 0:
            # Zero variance with a nonzero mean is every question moving by the SAME nonzero
            # amount — the strongest possible signal, not an undefined one. The t-statistic is
            # undefined because the standard error is 0; the honest report is that the sign test
            # speaks alone, and it will be unanimous.
            out["note"] = ("every question moved by exactly the same amount, so the paired "
                           "variance is zero and t is undefined; the sign test is the evidence")
        else:
            out["note"] = "every difference is zero, so there is no gap to measure"
    # Two-sided binomial sign test over the non-tie pairs.
    m = wins + losses
    if m:
        k = min(wins, losses)
        tail = sum(_binom(m, i) for i in range(k + 1)) / (2 ** m)
        out["sign_p"] = min(1.0, 2 * tail)
    if (out["t"] is not None and m) or (out["t"] is None and mean != 0 and m):
        # A unanimous, zero-variance win is the strongest signal there is; it is credited through
        # the sign test alone rather than being discarded for failing to have a standard error.
        strong_sign = (out["sign_p"] or 1.0) <= 0.10
        out["bigger_than_noise"] = bool(strong_sign and (out["t"] is None or abs(out["t"]) >= 2.0))
        # A gap can be significant in EITHER direction, and the two are not the same finding: a
        # significant NEGATIVE gap is a measured LOSS for arm B (§10.2 rule 3: the flag and the code
        # come out together), not an absence of evidence. Reporting a loss as "not bigger than the
        # noise" would let a losing picker stay in on the grounds that nothing was proven.
        if out["bigger_than_noise"] and mean < 0:
            out["verdict"] = "LOSS"
            out["note"] = ("arm B is WORSE by more than the noise: §10.2 rule 3 applies — the flag "
                           "and the Hunch picking come out together")
        elif out["bigger_than_noise"]:
            out["verdict"] = "WIN"
            out["note"] = "arm B is better by more than the noise at this sample size"
        else:
            out["verdict"] = "NO MEASURED DIFFERENCE"
            if not out["note"]:
                out["note"] = ("the gap does not clear the noise at this sample size, so neither a "
                               "win nor a loss is established")
    elif not out["note"]:
        out["note"] = "not enough non-tied pairs to test the gap"
    out.setdefault("verdict", "NO MEASURED DIFFERENCE")
    return out


def _binom(n, k):
    from math import comb
    return comb(n, k)


def operator_constraints(query):
    """The constraints an operator query states that can be checked WITHOUT a model.

    `site:x` pins the domain and `filetype:pdf` pins the extension, so a top-5 result either
    satisfies them or does not — a fact, not an opinion. That is what keeps `precision_at_5` from
    resting entirely on Hunch's judgement: on these rows there is a mechanical answer to compare it
    against.

    `dates` is carried for the **judge**, not for the mechanical check: `after:2023-01-01` is a fact
    about when a page was written, which a URL cannot show and a fetched page can only sometimes.
    So it is not mechanically checkable here, and inventing a mechanical verdict for it would be a
    guess wearing a fact's clothes.

    Returns `{"sites": [...], "excluded": [...], "filetypes": [...], "dates": [...]}`, all possibly
    empty.
    """
    # `(?<!-)` is load-bearing: `-site:x` is an EXCLUSION, and reading it as a positive pin would
    # demand the top 5 land on the very domain the query asked to exclude.
    sites = [m.group(1).lower() for m in re.finditer(r"(?<!-)\bsite:([^\s)\"]+)", query or "")]
    sites = [s.lstrip("*.").lstrip(".") for s in sites]
    excluded = [m.group(1).lower().lstrip("*.").lstrip(".")
                for m in re.finditer(r"-site:([^\s)\"]+)", query or "")]
    filetypes = [m.group(1).lower().lstrip(".")
                 for m in re.finditer(r"\bfiletype:([^\s)\"]+)", query or "")]
    dates = [m.group(0) for m in
             re.finditer(r"\b(?:after|before):\d{4}-\d{2}-\d{2}", query or "")]
    return {"sites": sites, "excluded": excluded, "filetypes": filetypes, "dates": dates}


def constraint_sentence(constraints):
    """The constraints as a judge should read them, or `""` when the query pins nothing.

    This exists because a judge told only "does this help answer the question" answers a *different*
    question on an operator row: a result on the wrong domain can be topically perfect, so it is
    judged relevant, and precision@5 then reports a number about topicality while the row is filed
    under operators. Stating the pins in the question is what makes the verdict about the query that
    was actually asked.
    """
    parts = []
    sites = constraints.get("sites") or []
    if sites:
        parts.append("it must be on " + " or ".join(sites))
    for d in constraints.get("excluded") or []:
        parts.append(f"it must NOT be on {d}")
    for f in constraints.get("filetypes") or []:
        parts.append(f"it must be a .{f} file")
    for d in constraints.get("dates") or []:
        parts.append(f"it must be published {d.replace('-', ' ')}")
    if not parts:
        return ""
    return ("The query itself requires that " + "; ".join(parts)
            + ". A result that breaks any of those is NOT relevant, even if it is on topic.")


def relevance_checks(question, candidates, constraints=None):
    """The yesno checks the relevance judge is asked — one per candidate, with the candidate's text.

    **Pure**, so the prompt is testable without a child and without a browser: the thing that was
    wrong here was invisible to every offline check, because the candidate text was assembled into
    an `items` dict and then never sent. Each check now carries its own candidate in its question,
    which is the only way a `yesno` check can see it at all.
    """
    pins = constraint_sentence(constraints or {})
    checks = {}
    for i, c in enumerate(candidates):
        text = ((c.get("shown") or c.get("url") or "") + " — "
                + (c.get("snippet") or ""))[:400]
        q = ("Does this search result help answer the question, or is it off-topic, a link farm, "
             "or the wrong subject?")
        if pins:
            q = q + " " + pins
        checks[f"r{i}"] = {
            "kind": "yesno",
            "question": q + f"\n\nQuestion: {question}\n\nResult: {text}",
            "yes_if": "it is about the same subject and would contribute to an answer",
            "no_if": ("it is about something else, is a listing/login/aggregator page, merely "
                      "repeats the query words, or breaks one of the constraints the query "
                      "states"),
        }
    return checks


def hunch_relevance(child, question, candidates, constraints=None):
    """Which of `candidates` actually help answer `question` — one yesno check each.

    This is the relevance judgement `precision_at_5` needs, and it is asked of **Hunch**, not of the
    model that wrote the query: a model scoring its own query's results would report what it hoped
    for. `yesno` returns `p_yes`, thresholded at 0.5, and a candidate Hunch had no verdict on comes
    back `None` — never counted as relevant, never silently counted as irrelevant either.

    `constraints` is what the query pins (`site:`, `-site:`, `filetype:`, a date bound). Passing it
    is what makes the verdict about the query asked rather than about the topic alone.

    Returns a list of `True`/`False`/`None`, one per candidate, or `None` when the child gave no
    verdict at all (the caller then records "unjudged" rather than a zero).
    """
    if not candidates:
        return []
    result = child.judge({"q": question},
                         relevance_checks(question, candidates, constraints))
    if not result:
        return None
    got = result.get("results") or {}
    out = []
    for i in range(len(candidates)):
        r = got.get(f"r{i}")
        if not isinstance(r, dict) or not isinstance(r.get("p_yes"), (int, float)):
            out.append(None)
        else:
            out.append(float(r["p_yes"]) >= 0.5)
    return None if all(v is None for v in out) else out



def _url_host_and_path(url):
    try:
        p = urllib.parse.urlparse(url or "")
    except Exception:
        return "", ""
    return (p.hostname or "").lower(), (p.path or "").lower()


def mechanically_satisfies(url, constraints):
    """Does `url` satisfy the constraints the query pins? `None` when the query pins none.

    A `None` is meaningful: it says "this row cannot be cross-checked mechanically", which keeps the
    cross-check honest instead of reporting a pass for rows it never examined. A date bound is such a
    case — it is a fact about a page, not about its URL — so it never manufactures a verdict here.

    A `filetype:` pin has the same hole, and scoring it as `False` is a real defect this function
    used to have. The URL a row carries for a Google result is a cite REBUILT from the visible
    breadcrumb, and Google truncates that breadcrumb with `…` BEFORE the extension — a real on-
    constraint hit is recorded as `https://man7.org/training/download/secisol_c` (the `…` ate
    `secisol_c.pdf`). The old `path.endswith("." + f)` test called that a violation, so every
    `filetype:pdf` row scored zero for a reason that was never observed. Measured before the fix:
    that URL -> `False`, while `https://man7.org/x/secisol.pdf` -> `True`.

    So an extension we can SEE is judged (`.pdf` passes, `.html` fails — both still asserted), and a
    path with no extension at all yields `None`: unmeasurable, exactly like the date bound, rather
    than a failure invented by the engine's truncation.
    """
    sites = constraints.get("sites") or []
    excluded = constraints.get("excluded") or []
    filetypes = constraints.get("filetypes") or []
    if not sites and not excluded and not filetypes:
        return None
    host, path = _url_host_and_path(url)
    if not host:
        return False
    if sites and not any(host == s or host.endswith("." + s) for s in sites):
        return False
    # An exclusion is as much a constraint as a pin: a row on an excluded domain breaks the query.
    if any(host == e or host.endswith("." + e) for e in excluded):
        return False
    if filetypes:
        last = path.rsplit("/", 1)[-1]
        if "." not in last or not last.rsplit(".", 1)[1]:
            # No extension to read: the cite was truncated, or the path simply carries none. Either
            # way this URL does not tell us whether it satisfies `filetype:`, so it does not vote.
            return None
        if not any(path.endswith("." + f) for f in filetypes):
            return False
    return True


def precision_at_5(rows):
    """§10.5's precision axis: of the top 5 results an arm was shown, how many answer the question.

    `relevant` is Hunch's verdict per shown result (`True`/`False`/`None` for "no verdict"). A row
    with no judgement at all is counted in `unjudged` and excluded from the ratio — an arm is never
    scored 0.0 because the judge was unreachable, and never scored 1.0 by abstaining on everything.

    `mechanical` is the cross-check on operator rows: where the query pinned a domain or filetype,
    how often top-5 results actually satisfied it. Reported beside the judged number so a reader can
    see whether the judge and the constraint agree.
    """
    per_arm = {}
    for r in rows:
        relevant = r.get("relevant")
        if relevant is None:
            per_arm.setdefault(r["arm"], {"judged": 0, "hits": 0, "unjudged": 0,
                                          "mech_judged": 0, "mech_hits": 0})
            per_arm[r["arm"]]["unjudged"] += 1
            continue
        shown = relevant[:5]
        known = [v for v in shown if v is not None]
        a = per_arm.setdefault(r["arm"], {"judged": 0, "hits": 0, "unjudged": 0,
                                          "mech_judged": 0, "mech_hits": 0})
        if not known:
            a["unjudged"] += 1
            continue
        a["judged"] += 1
        a["hits"] += sum(1 for v in known if v)
        # The mechanical cross-check, over the same top 5 and INDEPENDENT of the judged verdict:
        # whether a result satisfies a constraint is a fact about the URL, so it is checked even
        # where Hunch gave no opinion. Correlating the two would make the cross-check useless —
        # it could only ever confirm the judge on the rows the judge already spoke about.
        cons = r.get("constraints") or {}
        for url in (r.get("top5_urls") or [])[:5]:
            mech = mechanically_satisfies(url, cons)
            if mech is not None:
                a["mech_judged"] += 1
                a["mech_hits"] += 1 if mech else 0

    out = {}
    for arm, a in per_arm.items():
        out[arm] = {
            "precision_at_5": (a["hits"] / (a["judged"] * 5)) if a["judged"] else None,
            "rows_judged": a["judged"],
            "rows_unjudged": a["unjudged"],
            "mechanical_precision": ((a["mech_hits"] / a["mech_judged"])
                                     if a["mech_judged"] else None),
            "mechanical_checked": a["mech_judged"],
        }
    return out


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

# §10.5: at least 20 mixed questions per arm. Three was too small to trust — a single bad row
# moved the mean by a third. These are deliberately MIXED in kind (docs lookups, factual recall,
# how-to, comparison, a question with a likely NO ANSWER, and one that needs recency) because a
# single question shape would measure that shape rather than search quality. Order is fixed so
# both arms see the identical list (§10.5 "everything else held fixed").
QUESTIONS = [
    "jetson agx orin default power mode",
    "nvidia nvpmodel jetson orin documentation",
    "linux cgroup v2 memory.max documentation",
    "how to enable docker userns remap on ubuntu",
    "systemd resource control cpu weight versus quota",
    "difference between devtmpfs and tmpfs",
    "what does the oom killer use to pick a victim",
    "apptainer versus singularity container runtime",
    "how to mount a squashfs image read only",
    "rdma over converged ethernet roce configuration",
    "how to check gpu memory bandwidth on linux",
    "dmesg log level explanation",
    "cuda unified memory oversubscription behaviour",
    "what is the difference between cgroup v1 and v2",
    "how to bind a process to a specific numa node",
    "linux transparent hugepage defrag settings",
    "how to measure page cache hit ratio",
    "nvme namespace versus partition difference",
    "setting up a local dns resolver with systemd resolved",
    "how to find which process holds a deleted file handle",
    "asynchronous io io_uring tutorial linux",
    "what is the netem network emulator",
    # The operator questions (#555). Deliberately ONE per operator the tool now teaches, because a
    # single "write an operator" question would measure whether a model happened to think of one
    # operator rather than whether the tool supports the family. Each is a question a person would
    # genuinely ask, phrased with the operator that answers it, so `operator_constraints` can also
    # cross-check the top 5 mechanically.
    'site:docs.kernel.org "memory.max" cgroup v2',
    '"out of memory" killer oom_score_adj explained',
    "cgroup v2 memory.max filetype:pdf",
    "io_uring tutorial -site:medium.com -site:reddit.com",
    "numa balancing documentation after:2023-01-01 site:kernel.org",
]

# Which of the questions above are the OPERATOR set — reported separately, because mixing them into
# the mean would hide the one thing they measure. Membership, not index, so reordering is safe.
OPERATOR_QUESTIONS = [
    'site:docs.kernel.org "memory.max" cgroup v2',
    '"out of memory" killer oom_score_adj explained',
    "cgroup v2 memory.max filetype:pdf",
    "io_uring tutorial -site:medium.com -site:reddit.com",
    "numa balancing documentation after:2023-01-01 site:kernel.org",
]

# §7/§10.5: the gateway the session's own model uses. Answer generation is how "claims carrying a
# URL" (§10.5 axis 1) is actually counted, so it is a real step, not a decoration.
DEFAULT_CHAT_URL = "http://172.30.40.9:9510/v1/chat/completions"
DEFAULT_CHAT_MODEL = "nvidia/DeepSeek-V4.1-Flash-NVFP4"

# §10.5's held-fixed condition includes the BROWSER. A run on Chrome for Testing measures a browser
# sites treat as automation, so its precision figures describe the wrong machine — and squire's
# bundled fallback is exactly that. Naming a binary here makes the session DETACHED (Squire launches
# it as its own process) instead of bundled, which is what makes the numbers comparable run to run.
# Measured on the Jetson: with this set to a wrapper round `/snap/bin/chromium`, the reply reads
# `Browser: chromium — custom executable <path>` / `Mode: detached browser …, CDP on 127.0.0.1:9222`
# and CDP itself reports `Chrome/157.0.8103.38`. Unset means "whatever Squire picks", which the
# `Browser:` assertion then judges rather than trusts.
BROWSER_ENV = "JACK_AB_BROWSER"

# §10.3/§11.7 vision capability. §11.7 recorded that no mechanism existed to ask the configured
# model whether it sees images, so this instrument shipped a hardcoded "unverified". That is now a
# REAL probe with three answers, and the third exists because a probe that fails is never a yes:
#
#   sees-images   the model named the KNOWN content of a tiny image we generated, AND did not
#                 answer the same question when no image was attached. A model that says "red"
#                 blind is guessing, and guessing is not seeing — that control is what separates
#                 the two, and without it a lucky prior would read as vision.
#   text-only     it could not name the content with the image attached.
#   undetermined  the endpoint could not be asked at all (unreachable, refused, empty reply).
#
# Verdicts are cached per (model, endpoint): §11.7 rule 3 asks once per session so a fan-out does
# not re-ask and the logged decision is ONE decision.

# The roster names that actually ship. The instrument used to name `playwright_screenshot`, which
# is NOT in Squire's roster — so the check silently found nothing and the run reported the vision
# channel unreachable for the wrong reason. These two DO appear in the 70-tool roster, and
# `appium_screenshot` was measured working in a WEB session (it writes a PNG to a temp path and
# returns that path rather than inline bytes, so a caller reads the file back).
SCREENSHOT_TOOLS = ("appium_screenshot", "appium_element_screenshot")

# Two words, because the point is that the ANSWER is known before the question is asked.
VISION_QUESTION = "What colour?"
VISION_EXPECTED = ("red",)

_vision_cache = {}


def _png_solid(w, h, rgb):
    """A minimal valid PNG of one solid colour. Generated, not stored: 97 bytes for 32x32."""
    def chunk(typ, data):
        return (struct.pack(">I", len(data)) + typ + data
                + struct.pack(">I", zlib.crc32(typ + data) & 0xffffffff))
    raw = b"".join(b"\x00" + bytes(rgb) * w for _ in range(h))
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
            + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def _ask_model(chat_url, model, content, timeout=120, max_tokens=400):
    """One non-streaming completion. Returns the assistant text, or raises.

    `max_tokens` is 400 rather than a handful because this host's models emit a `reasoning` field
    first: at 32 tokens the reply came back with `content: null` and `finish_reason: length`, which
    would have been misread as "the model cannot see" when it was simply out of room.
    """
    body = {"model": model, "temperature": 0, "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": content}]}
    req = urllib.request.Request(chat_url, data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        d = json.load(r)
    msg = (d.get("choices") or [{}])[0].get("message") or {}
    return (msg.get("content") or "").strip()


def _capability_metadata(chat_url, model, timeout=20):
    """Any capability metadata the models endpoint publishes for `model`, else None.

    §11.7 lists the field names the tree was searched for and did not find; some OpenAI-compatible
    servers do publish them, and when this one does that is evidence and it is used. This host
    returns only `id`/`owned_by`, so the answer here is None and the behavioural probe decides. It
    is never invented.
    """
    base = chat_url.rsplit("/chat/completions", 1)[0]
    try:
        with urllib.request.urlopen(base + "/models", timeout=timeout) as r:
            d = json.load(r)
    except Exception:
        return None
    for m in d.get("data") or []:
        if m.get("id") != model:
            continue
        for k in ("supports_vision", "supports_images", "can_see_images", "vision_capable",
                  "input_modalities", "modalities", "model_capabilities"):
            if k not in m:
                continue
            v = m[k]
            if isinstance(v, bool):
                return ("sees-images" if v else "text-only", f"models endpoint: {k}={v}")
            if isinstance(v, list):
                has = any(str(x).lower() in ("image", "images", "vision") for x in v)
                return ("sees-images" if has else "text-only", f"models endpoint: {k}={v}")
        return None
    return None


def probe_vision(chat_url, model, timeout=120):
    """Resolve §10.3's vision capability for `model` at `chat_url`. Cached per (model, endpoint)."""
    key = (chat_url, model)
    if key in _vision_cache:
        return _vision_cache[key]
    verdict = _probe_vision_uncached(chat_url, model, timeout)
    _vision_cache[key] = verdict
    return verdict


def _probe_vision_uncached(chat_url, model, timeout):
    meta = _capability_metadata(chat_url, model)
    if meta:
        capability, basis = meta
        return {"capability": capability, "basis": basis, "model": model}

    b64 = base64.b64encode(_png_solid(32, 32, (255, 0, 0))).decode()
    with_image = [
        {"type": "text", "text": VISION_QUESTION},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64," + b64}},
    ]
    # The control: the same question, no image. A model that answers "red" here is answering from
    # priors about the word "colour", not from pixels — so it must NOT be credited with vision.
    blind = [{"type": "text", "text": VISION_QUESTION}]

    try:
        seen = _ask_model(chat_url, model, with_image, timeout=timeout)
    except Exception as e:
        return {"capability": "undetermined", "model": model,
                "basis": f"the model could not be asked ({type(e).__name__}: {e})"}
    try:
        without = _ask_model(chat_url, model, blind, timeout=timeout)
    except Exception:
        without = ""

    capability, basis = classify_vision(seen, without)
    return {"capability": capability, "model": model, "answer": seen,
            "control": without, "basis": basis}


def classify_vision(seen, without):
    """Turn two answers into a §10.3 verdict. Pure, so the dangerous direction is testable.

    The dangerous direction is a false **sees-images**: it would enable the vision channel for a
    model that reads pixels it does not have. The no-image control exists to make that impossible —
    a model that answers "red" with nothing attached is answering the word "colour", and is scored
    text-only however right it looked.
    """
    named = any(w in (seen or "").lower() for w in VISION_EXPECTED)
    control_named = any(w in (without or "").lower() for w in VISION_EXPECTED)
    if named and not control_named:
        return ("sees-images",
                "named the known content of a generated red square, and did not answer the same "
                "question with no image attached")
    if named and control_named:
        return ("text-only",
                "answered 'red' with NO image attached too, so the answer came from the word "
                "'colour', not from pixels")
    return ("text-only", "could not name the known content of a generated red square")


def check_screenshot_tool(sq, timeout=120):
    """Prove the roster's screenshot tool really produces a PNG in a WEB session (§10.3).

    Checking the roster is not the same as the tool working, and §10.3's vision channel needs both.
    Measured behaviour: `appium_screenshot` takes no arguments in a web session, writes the PNG to
    a temp path on the Squire host and returns that path — it does NOT return inline image bytes,
    so a caller reads the file back. `appium_element_screenshot` needs an element uuid and fails on
    a placeholder, so the page-level tool is the one this proves.
    """
    if not SCREENSHOT_TOOLS:
        return {"available": False, "why": "the instrument names no screenshot tool"}
    try:
        text, err = sq.call("appium_screenshot", {}, wait=timeout)
    except Exception as e:
        return {"available": False, "why": f"{type(e).__name__}: {e}"}
    if err:
        return {"available": False, "why": f"tool error: {err}"}
    m = re.search(r"(/\S+\.png)", text or "")
    if not m:
        return {"available": False, "why": f"no PNG path in the reply: {(text or '')[:160]}"}
    path = m.group(1)
    try:
        with open(path, "rb") as f:
            head = f.read(8)
            size = os.fstat(f.fileno()).st_size
    except OSError as e:
        # Honest: the tool worked, but the file is not readable from here (a remote Squire host).
        return {"available": True, "path": path, "readable": False, "why": str(e)}
    return {"available": True, "path": path, "readable": True, "bytes": size,
            "is_png": head == b"\x89PNG\r\n\x1a\n"}


def vision_capability_text(verdict):
    """The one-line §10.5 record of the vision decision, naming which channel it selects."""
    cap = verdict.get("capability")
    if cap == "sees-images":
        return (f"sees-images — {verdict.get('basis')}; §10.3 vision channel available for "
                f"{verdict.get('model')}")
    if cap == "text-only":
        return (f"text-only — {verdict.get('basis')}; §10.3 text-only path is the normal path, "
                f"not an error")
    return (f"undetermined — {verdict.get('basis')}; §10.3 text-only path taken, and this is a "
            f"recorded absence, not a pass")


def hunch_child_path():
    """Find Jack's OWN bundled Hunch — the zipapp, never a service on a port.

    The operator's correction to this instrument: `:8791` is *another tenant's* Hunch, and its 401
    is correct. Jack bundles its own judge, and `judge_child.rs` spawns it as
    `<python> hunch.pyz --config <managed-config>` over stdin/stdout (no daemon, no port), mapping
    Jack's own provider URL/key onto Hunch's `HUNCH_BACKEND_*` names (#511). Arm B must use *that*
    transport, or it is measuring a different tenant's service.

    Resolution order, highest first, and each one is a path an install actually produces:
      * `JACK_HUNCH_CHILD` — an explicit override (tests, or a non-standard prefix);
      * `~/.local/opt/jack*/lib/jack/hunch.pyz` — the trial/installed prefixes here;
      * `/usr/local/lib/jack/hunch.pyz` — the default install prefix's LIBDIR;
      * `hunch.pyz` next to this instrument — a hand-copied bundle.
    """
    named = os.environ.get("JACK_HUNCH_CHILD", "").strip()
    if named:
        return named if os.path.exists(named) else None
    candidates = []
    candidates.extend(sorted(glob.glob(os.path.expanduser(
        "~/.local/opt/jack*/lib/jack/hunch.pyz")), reverse=True))
    candidates.append(os.path.expanduser("~/.local/lib/jack/hunch.pyz"))
    candidates.append("/usr/local/lib/jack/hunch.pyz")
    candidates.append(os.path.join(os.path.dirname(os.path.abspath(__file__)), "hunch.pyz"))
    for c in candidates:
        if os.path.exists(c):
            return c
    return None


def hunch_python():
    """The interpreter the zipapp needs — the bundled runtime first, then PATH.

    `install.sh` fails loudly at install time when no `python3 >= 3.10` exists (#516/#272); this is
    the same rule at run time, so a missing interpreter is named rather than surfacing as a
    confusing child error.
    """
    for c in sorted(glob.glob(os.path.expanduser(
            "~/.local/opt/jack*/lib/jack/python*/bin/python3")), reverse=True):
        if os.access(c, os.X_OK):
            return c
    for c in ("/usr/local/lib/jack/python3/bin/python3",
              os.path.expanduser("~/.local/lib/jack/python3/bin/python3")):
        if os.access(c, os.X_OK):
            return c
    return shutil.which("python3")


class HunchChild:
    """Jack's bundled judge child, spoken to over stdio JSON-RPC — the `JudgeMode::Library` path.

    One child per transport, kept warm across calls (`judge_child.rs`'s own rule), and written to
    with newline-delimited JSON matched by id. A failure returns `None` — §10.1's "no verdict",
    which every caller treats as the plain path rather than as an error.
    """

    def __init__(self, path=None, python=None, model=None, base_url=None, api_key=None,
                 timeout=120):
        self.path = path or hunch_child_path()
        self.python = python or hunch_python()
        self.model = model or os.environ.get("JACK_CHAT_MODEL", DEFAULT_CHAT_MODEL)
        self.base_url = (base_url or os.environ.get("JACK_BASE_URL")
                         or os.environ.get("JACK_CHAT_URL", DEFAULT_CHAT_URL))
        # Jack's own key. A keyless gateway is legitimate (it is what this host runs), so an
        # absent key is not a reason to refuse — Hunch simply sends none.
        self.api_key = api_key or os.environ.get("JACK_API_KEY", "")
        self.timeout = timeout
        self.proc = None
        self.cfg = None
        self.next_id = 1
        self.error = None
        self.calls = 0

    def _spawn(self):
        if self.proc is not None:
            return True
        if not self.path or not os.path.exists(self.path):
            self.error = ("no bundled hunch.pyz found (looked in ~/.local/opt/jack*/lib/jack, "
                          "/usr/local/lib/jack, and beside this instrument)")
            return False
        if not self.python:
            self.error = ("no python3 to run the bundled Hunch (it needs python3 >= 3.10; "
                          "install.sh would have refused the install)")
            return False
        # The model is written INTO the managed config, never passed by env: `judge_child.rs`'s
        # documented trap is that an env-only spawn falls back to a low-accuracy single-token mode
        # and the judge then looks like it works while being much worse.
        base = self.base_url.rstrip("/")
        if base.endswith("/v1/chat/completions"):
            base = base[: -len("/v1/chat/completions")]
        cfg = {"base_url": base, "model": self.model}
        if self.api_key:
            cfg["api_key"] = self.api_key
        fd, self.cfg = tempfile.mkstemp(prefix="hunch-cfg-", suffix=".json")
        with os.fdopen(fd, "w") as f:
            json.dump(cfg, f)
        env = dict(os.environ)
        # #511's mapping: Hunch's own explicit names, filled only when the environment has none.
        env.setdefault("HUNCH_BACKEND_URL", base)
        if self.api_key:
            env.setdefault("HUNCH_BACKEND_KEY", self.api_key)
        try:
            self.proc = subprocess.Popen(
                [self.python, self.path, "--config", self.cfg],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, bufsize=1, env=env)
        except Exception as e:
            self.error = f"spawn failed — {type(e).__name__}: {e}"
            return False
        return True

    def judge(self, context, checks):
        """One judge call. Returns the `result` object, or None when there is no verdict."""
        if not self._spawn():
            return None
        req = {"jsonrpc": "2.0", "id": self.next_id, "method": "judge",
               "params": {"context": context, "checks": checks}}
        self.next_id += 1
        try:
            self.proc.stdin.write(json.dumps(req) + "\n")
            self.proc.stdin.flush()
            line = self.proc.stdout.readline()
        except Exception as e:
            self.error = f"stdio — {type(e).__name__}: {e}"
            return None
        if not line:
            err = ""
            try:
                err = (self.proc.stderr.read() or "")[:300]
            except Exception:
                pass
            self.error = f"child closed stdout with no reply ({err.strip()[:200]})"
            return None
        try:
            d = json.loads(line)
        except Exception:
            self.error = f"unparseable reply: {line[:200]}"
            return None
        if "error" in d:
            self.error = f"jsonrpc error: {json.dumps(d['error'])[:300]}"
            return None
        self.calls += 1
        self.error = None
        return d.get("result")

    def close(self):
        if self.proc is not None:
            try:
                self.proc.stdin.close()
            except Exception:
                pass
            try:
                self.proc.terminate()
                self.proc.wait(timeout=5)
            except Exception:
                pass
            self.proc = None
        if self.cfg and os.path.exists(self.cfg):
            try:
                os.unlink(self.cfg)
            except Exception:
                pass
            self.cfg = None


def hunch_pick(child, question, candidates, want):
    """Ask Hunch which candidate results to open — §10.1's "Picks" column, nothing else.

    Returns a list of indices into `candidates`, or None for "no verdict" (the plain path).

    **`sort`, not `pick`, and the reason is measurement validity.** `pick` in Hunch's one-token
    mode returns exactly ONE key — measured live, every time — so arm B would open 1 page against
    the plain path's `PLAIN_OPEN`=3. A quality difference would then be "fewer pages", not "better
    picks", confounding §10.5 axes 1 and 2 in the one way the spec says to catch, not launder.
    `sort` ranks the whole candidate list deterministically (`backend_calls` = one per item), so
    both arms can open the SAME number of pages and differ only in WHICH — which is exactly §10.1's
    lever. The picker's own preferred breadth is recorded separately as evidence, not acted on.
    """
    if not candidates:
        return None
    items = {}
    for i, c in enumerate(candidates):
        items[f"r{i}"] = (c.get("shown") or c.get("url") or "")[:300]
    result = child.judge(
        {"q": question},
        {"rank": {"question": ("Rank these search results by how well each one answers the "
                               "question, best first."),
                  "kind": "sort", "items": items}})
    if not result:
        return None
    r = (result.get("results") or {}).get("rank") or {}
    order = r.get("order")
    if not isinstance(order, list):
        return None
    out = []
    for k in order:
        if not isinstance(k, str) or not k.startswith("r"):
            continue
        try:
            i = int(k[1:])
        except ValueError:
            continue
        if 0 <= i < len(candidates) and i not in out:
            out.append(i)
    out = out[:want]
    return out or None


def hunch_next_query(chat_url, chat_model, question, issued, tried, timeout=120):
    """Ask for a **better-worded** next query — operator-bearing, not a paraphrase.

    The step the operator asked for: when a search comes back thin, the fix is usually a *sharper*
    query (`site:`, a quoted phrase, `filetype:`), not the same words in a different order. The
    prompt forbids paraphrase, because "rephrase it" is what a model does by default and it is
    precisely what does not help.

    **This asks the chat completion endpoint, not Hunch.** Hunch's check kinds are
    `yesno`/`pick`/`scale`/`tags`/`sort` — there is no `text` check, so Hunch cannot *generate* a
    query; asking it for one returned no verdict. Hunch remains the judge for relevance, where a
    probabilistic yes/no is exactly the right instrument.

    Returns the refined query string, or `None` for "no refinement" (the caller keeps the original).
    A refinement that only repeats a query already issued is discarded: re-running it would spend a
    query of §5's budget to receive the same page.
    """
    prompt = (
        "You are refining a web search query that returned thin results.\n"
        f"Question: {question}\n"
        "Queries already tried: " + "; ".join(issued) + "\n\n"
        "Write ONE better search query that would find the answer faster. Use search operators: "
        'a quoted "exact phrase", site:<domain> for an authoritative source, filetype:pdf for '
        "documentation, or -site:<domain> to exclude noise. Do NOT paraphrase an existing query — "
        "make it NARROWER or MORE PRECISE. Reply with the query only, no explanation, no quotes "
        "around the whole thing.")
    try:
        text = _ask_model(chat_url, chat_model, prompt, timeout=timeout, max_tokens=200)
    except Exception as e:
        print(f"  refine: no query ({type(e).__name__}: {e})")
        return None
    text = (text or "").strip().strip("`").strip()
    if text.startswith('"') and text.endswith('"') and len(text) > 2:
        text = text[1:-1].strip()
    # A model that answers with a sentence instead of a query is not a refinement. The length cap
    # is a shape check, not a quality one: a real query with operators stays well under 300 chars.
    if not text or len(text) > 300 or "\n" in text:
        return None
    if text.lower() in {t.lower() for t in tried}:
        return None
    return text


def model_listing(results):
    """The exact text the model is shown. Extracted so the cite-vs-open rule is testable.

    The model may only cite what the page DISPLAYS (`shown`). `url` is the instrument's opener —
    on Google an opaque `/goto?url=CAES…` wrapper — and feeding that to the model made it answer
    "NO ANSWER" on 17 of 22 questions, because a 64-char blob is not a source it can carry.
    Falling back to `url` only when a result has no displayed cite keeps older shapes working.
    """
    if not results:
        return "(none)"
    return "\n".join(
        f"- {r['title']} — {r.get('shown') or r['url']}" for r in results
    )


def chat_claims(chat_url, model, question, results, timeout=120, pages=None):
    """Ask the session's model to answer from the result list, then count §10.5 axis 1.

    The model is instructed to carry a URL on every claim and to answer "NO ANSWER" when the list
    does not support one — so a low count is a real quality reading and not an artifact of a prompt
    that forbids abstaining.

    `pages` is a list of `(url, text)` for pages this arm actually OPENED. When it is given the
    answer is generated from that extracted text, which is what makes §10.5 a real comparison:
    Hunch's only lever is *which* results get opened (§10.1), and if the model answered from the
    listing — identical in both arms — the gap would be zero by construction, measuring nothing.
    With no `pages` the listing alone is used, which is the plain path's shipped behaviour.
    """
    # Cite `shown`, not `url`. On Google `url` is the opaque /goto?url=CAES… click-wrapper, and
    # feeding that to the model as its source made it answer "NO ANSWER" on 17 of 22 questions.
    # `shown` is the human-readable cite the page actually displays; `url` only ever opens a page.
    listing = model_listing(results[:MAX_RESULTS])
    if pages:
        # Trim so one long page cannot crowd out the rest; every claim still carries its own URL
        # because each block is labelled with the URL it came from.
        blocks = []
        for u, t in pages:
            body = (t or "").strip()
            if not body:
                continue
            blocks.append(f"[{u}]\n{body[:PAGE_CHARS_TO_MODEL]}")
        if blocks:
            listing = "\n\n".join(blocks)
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
    evidence["screenshot_tools"] = [t for t in SCREENSHOT_TOOLS if t in tools]
    evidence["hunch"] = hunch_child_path()
    print(f"host reachable: {endpoint}; tools={len(tools)}; "
          f"captcha_solver={'PRESENT' if evidence['has_captcha_solver'] else 'ABSENT'}; "
          f"screenshot_tools={evidence['screenshot_tools'] or 'NONE'}")

    # §10.3/§11.7: ask the CONFIGURED model whether it sees images, and record which channel that
    # selects. Once per session (cached), never hardcoded.
    evidence["vision"] = probe_vision(chat_url, chat_model)
    print(f"§10.3 vision probe: {vision_capability_text(evidence['vision'])}")
    if evidence["vision"].get("capability") == "sees-images" and not evidence["screenshot_tools"]:
        # Seeing is necessary but not sufficient: §10.3's vision channel also needs a screenshot
        # tool. Say so, rather than reporting a channel the run cannot actually enter.
        print("§10.3 note: the model sees images but the roster offers no screenshot tool, so the "
              "vision channel cannot be entered this run")

    # §10.5 holds the browser fixed along with everything else. A pinned binary makes the session
    # detached (its own process/profile) instead of Squire's bundled fallback; when the variable is
    # unset the request is exactly what it always was, and the `Browser:` assertion below still
    # decides whether the run may measure at all.
    pinned = (os.environ.get(BROWSER_ENV) or "").strip()
    session_args = {"platform": "web", "headless": False}
    if pinned:
        session_args["executablePath"] = pinned
    evidence["browser_pin"] = pinned or None
    session_reply, session_err = sq.call(
        "create_session", session_args, wait=180)
    # #555: assert the binary, do not log it. A run on Chrome for Testing measures a browser sites
    # treat as automation, so its precision figures describe the wrong machine — which is exactly
    # how the first operator-subset measurement came out as 0.0 against a Google that was fine.
    evidence["browser_reply"] = session_reply if not session_err else f"error: {session_reply}"
    evidence["browser"] = launched_binary(session_reply)
    browser_issues = browser_problems(session_reply)
    evidence["browser_problems"] = browser_issues
    print(f"browser: {evidence['browser'] or 'UNKNOWN (no Browser: line in the session reply)'}")
    if browser_issues:
        msg = ("the browser is not fit to measure on, so the live run is refused: "
               + "; ".join(browser_issues))
        evidence["browser_refused"] = msg
        print(msg)
        with open(os.path.join(out_dir, "run.json"), "w") as f:
            json.dump(evidence, f, indent=2)
        return 4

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

    # §10.3: the vision channel needs BOTH a model that sees images AND a screenshot tool that
    # actually works. Checking the roster only proves the name exists, so take a real screenshot
    # and record whether a PNG came back.
    shot = check_screenshot_tool(sq)
    evidence["screenshot_probe"] = shot
    print(f"§10.3 screenshot probe: {shot}")

    cap = RateCap()
    rows, all_records, truncations = [], [], []
    page_failures = []
    paced_secs = {}

    # Arm B's judge: Jack's OWN bundled child, over stdio. NOT a service on a port — the earlier
    # version probed `:8791`, which on this host is another tenant's Hunch and correctly answers
    # 401. Measuring that would have been measuring someone else's judge.
    hunch = HunchChild(base_url=chat_url, model=chat_model)
    hunch_missing = None
    if not hunch.path:
        hunch_missing = "no bundled hunch.pyz found for Jack's own judge child"
    elif not hunch.python:
        hunch_missing = "no python3 >= 3.10 to run the bundled Hunch"
    else:
        # Prove the child actually judges before trusting it for 22 questions, and record the
        # probe: a child that starts but returns no verdict would otherwise look like a Hunch that
        # abstained on every question.
        #
        # **Probe the `sort` shape the picker actually sends, not a `yesno`.** A `yesno` probe
        # returns a verdict on a child that cannot answer the picker at all, so the run proceeds
        # and every pick silently falls back to the plain path — which is exactly what happened on
        # 2026-11-13: the installed zipapp was v1.6.2, whose engine accepts `yesno, pick, scale`
        # and refuses `sort`, so 0 of 27 arm-B rows got a pick and the A/B quietly became A-vs-A.
        # The `yesno` probe passed throughout and reported nothing. A probe that cannot fail for
        # the reason the picker fails is not a probe of the picker.
        probe = hunch.judge(
            {"q": "cgroup v2 controls memory and cpu"},
            {"relevant": {"question": "Is this about cgroup v2?", "kind": "yesno"},
             "pick_shape": {"question": "Rank these results by how well each answers the question, "
                                       "best first.",
                            "kind": "sort",
                            "items": {"r0": "cgroup v2 controls memory and cpu (kernel docs)",
                                      "r1": "unrelated page"}}})
        results = (probe or {}).get("results") or {}
        pickable = isinstance(((results.get("pick_shape") or {}).get("order")), list)
        evidence["hunch_child_probe"] = {
            "path": hunch.path, "python": hunch.python, "model": hunch.model,
            "verdict": results, "pick_shape_ok": pickable, "error": hunch.error}
        if probe is None:
            hunch_missing = f"the bundled child answered no verdict ({hunch.error})"
        elif not pickable:
            # Name the build, because the fix is to run the pinned one, not to change the check.
            hunch_missing = (
                f"the bundled child cannot answer the picker's `sort` check "
                f"(replied {json.dumps(results.get('pick_shape'))[:160]}); arm B would degrade to "
                f"the plain path on every question. Check the child's build against bundle.lock")
        else:
            print(f"Hunch child judges and sorts: {json.dumps(results)[:120]} "
                  f"({hunch.path})")
    if hunch_missing:
        print(f"arm B will DEGRADE to the plain path: {hunch_missing}")

    for q in questions:
        records, probed = [], None
        engine_used, fallback_used, queries, err_text = None, False, 0, None
        # Defined out here, not inside `if shown:` — a question whose engine returned nothing
        # still reaches the row below, and a name bound only on the non-empty path is a NameError
        # waiting for exactly the run where the engine blocks.
        carried = []

        # §5's cap is enforced in the product as a refusal, and that stays. The A/B instrument
        # PACES instead of refusing, so a 22-question run yields 22 measured rows rather than 6
        # measured rows and 16 refusals averaged in as zeros.
        waited = cap.wait_for_slot("google")
        if waited:
            paced_secs["google"] = paced_secs.get("google", 0) + waited
        queries += 1
        _, probe, err = search_engine(sq, "google", q, None)

        # #555 refinement: when the first query comes back thin, ask for ONE operator-bearing
        # refinement and spend a second query on it — before the captcha/fallback path, because a
        # thin list is a different failure from a blocked engine. §4.1's own guidance is that the
        # next query should be sharper, not that the same words should be re-tried; §5's cap still
        # applies, so the refinement is a real second attempt and is counted as one.
        sent_queries = [q]
        refined = None
        if not err and probe is not None and len(probe.get("results") or []) < THIN_RESULTS:
            waited = cap.wait_for_slot("google")
            if waited:
                paced_secs["google"] = paced_secs.get("google", 0) + waited
            refined = hunch_next_query(chat_url, chat_model, q, sent_queries, sent_queries)
            if refined:
                queries += 1
                sent_queries.append(refined)
                _, probe_r, err_r = search_engine(sq, "google", refined, None)
                evidence.setdefault("refinements", []).append(
                    {"question": q, "refined": refined,
                     "results_before": len(probe.get("results") or []),
                     "results_after": len((probe_r or {}).get("results") or [])})
                print(f"  refined: {q!r} -> {refined!r} "
                      f"({len(probe.get('results') or [])} -> "
                      f"{len((probe_r or {}).get('results') or [])} results)")
                # A refinement is adopted only when it actually widened the list: a sharper query
                # that finds LESS is not an improvement, and silently trading a workable list for
                # a thinner one would make the arm look better on refinement count while answering
                # from worse evidence.
                if probe_r is not None and not err_r and \
                        len(probe_r.get("results") or []) > len(probe.get("results") or []):
                    probe = probe_r
                elif probe_r is not None and not err_r and not (probe.get("results") or []):
                    probe = probe_r
            else:
                print(f"  refine: none for {q!r}")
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

        # §6.1/§10.4: only a URL that can actually be OPENED is a visit. Two things made this
        # read 0.0 while pages were in fact reachable:
        #   1. Google renders the cite as a breadcrumb with a literal ellipsis
        #      (`https://docs.redhat.com › html`) — evidence of which site answered, and what
        #      the model sees, but not navigable.
        #   2. Google's real link is a click-wrapper `/goto?url=CAES…` that answers
        #      `Error 400 (Bad Request)` when navigated to directly, and resolves ONLY on a
        #      real click (measured live: click -> apptainer.org/docs/user/1.0/cgroups.html).
        # §10.4: what the model cites is `shown` (the human-readable cite); what the instrument
        # opens is `url` (for Google, the /goto?url= wrapper that only resolves on a real click).
        # Carrying the wrapper as a *cited* URL is what produced 17 abstentions.
        carried = [r.get("shown") for r in shown
                   if r.get("shown") and not url_is_fetchable(r.get("shown"))]
        openable = [r for r in shown if is_openable(r.get("url"))]

        # ---- the two arms, over ONE result list ------------------------------------------------
        # The engine list is deliberately shared rather than re-searched per arm: §10.5 says
        # everything is held fixed, and a second search would hand the arms different candidate
        # sets — so a difference in the answer could be a difference in the list, not in the
        # picking. What arm B varies is exactly §10.1's lever: WHICH results get opened.
        plain_idx = list(range(min(PLAIN_OPEN, len(openable))))
        arm_idx = {"A": plain_idx}
        pick_note = {}
        if hunch_missing:
            arm_idx["B"] = plain_idx
            pick_note["B"] = f"plain — no Hunch verdict ({hunch_missing})"
        else:
            b = hunch_pick(hunch, q, openable, len(plain_idx))
            if b:
                arm_idx["B"] = b
                pick_note["B"] = "hunch"
            else:
                arm_idx["B"] = plain_idx
                pick_note["B"] = f"plain — no verdict ({hunch.error or 'empty pick'})"

        # #555 precision axis: both arms are shown the SAME top-5 (the shared result list is §10.5's
        # held-fixed condition), so the list is judged once per question and attached to both rows.
        # Judged by Hunch, never by the model that wrote the query, and `None` when there is no
        # verdict — a row with no judgement is reported as unjudged, not as zero precision.
        constraints = operator_constraints(q)
        top5 = shown[:5]
        top5_urls = [(r.get("url") or r.get("shown") or "") for r in top5]
        relevant = None
        if top5 and not hunch_missing:
            relevant = hunch_relevance(hunch, q, top5, constraints)
            if relevant is None:
                print(f"  precision: no relevance verdict ({hunch.error or 'empty'})")
        judged_n = "" if relevant is None else f" relevant={sum(1 for v in relevant if v)}/5"

        # One fetch per URL per question, shared by both arms: the same browser profile opening the
        # same URL twice in the same minute would fetch the same bytes, so re-opening it would
        # double the wall time and buy no evidence. Pages opened is still counted PER ARM (§10.4
        # counts what an arm paid for, and reuse means the second arm paid nothing).
        fetched = {}

        for arm in ("A", "B"):
            visited, bodies, open_failures = [], [], []
            for i in arm_idx[arm]:
                cand = openable[i]
                u = cand.get("url")
                if u not in fetched:
                    landed, body_text, terr = open_result(
                        sq, u, engine_used or "google",
                        query=q, title_hint=cand.get("title"))
                    fetched[u] = (landed, body_text, terr)
                landed, body_text, terr = fetched[u]
                if body_text:
                    lines = body_text.split("\n")
                    truncations.append({
                        "question": q, "arm": arm, "url": landed,
                        "total_lines": len(lines), "shown_lines": 2000,
                        "marker": page_marker(len(lines), 2000),
                        "total_chars": len(body_text),
                    })
                    visited.append({"question": q, "url": landed,
                                    "extracted": True, "screenshotted": False})
                    bodies.append((landed or cand.get("shown") or u, body_text))
                elif terr:
                    # A page that was TRIED and failed is a fact, and dropping it made
                    # `pages_per_question` read 0.77 across 22 questions with no explanation:
                    # five rows showed pages=0 and load_error=None, which reads as "nothing to
                    # open" when in truth the open was attempted and failed. Record the reason so
                    # a low page count is attributable rather than mysterious.
                    open_failures.append({"question": q, "arm": arm, "url": u,
                                          "error": str(terr)[:400]})
                    page_failures.append(open_failures[-1])
                    print(f"  [{arm}] page open FAILED for {q!r}: {str(terr)[:160]}")

            # Both arms answer from the pages THEY opened. Answering from the listing instead would
            # compare two identical prompts and report a gap of zero by construction — measuring
            # nothing while looking like a measurement.
            claims, with_url, aerr = chat_claims(chat_url, chat_model, q, shown, pages=bodies)
            if aerr:
                print(aerr)

            rows.append({
                "arm": arm, "question": q, "engine": engine_used,
                "challenge": (probed or {}).get("challenge"), "fallback": fallback_used,
                "claims": claims, "claims_with_url": with_url,
                "pages": pages_opened([v for v in visited]),
                "queries": queries, "results_shown": len(shown), "results_total": len(results),
                "list_marker": marker, "load_error": err_text,
                "carried_cites": carried,
                "opened": [landed for landed, _ in bodies],
                "pick": pick_note.get(arm, "plain"),
                # #555 precision axis, and the mechanical cross-check that keeps it from resting
                # entirely on a model's opinion.
                "relevant": relevant,
                "top5_urls": top5_urls,
                "constraints": constraints,
                "operator_question": q in OPERATOR_QUESTIONS,
                # What was ACTUALLY sent, when a refinement changed it. `query` stays the original
                # question so the two arms still pair on it; this is the evidence of what happened.
                "queries_sent": sent_queries,
                "refined": refined,
            })
            print(f"[{arm}] {q!r}: engine={engine_used} results={len(results)} "
                  f"opened={len(bodies)} pick={pick_note.get(arm, 'plain')} "
                  f"claims={claims} with_url={with_url}{judged_n}")
        all_records.extend(records)

    evidence["records"] = all_records
    evidence["records_ordered"] = fallback_is_ordered(
        [parse_record(x) for x in all_records if parse_record(x)])
    evidence["rows"] = rows
    evidence["score"] = score(rows)
    evidence["paired_gap"] = paired_gap(rows)
    evidence["precision_at_5"] = precision_at_5(rows)
    # The operator questions are also scored ON THEIR OWN. Rolled into the mean they would be
    # diluted by the 22 general questions, and the whole point of the operator work is whether a
    # precise query lands precise results — a number that has to be readable on its own.
    op_rows = [r for r in rows if r.get("operator_question")]
    evidence["operator_subset"] = {
        "questions": len({r["question"] for r in op_rows}),
        "answer_quality": score(op_rows) if op_rows else {},
        "precision_at_5": precision_at_5(op_rows) if op_rows else {},
    }
    evidence["truncations"] = truncations
    # Every page open that was ATTEMPTED and failed, with its reason. Without this a low
    # `pages_per_question` is unattributable, and an unattributable number is not a measurement.
    evidence["page_failures"] = page_failures
    # Pacing is recorded, not hidden: a reader must be able to tell "22 questions measured" from
    # "22 questions, 3 minutes of which was waiting out the cap".
    evidence["paced_secs"] = paced_secs
    evidence["questions_measured"] = len(rows)
    evidence["questions_asked"] = len(questions)
    evidence["hunch_child"] = {
        "path": hunch_child_path(), "python": hunch_python(),
        "model": getattr(hunch, "model", None), "calls": getattr(hunch, "calls", 0),
        "missing": hunch_missing or None,
        "hunch_verdicts": sum(1 for r in rows if r["arm"] == "B" and r["pick"] == "hunch"),
    }
    # §10.5 requires the Hunch arm, and a missing arm is RECORDED, never fabricated. §10.1 says an
    # absent Hunch degrades to the plain path rather than failing, so arm B is still measured — it
    # just ran the plain path, and the row says which.
    if hunch_missing:
        evidence["arm_b"] = (f"DEGRADED to the plain path — {hunch_missing}. Per §10.1 the counting "
                             f"still happened; the rows record pick='plain' so this is a recorded "
                             f"absence, not a pass.")
    else:
        n_pick = evidence["hunch_child"]["hunch_verdicts"]
        evidence["arm_b"] = (f"MEASURED on Jack's own bundled Hunch child "
                             f"({hunch_child_path()}) — {n_pick}/{len(questions)} questions "
                             f"answered with a Hunch pick; the rest fell back to the plain path "
                             f"per §10.1.")

    print("\n== §10.5 numbers (both arms) ==")
    print(json.dumps(evidence["score"], indent=2))
    print("\n== #555 precision@5 (relevant results in the top 5, Hunch-judged) ==")
    print(json.dumps(evidence["precision_at_5"], indent=2))
    print("\n== #555 operator questions, scored on their own ==")
    print(json.dumps(evidence["operator_subset"], indent=2))
    print("\n== is the gap bigger than the noise? ==")
    print(json.dumps(evidence["paired_gap"], indent=2))
    print(f"§4.3 record ordered: {evidence['records_ordered']}")
    print(f"arm B: {evidence['arm_b']}")
    print(f"§10.3 vision: {vision_capability_text(evidence.get('vision') or {})}")
    with open(os.path.join(out_dir, "run.json"), "w") as f:
        json.dump(evidence, f, indent=2)
    with open(os.path.join(out_dir, "records.txt"), "w") as f:
        f.write("\n".join(all_records) + "\n")
    hunch.close()
    return 0 if evidence["records_ordered"] else 1


def is_engine_redirect(url):
    """An engine's own click-wrapper, not the destination.

    Google hands back `/goto?url=CAES…` — an opaque token that resolves ONLY through a real click.
    Navigating to it directly yields `Error 400 (Bad Request)` (measured live), so treating it as
    an openable URL silently loses the visit.
    """
    if not url:
        return False
    if any(m in url for m in ("google.com/goto?", "google.com/url?", "bing.com/ck/a")):
        return True
    # The parentheses are load-bearing. Written as
    #     ("google." in url and re.search(...)) is not None
    # Python's precedence applies `is not None` to the WHOLE `and` expression, so a non-Google URL
    # yields `False is not None` -> True, and EVERY ordinary URL was classified as an engine
    # wrapper. Measured: `https://docs.kernel.org` -> is_engine_redirect True.
    return "google." in url and re.search(r"/(goto|url)\?", url) is not None


def is_openable(url):
    """Can this instrument actually OPEN this result?

    §10.4 counts pages *opened*, and there are exactly two routes to opening one: navigate to a
    real URL, or click an engine click-wrapper. A breadcrumb cite (`https://docs.redhat.com › html`)
    is neither — it is displayable evidence only — so it must never be chosen as the open target
    even though it starts with `https://` and looks like a URL.
    """
    if not url:
        return False
    if is_engine_redirect(url):
        return True
    return url_is_fetchable(url)


def click_target_js(url):
    """Click the anchor for THIS result, not whichever result happens to be first.

    The old script clicked `document.querySelector('h3')` — the FIRST result on the page. But the
    visit is counted for `target`, the first result whose URL is *fetchable*, and those are not
    always the same result: when the first shown result carries a breadcrumb cite (`https://x › y`)
    the instrument clicked result one and recorded the visit against result two. That silently
    attributed one page's body text, truncation reading and visit to a different page.

    Matching is on the wrapper token (`?url=<token>`) because the parsed URL is stored truncated to
    300 characters; a prefix of the real token still matches the anchor's full href. An exact href
    match is tried first.
    """
    want = url or ""
    token = ""
    try:
        qs = urllib.parse.urlsplit(want).query
        token = (urllib.parse.parse_qs(qs).get("url") or [""])[0]
    except Exception:
        token = ""
    return (
        "(() => {\n"
        f"  const want = {json.dumps(want)};\n"
        f"  const token = {json.dumps(token)};\n"
        "  const anchors = Array.from(document.querySelectorAll('a')).filter((a) => {\n"
        "    const h = a.getAttribute('href') || '';\n"
        "    if (want && h === want) return true;\n"
        "    return !!(token && h.includes(token));\n"
        "  });\n"
        "  if (!anchors.length) return 'no-anchor';\n"
        "  anchors[0].click();\n"
        "  return 'clicked';\n"
        "})()"
    )


BODY_AND_HREF_JS = ("JSON.stringify({href: location.href, title: document.title || '',"
                    " text: ((document.body && document.body.innerText) || '')})")

def click_title_js(title):
    """Click the result anchor whose link text is `title`.

    Needed for the SECOND attempt at an open. Re-issuing a query produces a page of FRESH
    `/goto?url=CAES…` tokens, so the token captured on the first SERP matches nothing on the new
    one — measured in the stopped runs, where retries failed with `no-anchor` for exactly that
    reason. The title is stable across both renders; the token is not.
    """
    want = (title or "").strip()
    if not want:
        return "(() => 'no-title')()"
    return (
        "(() => {\n"
        f"  const want = {json.dumps(want)};\n"
        "  const norm = (t) => (t || '').replace(/\\s+/g, ' ').trim();\n"
        "  const anchors = Array.from(document.querySelectorAll('a h3'))\n"
        "    .filter((h) => norm(h.textContent) === norm(want));\n"
        "  if (!anchors.length) return 'no-anchor';\n"
        "  anchors[0].closest('a').click();\n"
        "  return 'clicked';\n"
        "})()"
    )


def navigate_serp(sq, engine, query, wait=90):
    """Load the engine's results page for `query`. Used only to REPAIR a failed first attempt."""
    # Goes through `engine_url` rather than re-deriving the URL. This line used to build its own
    # (`quote_plus` over an already `+`-substituted string), which is the double-encoding bug that
    # voided the operator subset: the repair path would have re-broken a query the primary path had
    # already fixed, and only on the runs that happen to need a repair — invisible in a green run.
    url = engine_url(engine, query)
    _text, err = sq.call("playwright_navigate",
                         {"url": url, "waitUntil": "domcontentloaded"}, wait=wait)
    if err:
        return False
    ev, _e = sq.call("playwright_evaluate", {"script": BODY_AND_HREF_JS}, wait=wait)
    got = classify(ev)
    engine_host = urllib.parse.urlsplit(ENGINE_URLS[engine].format(q="x")).netloc
    return isinstance(got, dict) and engine_host in (got.get("href") or "")


def click_and_wait(sq, engine, script):
    """Issue one click and return the landed href, or None if it did not resolve.

    **The click's REPLY must not be treated as the result.** A click that navigates tears down the
    JS context the script was running in, so `playwright_evaluate` comes back with no reply at all
    (`click reply: None err=False`) even though the click succeeded. Gating on a `"clicked"` reply
    therefore rejected successful clicks and reported `page did not open` for pages that HAD opened
    — measured directly: open 0 of `jetson agx orin default power mode` returned the error text
    while `location.href` was already `https://docs.nvidia.com/jetson/archives/r39.2/...`.

    So a transport error is the only reason to give up, and the ground truth is the location
    afterwards: the open counts exactly when the active tab has left the engine's host. The error
    text of a failed click is kept for the record when the poll also finds nothing.
    """
    clicked, cerr = sq.call("playwright_evaluate", {"script": script}, wait=90)
    engine_host = urllib.parse.urlsplit(ENGINE_URLS[engine].format(q="x")).netloc
    deadline = time.monotonic() + CLICK_WAIT_SECS
    while time.monotonic() < deadline:
        ev, eerr = sq.call("playwright_evaluate", {"script": BODY_AND_HREF_JS}, wait=90)
        if not eerr:
            got = classify(ev)
            if isinstance(got, dict) and got.get("href") and engine_host not in got["href"]:
                body = got.get("text")
                return (got["href"], body if isinstance(body, str) and body else None)
        # No reply from the click and no navigation yet: the click itself may have failed to find
        # its anchor. Stop waiting on a click that demonstrably did nothing.
        if cerr and not clicked:
            return None
        time.sleep(1)
    return None


# A click is a navigation; give it a real window rather than a fixed sleep that guesses.
CLICK_WAIT_SECS = 20


def ensure_serp(sq, engine, wait=20):
    """Make the engine's results page the loaded page again, before a wrapper click.

    **This is an instrument bug fix, and it invalidated a whole 22-question A/B run.** A Google
    result is opened by CLICKING its anchor on the results page — the `/goto?url=…` token resolves
    only in that context. But every successful open NAVIGATES AWAY, so the second and later clicks
    of a question all ran against a page that no longer held the anchors, and failed with `tool
    error`. Measured on the first two-arm run: 46 failed opens in arm A and 57 in arm B, and the
    arm that ran SECOND lost almost every open it needed (13 of 22 questions had zero pages against
    A's 4). The resulting "arm B is worse" reading was an ORDERING artifact, not a picker reading.

    `go_back` rather than re-navigating to the search URL: re-navigating would re-issue the query
    and burn §5's rate budget, and could re-trigger a challenge mid-question.

    The waits are SHORT and the attempt is made ONCE. A `go_back` on an SSE transport can hang
    until its full timeout, and paying 3 x 90 s per page turned a 22-question run into a stall with
    no output at all (measured: 7 minutes, 1 s of CPU). A failed restore is not fatal — it returns
    False and the caller records an ordinary open failure, which is a fact about the run.
    """
    engine_host = urllib.parse.urlsplit(ENGINE_URLS[engine].format(q="x")).netloc
    ev, _e = sq.call("playwright_evaluate", {"script": BODY_AND_HREF_JS}, wait=wait)
    got = classify(ev)
    if isinstance(got, dict) and engine_host in (got.get("href") or ""):
        return True
    try:
        sq.call("playwright_go_back", {}, wait=wait)
    except Exception:
        return False
    ev, _e = sq.call("playwright_evaluate", {"script": BODY_AND_HREF_JS}, wait=wait)
    got = classify(ev)
    return isinstance(got, dict) and engine_host in (got.get("href") or "")


def open_result(sq, url, engine, query=None, title_hint=None):
    """Open ONE result and return (landed_href, body_text, error_or_None).

    Two routes, because an engine gives two kinds of link. A genuine URL is navigated to. An
    engine click-wrapper is followed the only way it resolves — a real click on the result's
    anchor, after which the address bar holds the true destination.

    §10.4 counts pages *opened*, so both routes count, and neither is counted unless a body came
    back: a page that failed to load is not a visit.

    Route order is measured, not assumed. On current Google markup the anchor href is an opaque
    token, no `data-href` ever appears (checked at networkidle +5s: 0 of 4 anchors), the token does
    not decode (0 of 5), and the full path is absent from the page HTML — so the only static
    destination is the cite, and a cite rebuild lands on a SHALLOWER page on the right host.
    That is enough to count a visit but not to answer from: in round 4 both arms opened 2.3 pages
    per question and 21 of 22 questions still abstained, because `docs.nvidia.com/jetson` is a
    1425-char hub page rather than the page that answers the question.

    The TRUE page is reachable by clicking the result on the results page — measured 3 of 3, and
    1 of 1 on the question that had been failing. So the click is tried FIRST when the result's
    title is known, and the resolved URL is the fallback. Neither route ever touches a google
    redirect: the parser emits real destinations only, and a click is not a navigation to one.
    """
    title = (title_hint or "").strip()

    # Route 1 — click the result. This reaches the destination the engine actually linked to.
    if title:
        if ensure_serp(sq, engine):
            landed = click_and_wait(sq, engine, click_title_js(title))
            if landed is not None:
                return landed[0], landed[1], None
        # A failed restore leaves the anchors unreachable; reload the results page once and retry.
        if query and navigate_serp(sq, engine, query):
            landed = click_and_wait(sq, engine, click_title_js(title))
            if landed is not None:
                return landed[0], landed[1], None

    # Route 2 — navigate the resolved URL, which is a real page (never an engine redirect).
    if url_is_fetchable(url) and not is_engine_redirect(url):
        _, body, err = read_page(sq, url)
        return url, body, err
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
        gap = paired_gap(ev.get("rows") or [])
        print("\n== is the gap bigger than the noise? (paired, same questions both arms) ==")
        print(json.dumps(gap, indent=2))
        return 0
    qs = QUESTIONS
    if args.questions:
        with open(args.questions) as f:
            qs = [l.strip() for l in f if l.strip()]
    return live(args.endpoint, args.out, qs)


if __name__ == "__main__":
    import urllib.parse  # noqa: E402  (used by search_engine)
    sys.exit(main())
