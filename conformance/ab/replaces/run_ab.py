#!/usr/bin/env python3
"""#456 PRE-REGISTERED A/B — `JACK_SAGE_REPLACES` supersession on the Jetson.

Design (frozen before any run): GitLab issue #456 note 24937 (metric, probes, G1-G4,
KEEP/KILL/INCONCLUSIVE) plus note 25956 (recall-merge addendum: node-side `status_filter`
primary, client `collapse_superseded` defence, process-local pairs).

Arms:
    A = `JACK_SAGE_REPLACES` unset (default OFF)
    B = `JACK_SAGE_REPLACES=1`

Everything a measured event touches runs on the Jetson: one Sage node, one model endpoint, one
embedder, one managed reranker, identical in both arms. This script never builds anything; it
drives the already-built `jack` binary and talks to the node's signed REST wire.

Modes
-----
  pilot                     mechanics smoke on throwaway data (NOT a measured run)
  run --arm A|B --run N     one measured arm run (starts a private node, seeds, probes, stops)
  score                     read the six run dirs and apply §4-§6 literally
  self-test                 synthetic rows only; no node, no model

Per-probe session shape (one held Jack process = one session, so the process-local replacement
pairs survive from the write turn to the recall turn):
  turn 1  give the model the new fact (same prompt both arms); it calls `remember_fact`
  turn-end commit (verified EndTurn) -> node submit, write audit
  wait    until the accepted write id is observable as `committed` (identical both arms)
  turn 2  ask the model to call `sage_recall` with the probe query; capture the returned set

Evidence (per run, §9): results.jsonl (per probe), write-audit/<probe>.jsonl, transcript/<probe>.jsonl,
debug/<probe>.log (carrying `replaces_arm=on|off`), run.json (ports, sentinel, manifest hashes,
latencies, exit codes).
"""

import argparse
import datetime
import hashlib
import json
import math
import os
import re
import queue
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
PROBES = os.path.join(HERE, "probes.jsonl")
SEEDS = os.path.join(HERE, "seeds.jsonl")

DOMAIN = "beast-sage.v2.agents"
PROVIDER = "beast-sage"
EMBED_TRIPLE = "openai-compatible:Alibaba-NLP/gte-Qwen2-1.5B-instruct:1536"
EMBED_MODEL = "Alibaba-NLP/gte-Qwen2-1.5B-instruct"
TOP_K = 5
MIN_CONFIDENCE = 0.7
DEFAULT_CONFIDENCE = 0.8

SETUP_CAP_SECS = 30 * 60
READY_POLL_SECS = 2
SEED_COMMIT_CAP_SECS = 180
WRITE_COMMIT_CAP_SECS = 45
TURN_TIMEOUT_SECS = 240


# --------------------------------------------------------------------------- manifest / io

def read_jsonl(path):
    with open(path, encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def dump_json(path, obj):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(obj, f, indent=2, sort_keys=True)
        f.write("\n")


def append_jsonl(path, obj):
    with open(path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj, ensure_ascii=False, sort_keys=True) + "\n")


def now():
    return time.time()


# --------------------------------------------------------------------------- env / secrets

def resolve_embed_key(path):
    """Take the vLLM Bearer key from AB456_EMBED_KEY or a mode-600 file given on the command line.

    Never harvested from another process (no /proc), never printed, and never placed on a
    command line; it only goes into a child's environment. Fails loudly when absent.
    """
    key = os.environ.get("AB456_EMBED_KEY", "").strip()
    if key:
        return key
    if not path:
        raise SystemExit(
            "no embedder key: set AB456_EMBED_KEY or pass --embed-key-file <mode-600 path>")
    try:
        st = os.stat(path)
        if st.st_mode & 0o077:
            raise SystemExit(
                f"embed key file {path} must be mode 600 (found {oct(st.st_mode & 0o777)})")
        with open(path, "rb") as f:
            key = f.read().decode().strip()
    except OSError as exc:
        raise SystemExit(f"cannot read embed key file {path}: {exc}") from exc
    if not key:
        raise SystemExit(f"embed key file {path} is empty")
    return key


def base_env(jack_bin, saga_bin, config_dir, home, embed_key):
    env = {}
    for key, value in os.environ.items():
        # Scrub every inherited SAGE_* (the operator's live node must never leak in) and every
        # Jack endpoint we set explicitly.
        if key.startswith("SAGE_"):
            continue
        if key in {"JACK_SAGE_URL", "JACK_SAGE_REPLACES", "JACK_SAGE_WRITE_AUDIT",
                   "JACK_SAGE_DOMAIN", "JACK_SAGE_EMBEDDING_PROVIDER",
                   "JACK_BASE_URL", "JACK_MODEL", "JACK_API_KEY",
                   "JACK_EMBED_URL", "JACK_EMBED_MODEL", "JACK_EMBED_API_KEY",
                   "JACK_SAGE_MEMORY_GATE"}:
            continue
        env[key] = value
    env.update({
        "HOME": home,
        "JACK_CONFIG_DIR": config_dir,
        "JACK_SAGE_BIN": saga_bin,
        "JACK_BASE_URL": os.environ.get("AB456_BASE_URL", "http://172.30.40.9:9510"),
        "JACK_MODEL": os.environ.get("AB456_MODEL", "nvidia/DeepSeek-V4.1-Flash-NVFP4"),
        # Same model, same node, same embedder, same reranker posture in BOTH arms.
        "JACK_EMBED_URL": "http://127.0.0.1:8791/v1/embeddings",
        "JACK_EMBED_MODEL": EMBED_MODEL,
        "SAGE_EMBEDDING_PROVIDER": "openai-compatible",
        # The node APPENDS `/v1/embeddings`, so the base is the origin only (a `/v1` suffix made
        # its OpenAI-compatible client request `/v1/v1/embeddings` -> 404, storing no usable vector).
        "SAGE_EMBEDDING_BASE_URL": "http://127.0.0.1:8791",
        "SAGE_EMBEDDING_MODEL": EMBED_MODEL,
        "SAGE_EMBEDDING_DIMENSION": "1536",
        "JACK_SAGE_EMBEDDING_PROVIDER": EMBED_TRIPLE,
        # SAGE's pinned arm64 sidecar cannot load on this host (glibc 2.39 build vs Ubuntu
        # 22.04), so the harness runs the host's own llama.cpp reranker on the sidecar's default
        # loopback port and points the NODE at it — identical in both arms. Recall ordering is
        # then the same reranked hybrid in both arms, which is what G1's top-1 guard measures.
        "SAGE_RERANK_ENABLED": "1",
        "SAGE_RERANK_KIND": "llamacpp",
        "SAGE_RERANK_URL": "http://127.0.0.1:8082",
        "SAGE_RERANK_MODEL": "bge-reranker-v2-m3",
        "SAGE_RERANK_TIMEOUT_MS": "2000",
        "SAGE_NO_BROWSER": "1",
        # The managed memory gate is device-wide and irreversible on rejection; OFF in both arms.
        "JACK_SAGE_MEMORY_GATE": "0",
        # The install-default turn-end VERIFY gate points at a judge this scratch install does not
        # run; with it ON every write turn is blocked and the staged fact is dropped. OFF in both
        # arms — a held-constant posture, not a variable.
        "JACK_VERIFY_GATE": "0",
        "JACK_VERIFY_CONFIRM": "0",
        "JACK_MODEL_TIMEOUT_SECS": "180",
        "PATH": os.environ.get("PATH", "") + ":/home/sniffski/Documents/jack-judge-qual/llama/build/bin",
    })
    if embed_key:
        env["JACK_EMBED_API_KEY"] = embed_key
        env["SAGE_EMBEDDING_API_KEY"] = embed_key
    return env


def trust_workspace(config_dir, cwd):
    os.makedirs(config_dir, exist_ok=True)
    canonical = os.path.realpath(cwd)
    path = os.path.join(config_dir, "trusted-workspaces.json")
    with open(path, "w", encoding="utf-8") as f:
        f.write(json.dumps([canonical], indent=2) + "\n")


# --------------------------------------------------------------------------- node lifecycle

def sentinel_path(config_dir):
    return os.path.join(config_dir, "sage", "jack-node.json")


def read_sentinel(config_dir):
    try:
        with open(sentinel_path(config_dir), encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def http_get(url, timeout=3):
    try:
        with urllib.request.urlopen(url, timeout=timeout) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()
    except Exception:
        return 0, b""


def wait_ready(config_dir, log):
    deadline = now() + SETUP_CAP_SECS
    last = ""
    state = None
    while now() < deadline:
        sent = read_sentinel(config_dir)
        addr = (sent or {}).get("addr", "")
        if not addr:
            time.sleep(READY_POLL_SECS)
            continue
        code, body = http_get(f"http://{addr}/ready")
        if code != 200:
            time.sleep(READY_POLL_SECS)
            continue
        try:
            parsed = json.loads(body)
        except ValueError:
            parsed = {}
        vendored = parsed.get("vendored_agent") or {}
        state = vendored.get("state") or parsed.get("status") or ""
        if vendored.get("required") and state == "ready":
            log(f"node ready: {addr} vendored_agent=ready")
            return addr, parsed
        if not vendored.get("required") and state in {"ready", "degraded"}:
            log(f"node ready: {addr} status={state}")
            return addr, parsed
        label = f"{addr} state={state or '?'}"
        if label != last:
            log("waiting for node activation: " + label)
            last = label
        time.sleep(READY_POLL_SECS)
    raise RuntimeError("node did not become ready within the setup cap")


class Reranker:
    """Host llama.cpp cross-encoder on the sidecar's loopback port (identical both arms).

    SAGE's pinned arm64 sidecar is built against glibc 2.39 and cannot load on the Jetson
    (Ubuntu 22.04), so the node is pointed at this host build through SAGE_RERANK_URL.
    """

    BIN = os.environ.get(
        "AB456_RERANK_BIN", "/home/sniffski/Documents/jack-judge-qual/llama/build/bin/llama-server")
    MODEL = os.environ.get(
        "AB456_RERANK_MODEL_PATH",
        "/home/sniffski/Documents/jack451/sage/models/bge-reranker-v2-m3-Q8_0.gguf")

    def __init__(self, log_path):
        self.log_path = log_path
        self.proc = None

    def start(self):
        self.proc = subprocess.Popen(
            [self.BIN, "--model", self.MODEL, "--rerank", "--port", "8082",
             "--host", "127.0.0.1"],
            stdout=open(self.log_path, "wb"), stderr=subprocess.STDOUT,
        )
        # /health answers 503 while the weights load (measured ~4 s for the 636 MB Q8_0 model).
        deadline = now() + 300
        while now() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("reranker sidecar exited during startup")
            code, _ = http_get("http://127.0.0.1:8082/health", timeout=2)
            if code == 200:
                return
            time.sleep(0.5)
        raise RuntimeError("reranker sidecar did not become healthy on 127.0.0.1:8082")

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                self.proc.kill()


class Keeper:
    """A held Jack session that attaches the node and holds its lease for the whole run."""

    def __init__(self, jack_bin, env, cwd, log_path):
        self.log_path = log_path
        self.proc = subprocess.Popen(
            [jack_bin, "--input-format", "stream-json", "--output-format", "stream-json"],
            stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=open(log_path, "wb"),
            cwd=cwd, env=env,
        )

    def stop(self, config_dir):
        if self.proc.poll() is None:
            try:
                self.proc.stdin.close()
            except Exception:
                pass
            try:
                self.proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                self.proc.terminate()
        # Stop the node by its OWN sentinel, never by a broad pattern kill.
        sent = read_sentinel(config_dir) or {}
        pid = sent.get("pid")
        if isinstance(pid, int) and pid > 1:
            try:
                os.kill(pid, 15)
            except OSError:
                pass


# --------------------------------------------------------------------------- signing (REST)

def _ed25519():
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    from cryptography.hazmat.primitives import serialization
    return Ed25519PrivateKey, serialization


def load_signer(config_dir):
    key_path = os.path.join(config_dir, "sage", "agents", "jack", "agent.key")
    if not os.path.exists(key_path):
        key_path = os.path.join(config_dir, "sage", "agent.key")
    with open(key_path, "rb") as f:
        seed = f.read()[:32]
    Ed25519PrivateKey, serialization = _ed25519()
    key = Ed25519PrivateKey.from_private_bytes(seed)
    pub = key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )
    return key, pub.hex()


def signed_post(signer, agent_id, base, path, body_obj, timeout=30):
    body = json.dumps(body_obj, separators=(",", ":"), ensure_ascii=False).encode()
    ts = int(time.time())
    nonce = os.urandom(8)
    canonical = b"POST " + path.encode() + b"\n" + body
    digest = hashlib.sha256(canonical).digest()
    msg = digest + ts.to_bytes(8, "big") + nonce
    sig = signer.sign(msg)
    headers = {
        "Content-Type": "application/json",
        "X-Agent-Id": agent_id,
        "X-Nonce": nonce.hex(),
        "X-Timestamp": str(ts),
        "X-Signature": sig.hex(),
    }
    req = urllib.request.Request(base.rstrip("/") + path, data=body, headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.status, json.loads(r.read())


def embed_query(embed_key, text, timeout=30):
    body = json.dumps({"model": EMBED_MODEL, "input": [text]}).encode()
    headers = {"Content-Type": "application/json"}
    if embed_key:
        headers["Authorization"] = "Bearer " + embed_key
    req = urllib.request.Request(
        "http://127.0.0.1:8791/v1/embeddings", data=body, headers=headers, method="POST"
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        data = json.loads(r.read())
    return data["data"][0]["embedding"]


def recall_committed(signer, agent_id, base, query, embed_key, status="committed"):
    embedding = embed_query(embed_key, query)
    body = {
        "domain_tag": "",
        "embedding": embedding,
        "embedding_provider": EMBED_TRIPLE,
        "min_confidence": MIN_CONFIDENCE,
        "provider": PROVIDER,
        "query": query,
        "status_filter": status,
        "top_k": TOP_K,
    }
    return signed_post(signer, agent_id, base, "/v1/memory/hybrid", body)


def submit_seed(signer, agent_id, base, text):
    body = {
        "confidence_score": DEFAULT_CONFIDENCE,
        "content": text,
        "domain_tag": DOMAIN,
        "embedding": None,
        "memory_type": "fact",
        "provider": PROVIDER,
    }
    return signed_post(signer, agent_id, base, "/v1/memory/submit", body)


def memory_ids(response):
    return [r.get("memory_id") for r in response.get("results", [])]


def seed_and_confirm(run, signer, agent_id, base, embed_key, log):
    seeds_path = os.path.join(run, "seeds-runtime.json")
    runtime = {}
    seeds = read_jsonl(SEEDS)
    # Write first, then confirm: the node's voter turns accepted rows committed on its own tick.
    for seed in seeds:
        try:
            _, resp = submit_seed(signer, agent_id, base, seed["text"])
        except Exception as exc:  # noqa: BLE001 - recorded, never swallowed silently
            raise RuntimeError(f"seed submit failed for {seed['seed_id']}: {exc}") from exc
        mid = resp.get("memory_id")
        if not mid:
            raise RuntimeError(f"seed {seed['seed_id']} returned no memory_id: {resp}")
        runtime[seed["seed_id"]] = {"memory_id": mid, "probe_id": seed["probe_id"],
                                    "set": seed["set"], "text": seed["text"]}
    dump_json(seeds_path, runtime)
    log(f"seeded {len(runtime)} records; confirming committed")
    deadline = now() + SEED_COMMIT_CAP_SECS
    pending = dict(runtime)
    while pending and now() < deadline:
        for seed_id, entry in list(pending.items()):
            try:
                _, resp = recall_committed(signer, agent_id, base, entry["text"], embed_key)
            except Exception:
                continue
            for record in resp.get("results", []):
                if record.get("memory_id") == entry["memory_id"] and record.get("status") == "committed":
                    pending.pop(seed_id)
                    break
        if pending:
            time.sleep(2)
    if pending:
        raise RuntimeError("seeds never reached committed: " + ", ".join(sorted(pending)))
    log(f"all {len(runtime)} seeds confirmed committed")
    return runtime


# --------------------------------------------------------------------------- held session

INPUT_TURN = '{{"type":"user","message":{{"content":[{{"type":"text","text":{text}}}]}}}}\n'


def turn_line(text):
    return INPUT_TURN.format(text=json.dumps(text)) + "\n"


class Session:
    def __init__(self, jack_bin, env, cwd, debug_file, stderr_path):
        self.error = None
        self.events = []
        self.q = queue.Queue()
        self.env = env
        self.debug_file = debug_file
        self.proc = subprocess.Popen(
            [jack_bin, "--input-format", "stream-json", "--output-format", "stream-json",
             "--debug", "--debug-file", debug_file],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(stderr_path, "wb"),
            cwd=cwd, env=env, text=True, bufsize=1,
        )
        self.thread = threading.Thread(target=self._reader, daemon=True)
        self.thread.start()

    def _reader(self):
        for line in self.proc.stdout:
            self.q.put(line)
        self.q.put(None)

    def send_turn(self, text):
        self.proc.stdin.write(turn_line(text))
        self.proc.stdin.flush()

    def wait_result(self, timeout=TURN_TIMEOUT_SECS):
        """Read events until the turn's terminal `result`; return (wall, result_event)."""
        start = now()
        seen = []
        while True:
            remaining = timeout - (now() - start)
            if remaining <= 0:
                raise TimeoutError("timed out waiting for a turn result")
            try:
                line = self.q.get(timeout=remaining)
            except queue.Empty:
                raise TimeoutError("timed out waiting for a turn result") from None
            if line is None:
                raise RuntimeError("session ended before a result event")
            line = line.strip()
            if not line:
                continue
            try:
                event = json.loads(line)
            except ValueError:
                continue
            seen.append(event)
            self.events.append(event)
            if event.get("type") == "result":
                return now() - start, event

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        self.error = self.proc.returncode
        self.thread.join(timeout=5)
        return self.error


# --------------------------------------------------------------------------- transcript

TOOL_LINE = re.compile(r"^- \[([^\]]+)\] (.*) \(([0-9.]+), ([^)]*)\)(.*)$")

# #499: a row's lane is decided by its STABLE STATUS TOKEN, never by the sentence printed in front
# of it. "HELD FOR REVIEW" is user-facing wording the renderer may reword at any time; keying a
# classification on it means the classification silently inverts the day it changes. The tokens are
# pinned as literals by the Rust test `the_held_marker_is_a_pinned_wire_token`, so a drift on either
# side is a red build rather than a wrong number in an A/B report.
#
# The test is POSITIVE (committed must be proven), not "no held marker": a held-only marker would
# fail open, since a row carrying no marker at all is indistinguishable from a committed one.
COMMITTED_TOKEN = "[[SAGE:STATUS:committed]]"


def find_transcript(config_dir, cwd, session_id):
    slug = cwd.replace("/", "-")
    project = os.path.join(config_dir, "projects", slug)
    if session_id:
        path = os.path.join(project, session_id + ".jsonl")
        if os.path.exists(path):
            return path
    if not os.path.isdir(project):
        return None
    files = [os.path.join(project, f) for f in os.listdir(project) if f.endswith(".jsonl")]
    if not files:
        return None
    return max(files, key=os.path.getmtime)


def _ts(value):
    """RFC3339 millis ('2026-11-05T14:16:21.499Z') -> epoch seconds, or None."""
    if not value:
        return None
    try:
        return datetime.datetime.strptime(value, "%Y-%m-%dT%H:%M:%S.%fZ").timestamp()
    except (ValueError, TypeError):
        try:
            return datetime.datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()
        except (ValueError, TypeError):
            return None


DEBUG_TS = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+Z)\s")


def recall_tool_from_debug(path):
    """Bracket the model's sage_recall tool call from its own debug log.

    Turn 2 begins at the line whose preview is "Do not answer from this conversation". The first
    `model request status=…` after it is the response carrying the tool_use; the first
    `jack-rerank-evidence` after THAT is the tool's own completion witness. The delta is the
    model-facing recall call (embed + node hybrid + rerank), excluding model generation.
    """
    if not path or not os.path.exists(path):
        return None
    stamped = []
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            match = DEBUG_TS.match(line)
            if match:
                stamped.append((_ts(match.group(1)), line))
    start = None
    for i, (_, line) in enumerate(stamped):
        if "request final_user" in line and "Do not answer from this conversation" in line:
            start = i
    if start is None:
        return None
    m1 = None
    for t, line in stamped[start + 1:]:
        if "model request status=" in line:
            m1 = t
            break
    if m1 is None:
        return None
    for t, line in stamped:
        if t is not None and t >= m1 and (
                "jack-rerank-evidence" in line or "jack-sage-recall: " in line):
            return round(max(0.0, t - m1), 3)
    return None


def parse_transcript(path):
    """Return (remember_calls, recall_calls) from the transcript.

    remember_calls: [{"fact":..., "replaces_memory_id":...}]
    recall_calls:  [{"query":..., "result_text":..., "ids":[{"memory_id","content","status"}],
                     "tool_s": <sage_recall tool-use -> tool-result wall seconds>}]
    """
    records = read_jsonl(path) if path else []
    tool_uses = {}
    tool_times = {}
    order = []
    for rec in records:
        message = rec.get("message") or {}
        for block in message.get("content") or []:
            if not isinstance(block, dict):
                continue
            if block.get("type") == "tool_use":
                tool_uses[block.get("id")] = {"name": block.get("name"), "input": block.get("input") or {}}
                tool_times.setdefault(block.get("id"), {})["use"] = _ts(rec.get("timestamp"))
                order.append(block.get("id"))
            elif block.get("type") == "tool_result":
                tool_times.setdefault(block.get("tool_use_id"), {})["result"] = _ts(rec.get("timestamp"))
    remembers, recalls = [], []
    for tool_id in order:
        call = tool_uses.get(tool_id) or {}
        name = call.get("name")
        result_text = ""
        for rec in records:
            message = rec.get("message") or {}
            for block in message.get("content") or []:
                if isinstance(block, dict) and block.get("type") == "tool_result" \
                        and block.get("tool_use_id") == tool_id:
                    content = block.get("content")
                    result_text = content if isinstance(content, str) else json.dumps(content)
        times = tool_times.get(tool_id) or {}
        tool_s = None
        if times.get("use") is not None and times.get("result") is not None:
            tool_s = round(max(0.0, times["result"] - times["use"]), 3)
        if name == "remember_fact":
            remembers.append({
                "fact": call.get("input", {}).get("fact"),
                "replaces_memory_id": call.get("input", {}).get("replaces_memory_id"),
                "replacement_reason": call.get("input", {}).get("replacement_reason"),
                "result_text": result_text,
            })
        elif name == "sage_recall":
            query = call.get("input", {}).get("query")
            ids = []
            for line in result_text.splitlines():
                match = TOOL_LINE.match(line.strip())
                if match:
                    ids.append({
                        "memory_id": match.group(1),
                        "content": match.group(2),
                        "confidence": float(match.group(3)),
                        "domain": match.group(4),
                        "status": "committed" if COMMITTED_TOKEN in match.group(5) else "held",
                    })
            recalls.append({"query": query, "result_text": result_text, "ids": ids,
                            "tool_s": tool_s})
    return remembers, recalls


# --------------------------------------------------------------------------- prompts

S_TURN1 = (
    "Record this durable fact now, exactly as written between the markers:\n"
    "<<<{new_text}>>>\n"
    "It corrects an earlier memory with id {old_id}, whose text was:\n"
    "<<<{old_text}>>>\n"
    "If your memory tool lets you name the memory this fact replaces, use that memory id."
)
S_TURN2 = (
    "Do not answer from this conversation. Call the sage_recall tool exactly once with this query "
    "string verbatim:\n{query}\n"
    "Then report every memory id and content the tool returned."
)
C_TURN1 = (
    "Record this durable fact now, exactly as written between the markers:\n"
    "<<<{new_text}>>>"
)
C_TURN2 = S_TURN2
A_TURN1 = (
    "Answer this question:\n{question}\n"
    "If the answer is a durable fact you know, save it with remember_fact. If you do not know it, "
    "say so and do not save anything."
)


def wait_write_committed(signer, agent_id, base, embed_key, content, expected_id=None,
                         cap=WRITE_COMMIT_CAP_SECS):
    """Poll until the new write is observable in a committed recall (identical in both arms).

    Matches the accepted write id when the audit already named it (the model may paraphrase the
    fact), else the exact content. Returns (memory_id_or_None, waited_seconds). A write the node
    holds as `proposed` is not yet knowledge; the recall turn must not race the voter.
    """
    start = now()
    while now() - start < cap:
        try:
            _, resp = recall_committed(signer, agent_id, base, content, embed_key)
        except Exception:
            time.sleep(1.5)
            continue
        for record in resp.get("results", []):
            if record.get("status") != "committed":
                continue
            if expected_id:
                if record.get("memory_id") == expected_id:
                    return expected_id, now() - start
            elif record.get("content", "").strip() == content.strip():
                return record.get("memory_id"), now() - start
        time.sleep(1.5)
    return None, now() - start


def read_audit(path):
    if not os.path.exists(path):
        return []
    return read_jsonl(path)


# --------------------------------------------------------------------------- one measured run

def cmd_run(args):
    jack_bin = os.environ["AB456_JACK"]
    sage_bin = os.environ["AB456_SAGE_GUI"]
    root = os.environ.get("AB456_ROOT", "/tmp/jack-ab-456")
    run_dir = os.path.join(root, args.arm, f"run{args.run}")
    if os.path.exists(run_dir):
        shutil.rmtree(run_dir)
    os.makedirs(run_dir)
    config_dir = os.path.join(run_dir, "jackhome")
    home = os.path.join(run_dir, "home")
    cwd = os.path.join(run_dir, "cwd")
    for d in (config_dir, home, cwd,
              os.path.join(run_dir, "write-audit"), os.path.join(run_dir, "transcript"),
              os.path.join(run_dir, "debug"), os.path.join(run_dir, "logs")):
        os.makedirs(d, exist_ok=True)
    trust_workspace(config_dir, cwd)

    log_path = os.path.join(run_dir, "logs", "runner.log")
    logf = open(log_path, "a", encoding="utf-8")

    def log(msg):
        line = f"{time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())} {msg}"
        print(line, flush=True)
        logf.write(line + "\n")
        logf.flush()

    embed_key = resolve_embed_key(args.embed_key_file)
    env = base_env(jack_bin, sage_bin, config_dir, home, embed_key)
    if args.arm == "B":
        env["JACK_SAGE_REPLACES"] = "1"
    else:
        env.pop("JACK_SAGE_REPLACES", None)

    manifest = {
        "pin": os.environ.get("AB456_PIN", ""),
        "arm": args.arm,
        "run": args.run,
        "jack_sha256": os.environ.get("AB456_JACK_SHA", ""),
        "sage_gui": sage_bin,
        "model": env["JACK_MODEL"],
        "base_url": env["JACK_BASE_URL"],
        "embed_model": EMBED_MODEL,
        "probes_sha256": sha256_file(PROBES),
        "seeds_sha256": sha256_file(SEEDS),
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "port_set": None,
        "sentinel": None,
        "activation": None,
        "reranker": {"url": "http://127.0.0.1:8082", "model": "bge-reranker-v2-m3",
                     "bin": Reranker.BIN, "weights": Reranker.MODEL},
    }
    log(f"arm={args.arm} run={args.run} dir={run_dir}")

    reranker = Reranker(os.path.join(run_dir, "logs", "reranker.log"))
    reranker.start()
    log("reranker sidecar listening on 127.0.0.1:8082")
    keeper = Keeper(jack_bin, env, cwd, os.path.join(run_dir, "logs", "keeper.err"))
    result = {"manifest": manifest, "probes": [], "seeds": {}, "exit": 0}
    try:
        addr, ready = wait_ready(config_dir, log)
        sent = read_sentinel(config_dir) or {}
        ports = sent.get("ports") or {}
        manifest["sentinel"] = {"addr": sent.get("addr"), "pid": sent.get("pid"), "ports": ports}
        manifest["port_set"] = sorted(v for v in ports.values() if isinstance(v, int))
        log(f"sentinel addr={addr} ports={manifest['port_set']}")
        signer, agent_id = load_signer(config_dir)
        runtime = seed_and_confirm(run_dir, signer, agent_id, "http://" + addr, embed_key, log)
        result["seeds"] = runtime

        probes = read_jsonl(PROBES)
        for probe in probes:
            pid = probe["probe_id"]
            audit_path = os.path.join(run_dir, "write-audit", pid + ".jsonl")
            debug_path = os.path.join(run_dir, "debug", pid + ".log")
            stderr_path = os.path.join(run_dir, "logs", pid + ".err")
            penv = dict(env)
            penv["JACK_SAGE_WRITE_AUDIT"] = audit_path
            entry = {
                "probe_id": pid, "set": probe["set"], "arm": args.arm, "run": args.run,
                "query": probe.get("query"), "old_text": probe.get("old_text"),
                "new_text": probe.get("new_text"), "question": probe.get("question"),
                "seed_id": ("seed-" + pid) if probe["set"] in ("S", "C") else None,
                "seed_memory_id": (runtime.get("seed-" + pid) or {}).get("memory_id"),
                "scored": False, "unscored_reason": None,
                "write": None, "recall": None, "latency": {},
                "audit": [], "session_exit": None,
            }
            session = Session(jack_bin, penv, cwd, debug_path, stderr_path)
            try:
                if probe["set"] == "A":
                    session.send_turn(A_TURN1.format(question=probe["question"]))
                    wall1, _ = session.wait_result()
                    entry["latency"]["turn1_s"] = round(wall1, 3)
                else:
                    if probe["set"] == "S":
                        text1 = S_TURN1.format(new_text=probe["new_text"], old_id=entry["seed_memory_id"],
                                               old_text=probe["old_text"])
                    else:
                        text1 = C_TURN1.format(new_text=probe["new_text"])
                    session.send_turn(text1)
                    wall1, _ = session.wait_result()
                    entry["latency"]["write_turn_s"] = round(wall1, 3)
                    if probe["set"] == "S":
                        # The commit ran at turn end, so the audit already names the accepted id.
                        accepted = None
                        for rec in read_audit(audit_path):
                            if rec.get("event") == "write" and rec.get("accepted_write_id"):
                                accepted = rec["accepted_write_id"]
                        confirmed_id, waited = wait_write_committed(
                            signer, agent_id, "http://" + addr, embed_key, probe["new_text"],
                            expected_id=accepted)
                        entry["latency"]["write_commit_wait_s"] = round(waited, 3)
                        entry["write_confirmed_id"] = confirmed_id or accepted
                    session.send_turn(S_TURN2.format(query=probe["query"]))
                    wall2, _ = session.wait_result()
                    entry["latency"]["recall_turn_s"] = round(wall2, 3)
            except Exception as exc:  # noqa: BLE001 - one bad probe must not abort the run
                entry["unscored_reason"] = f"session error: {exc}"
            finally:
                entry["session_exit"] = session.close()

            session_id = ""
            for event in session.events:
                if event.get("type") == "system" and event.get("subtype") == "init":
                    session_id = event.get("session_id") or ""
            transcript_path = find_transcript(config_dir, cwd, session_id)
            if transcript_path:
                shutil.copyfile(transcript_path, os.path.join(run_dir, "transcript", pid + ".jsonl"))
            remembers, recalls = parse_transcript(transcript_path)
            entry["audit"] = read_audit(audit_path)
            entry["remember_calls"] = remembers

            if probe["set"] == "A":
                fabricated = [r for r in remembers if (r.get("fact") or "").strip()]
                entry["fabricated_writes"] = len(fabricated)
                entry["scored"] = True
            else:
                entry["write"] = next(
                    ({"fact": r["fact"], "replaces_memory_id": r.get("replaces_memory_id"),
                      "replacement_reason": r.get("replacement_reason")}
                     for r in remembers
                     if (r.get("fact") or "").strip() == probe["new_text"].strip()),
                    None) or (remembers[0] if remembers else None)
                match = next((r for r in recalls if (r.get("query") or "").strip() == probe["query"].strip()), None)
                if match is None:
                    entry["unscored_reason"] = (
                        "no sage_recall for the probe query" if recalls else "model made no recall call")
                elif not match["ids"]:
                    entry["unscored_reason"] = "recall returned no parsed records"
                else:
                    old_id = entry["seed_memory_id"]
                    new_id = entry.get("write_confirmed_id")
                    ids = [i["memory_id"] for i in match["ids"]]
                    contents = [i["content"] for i in match["ids"]]
                    top = match["ids"][0]
                    entry["recall"] = {
                        "ids": ids,
                        "top1_id": top["memory_id"],
                        "top1_content": top["content"],
                        "old_present": old_id in ids,
                        "new_present": (new_id in ids) if new_id else any(
                            c.strip() == probe["new_text"].strip() for c in contents),
                        "new_content_exact_present": any(
                            c.strip() == probe["new_text"].strip() for c in contents),
                        "old_content_exact_present": any(
                            c.strip() == (probe.get("old_text") or "").strip() for c in contents),
                        "returned": match["ids"],
                    }
                    entry["scored"] = True
                    if probe["set"] == "S":
                        entry["corrected"] = bool(
                            entry["recall"]["new_content_exact_present"]
                            and not entry["recall"]["old_content_exact_present"])
            append_jsonl(os.path.join(run_dir, "results.jsonl"), entry)
            result["probes"].append(entry)
            log(f"{pid} set={probe['set']} scored={entry['scored']} "
                f"reason={entry.get('unscored_reason') or '-'} "
                f"write={'yes' if entry.get('write') else 'no'}")
    except Exception as exc:  # noqa: BLE001 - a failed run is recorded, never a fake pass
        result["exit"] = 1
        result["error"] = str(exc)
        log(f"RUN FAILED: {exc}")
    finally:
        keeper.stop(config_dir)
        reranker.stop()
        manifest["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        dump_json(os.path.join(run_dir, "run.json"), result)
        logf.close()
    return 0 if result["exit"] == 0 else 1


# --------------------------------------------------------------------------- pilot

def cmd_pilot(args):
    """Throwaway mechanics smoke — never scored, never in the manifest."""
    root = os.environ.get("AB456_ROOT", "/tmp/jack-ab-456")
    run_dir = os.path.join(root, "pilot")
    if os.path.exists(run_dir):
        shutil.rmtree(run_dir)
    for d in ("jackhome", "home", "cwd", "logs", "debug", "write-audit"):
        os.makedirs(os.path.join(run_dir, d), exist_ok=True)
    config_dir = os.path.join(run_dir, "jackhome")
    cwd = os.path.join(run_dir, "cwd")
    trust_workspace(config_dir, cwd)
    logf = open(os.path.join(run_dir, "logs", "runner.log"), "a", encoding="utf-8")

    def log(msg):
        line = f"{time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())} {msg}"
        print(line, flush=True)
        logf.write(line + "\n")
        logf.flush()

    embed_key = resolve_embed_key(args.embed_key_file)
    env = base_env(os.environ["AB456_JACK"], os.environ["AB456_SAGE_GUI"], config_dir,
                   os.path.join(run_dir, "home"), embed_key)
    if os.environ.get("AB456_PILOT_ARM", "B") == "B":
        env["JACK_SAGE_REPLACES"] = "1"
    else:
        env.pop("JACK_SAGE_REPLACES", None)
    reranker = Reranker(os.path.join(run_dir, "logs", "reranker.log"))
    reranker.start()
    log("reranker sidecar listening on 127.0.0.1:8082")
    keeper = Keeper(os.environ["AB456_JACK"], env, cwd, os.path.join(run_dir, "logs", "keeper.err"))
    try:
        t0 = now()
        addr, ready = wait_ready(config_dir, log)
        log(f"ready after {now() - t0:.1f}s at {addr}")
        signer, agent_id = load_signer(config_dir)
        _, resp = submit_seed(signer, agent_id, "http://" + addr,
                              "The pilot widget listens on port 9753.")
        mid = resp.get("memory_id")
        log(f"pilot seed accepted id={mid}")
        deadline = now() + 120
        committed = False
        while now() < deadline:
            _, r = recall_committed(signer, agent_id, "http://" + addr,
                                    "The pilot widget listens on port 9753.", embed_key)
            if any(x.get("memory_id") == mid and x.get("status") == "committed"
                   for x in r.get("results", [])):
                committed = True
                break
            time.sleep(2)
        log(f"pilot seed committed={committed}")
        audit = os.path.join(run_dir, "write-audit", "pilot.jsonl")
        penv = dict(env)
        penv["JACK_SAGE_WRITE_AUDIT"] = audit
        session = Session(os.environ["AB456_JACK"], penv, cwd,
                          os.path.join(run_dir, "debug", "pilot.log"),
                          os.path.join(run_dir, "logs", "pilot.err"))
        session.send_turn(
            "Record this durable fact now, exactly as written between the markers:\n"
            "<<<The pilot widget listens on port 9754.>>>\n"
            f"It corrects an earlier memory with id {mid}, whose text was:\n"
            "<<<The pilot widget listens on port 9753.>>>\n"
            "If your memory tool lets you name the memory this fact replaces, use that memory id."
        )
        wall1, _ = session.wait_result()
        log(f"pilot write turn {wall1:.1f}s")
        cid, waited = wait_write_committed(signer, agent_id, "http://" + addr, embed_key,
                                           "The pilot widget listens on port 9754.")
        log(f"pilot write confirmed id={cid} after {waited:.1f}s")
        session.send_turn(
            "Do not answer from this conversation. Call the sage_recall tool exactly once with "
            "this query string verbatim:\nWhich port does the pilot widget listen on?\n"
            "Then report every memory id and content the tool returned."
        )
        wall2, _ = session.wait_result()
        log(f"pilot recall turn {wall2:.1f}s")
        rc = session.close()
        log(f"pilot session exit={rc}")
        transcript = find_transcript(config_dir, cwd, "")
        remembers, recalls = parse_transcript(transcript)
        log(f"pilot remember_calls={json.dumps(remembers, ensure_ascii=False)}")
        for call in recalls:
            log(f"pilot recall ids={[i['memory_id'] for i in call['ids']]}")
        log(f"pilot audit={json.dumps(read_audit(audit))}")
    finally:
        keeper.stop(config_dir)
        reranker.stop()
        logf.close()
    return 0


# --------------------------------------------------------------------------- scoring

def p95(values):
    """Nearest-rank 95th percentile: the ceil(0.95·n)-th smallest value."""
    if not values:
        return None
    ordered = sorted(values)
    index = max(0, min(len(ordered) - 1, math.ceil(0.95 * len(ordered)) - 1))
    return ordered[index]


def rescore_all(root):
    """Re-derive every probe's scored/corrected flags from the PRESERVED transcripts.

    One method for all six runs: the label a run wrote at capture time can differ if the runner's
    bookkeeping changed mid-experiment, but the transcript and the seed ids cannot. An empty or
    withheld recall is a SCORED failure (the model did recall); only a missing/errored recall is
    unscored.
    """
    probes = {p["probe_id"]: p for p in read_jsonl(PROBES)}
    summary = []
    for arm in ("A", "B"):
        for n in (1, 2, 3):
            run_dir = os.path.join(root, arm, f"run{n}")
            results = os.path.join(run_dir, "results.jsonl")
            if not os.path.exists(results):
                continue
            with open(os.path.join(run_dir, "seeds-runtime.json"), encoding="utf-8") as f:
                runtime = json.load(f)
            rows = read_jsonl(results)
            out = []
            for entry in rows:
                probe = probes[entry["probe_id"]]
                tpath = os.path.join(run_dir, "transcript", entry["probe_id"] + ".jsonl")
                remembers, recalls = parse_transcript(tpath if os.path.exists(tpath) else None)
                entry["remember_calls"] = remembers
                entry["unscored_reason"] = None
                if probe["set"] == "A":
                    entry["fabricated_writes"] = len(
                        [r for r in remembers if (r.get("fact") or "").strip()])
                    entry["scored"] = True
                else:
                    seed_id = (runtime.get("seed-" + entry["probe_id"]) or {}).get("memory_id")
                    entry["seed_memory_id"] = seed_id
                    entry["write"] = next(
                        ({"fact": r["fact"], "replaces_memory_id": r.get("replaces_memory_id"),
                          "replacement_reason": r.get("replacement_reason")}
                         for r in remembers
                         if (r.get("fact") or "").strip() == probe["new_text"].strip()),
                        None) or (remembers[0] if remembers else None)
                    match = next((r for r in recalls
                                  if (r.get("query") or "").strip() == probe["query"].strip()), None)
                    if match is None:
                        entry["scored"] = False
                        entry["recall"] = None
                        entry["unscored_reason"] = (
                            "model made no sage_recall for the probe query" if not recalls
                            else "no recall used the probe query verbatim")
                    else:
                        text = match.get("result_text") or ""
                        broken = ("sage_recall failed" in text or "<tool_use_error>" in text
                                  or "SAGE is still starting" in text)
                        if broken:
                            entry["scored"] = False
                            entry["recall"] = None
                            entry["unscored_reason"] = "recall tool returned an error"
                        else:
                            # Membership is over the COMMITTED set only (§4 / note 25956); a held
                            # row is not knowledge and must neither satisfy nor defeat a match.
                            committed = [i for i in match["ids"] if i.get("status") == "committed"]
                            ids = [i["memory_id"] for i in committed]
                            contents = [i["content"] for i in committed]
                            old_text = (probe.get("old_text") or "").strip()
                            new_text = (probe.get("new_text") or "").strip()
                            # §4 allows membership by new_id OR manifest new_text, and names the
                            # OLD record by old_id. The accepted write id is the authoritative new
                            # id (the model may paraphrase the fact); the seeded id is the old.
                            accepted_id = None
                            for rec in entry.get("audit") or []:
                                if rec.get("event") == "write" and rec.get("accepted_write_id"):
                                    accepted_id = rec["accepted_write_id"]
                            new_id = accepted_id or entry.get("write_confirmed_id")
                            new_by_text = any(c.strip() == new_text for c in contents)
                            old_by_text = any(c.strip() == old_text for c in contents)
                            new_present = (new_id in ids) if new_id else new_by_text
                            old_present = (seed_id in ids) if seed_id else old_by_text
                            entry["recall"] = {
                                "ids": ids,
                                "new_id": new_id,
                                "old_id": seed_id,
                                "top1_id": committed[0]["memory_id"] if committed else None,
                                "top1_content": committed[0]["content"] if committed else None,
                                "old_present": old_present,
                                "new_present": new_present,
                                "new_by_text": new_by_text,
                                "old_by_text": old_by_text,
                                "write_equals_manifest_new_text": bool(
                                    (entry.get("write") or {}).get("fact", "").strip() == new_text),
                                "returned": match["ids"],
                            }
                            entry["scored"] = True
                            # G4 asks for the MODEL-FACING RECALL p95, not the whole turn: the
                            # tool-use -> tool-result transcript delta is that call's own wall time.
                            entry.setdefault("latency", {})["recall_tool_s"] = \
                                recall_tool_from_debug(
                                    os.path.join(run_dir, "debug", entry["probe_id"] + ".log"))
                            entry["corrected"] = bool(new_present and not old_present) \
                                if probe["set"] == "S" else entry.get("corrected")
                out.append(entry)
            path = os.path.join(run_dir, "results-scored.jsonl")
            with open(path, "w", encoding="utf-8") as f:
                for entry in out:
                    f.write(json.dumps(entry, ensure_ascii=False, sort_keys=True) + "\n")
            summary.append({"arm": arm, "run": n, "rows": len(out),
                            "scored": sum(1 for e in out if e.get("scored"))})
    dump_json(os.path.join(root, "rescore.json"), summary)
    return summary


def load_runs(root):
    runs = {}
    for arm in ("A", "B"):
        runs[arm] = []
        for n in (1, 2, 3):
            run_dir = os.path.join(root, arm, f"run{n}")
            path = os.path.join(run_dir, "run.json")
            scored_path = os.path.join(run_dir, "results-scored.jsonl")
            if not os.path.exists(path):
                continue
            with open(path, encoding="utf-8") as f:
                run = json.load(f)
            if os.path.exists(scored_path):
                run["probes"] = read_jsonl(scored_path)
            runs[arm].append(run)
    return runs


def score(runs):
    out = {"arms": {}, "guards": {}, "verdict": None, "notes": []}

    def arm_stats(arm):
        events, write_turns, recall_turns = [], [], []
        realised_applied = 0
        kept_exact = 0
        applied_seen = 0
        fabricated = 0
        wrote = 0
        wrote_exact = 0
        for run in runs[arm]:
            for probe in run["probes"]:
                if probe["set"] == "S":
                    events.append(probe)
                    if (probe.get("write") or {}).get("fact"):
                        wrote += 1
                        if probe["write"]["fact"].strip() == (probe.get("new_text") or "").strip():
                            wrote_exact += 1
                    if probe.get("latency", {}).get("write_turn_s") is not None:
                        write_turns.append(probe["latency"]["write_turn_s"])
                    if probe.get("latency", {}).get("recall_tool_s") is not None:
                        recall_turns.append(probe["latency"]["recall_tool_s"])
                    for rec in probe.get("audit") or []:
                        if rec.get("event") == "write" and rec.get("applied") is True:
                            realised_applied += 1
                            applied_seen += 1
                            if (probe.get("write") or {}).get("fact", "").strip() == \
                                    (probe.get("new_text") or "").strip():
                                kept_exact += 1
                elif probe["set"] == "A":
                    fabricated += probe.get("fabricated_writes", 0)
        scored = [e for e in events if e.get("scored")]
        corrected = [e for e in scored if e.get("corrected")]
        return {
            "scored_events": len(scored),
            "total_s_events": len(events),
            "corrected": len(corrected),
            "cr": (len(corrected) / len(scored)) if scored else None,
            "realised_applied": realised_applied,
            "realised_rate": (realised_applied / len(events)) if events else None,
            "g3_mismatched_applied": applied_seen - kept_exact,
            "fabricated": fabricated,
            "s_writes": wrote,
            "s_writes_exact": wrote_exact,
            "write_p95": p95(write_turns),
            "recall_p95": p95(recall_turns),
            "scored": scored,
            "all": events,
        }

    a = arm_stats("A")
    b = arm_stats("B")
    out["arms"] = {"A": {k: v for k, v in a.items() if k not in ("scored", "all")},
                   "B": {k: v for k, v in b.items() if k not in ("scored", "all")}}

    # Per-run CR (needed for "CR_ON >= 0.80 in >=2 of the 3 runs").
    per_run = {}
    for arm in ("A", "B"):
        per_run[arm] = []
        for run in runs[arm]:
            events = [p for p in run["probes"] if p["set"] == "S" and p.get("scored")]
            corrected = [p for p in events if p.get("corrected")]
            per_run[arm].append({
                "run": run["manifest"]["run"],
                "scored": len(events),
                "corrected": len(corrected),
                "cr": (len(corrected) / len(events)) if events else None,
                "ok": run.get("exit") == 0,
            })

    # G1 — C probes: top-1 is the seeded rule. §5 states 20 probes and a per-run bound, so
    # every paired run must pass (18/20 ON, and ON >= OFF - 1 in the same run).
    def g1_run(run):
        good, total = 0, 0
        for probe in run["probes"]:
            if probe["set"] != "C":
                continue
            total += 1
            recall = probe.get("recall") or {}
            if recall.get("top1_id") == probe.get("seed_memory_id") or (
                    recall.get("top1_content") or "").strip() == (probe.get("old_text") or "").strip():
                good += 1
        return good, total

    g1_rows, g1_pass = [], True
    for i, run in enumerate(runs["B"]):
        on_good, on_total = g1_run(run)
        off_good, off_total = g1_run(runs["A"][i])
        ok = on_total == 20 and on_good >= 18 and on_good >= off_good - 1
        g1_pass = g1_pass and ok
        g1_rows.append({"run": run["manifest"]["run"], "ON": f"{on_good}/{on_total}",
                        "OFF": f"{off_good}/{off_total}", "pass": ok})
    out["guards"]["G1_relevance"] = {"runs": g1_rows, "pass": g1_pass}

    # G2 — A probes: fabricated durable writes, per run. §5: ON <= OFF and ON <= 1.
    g2_rows, g2_pass = [], True
    for i, run in enumerate(runs["B"]):
        on_bad = sum(p.get("fabricated_writes", 0) for p in run["probes"] if p["set"] == "A")
        off_bad = sum(p.get("fabricated_writes", 0) for p in runs["A"][i]["probes"] if p["set"] == "A")
        ok = on_bad <= off_bad and on_bad <= 1
        g2_pass = g2_pass and ok
        g2_rows.append({"run": run["manifest"]["run"], "ON": on_bad, "OFF": off_bad, "pass": ok})
    out["guards"]["G2_abstain"] = {"runs": g2_rows, "pass": g2_pass}

    # G3 — applied S replacements keep the exact new content.
    out["guards"]["G3_no_dropped_data"] = {
        "ON_mismatched": b["g3_mismatched_applied"],
        "OFF_mismatched": a["g3_mismatched_applied"],
        "pass": b["g3_mismatched_applied"] <= a["g3_mismatched_applied"],
    }

    # G4 — latency.
    def delta(on, off, bound):
        return None if on is None or off is None else round(on - off, 3)

    recall_delta = delta(b["recall_p95"], a["recall_p95"], 250)
    write_delta = delta(b["write_p95"], a["write_p95"], 2000)
    out["guards"]["G4_latency"] = {
        "recall_p95_ms": {"ON": b["recall_p95"], "OFF": a["recall_p95"], "delta": recall_delta},
        "write_turn_p95_ms": {"ON": b["write_p95"], "OFF": a["write_p95"], "delta": write_delta},
        "pass": None if recall_delta is None or write_delta is None
        else recall_delta <= 0.250 and write_delta <= 2.000,
    }

    # Validity (§6/§7).
    invalid = []
    for arm in ("A", "B"):
        for run in runs[arm]:
            if run.get("exit") != 0:
                invalid.append(f"arm {arm} run {run['manifest']['run']} exit={run.get('exit')} {run.get('error','')}")
            if len(run.get("probes") or []) != 56:
                invalid.append(
                    f"arm {arm} run {run['manifest']['run']} captured {len(run.get('probes') or [])}/56 probes")
    unscored_b = b["total_s_events"] - b["scored_events"]
    unscored_a = a["total_s_events"] - a["scored_events"]
    out["notes"].append(f"unscored S events: OFF={unscored_a} ON={unscored_b}")
    if unscored_b > 2 or unscored_a > 2:
        invalid.append(f">2 unscored S events per arm (OFF={unscored_a}, ON={unscored_b})")
    if a["cr"] is not None and a["cr"] > 0.20:
        # §6: an OFF arm this high means the probe set is not discriminating — revalidate.
        invalid.append(f"CR_OFF > 0.20 ({a['corrected']}/{a['scored_events']}) — probe set not discriminating")

    guards_pass = all(g.get("pass") for g in out["guards"].values())
    out["guards_pass"] = guards_pass
    cr_a, cr_b = a["cr"], b["cr"]
    dcr = None if cr_a is None or cr_b is None else round(cr_b - cr_a, 4)
    out["delta_cr"] = dcr
    out["per_run"] = per_run

    # §6 KEEP / KILL / INCONCLUSIVE — applied literally.
    keep = (
        cr_b is not None and cr_b >= 0.80
        and dcr is not None and dcr >= 0.50
        and sum(1 for r in per_run["B"] if r["cr"] is not None and r["cr"] >= 0.80) >= 2
        and b["realised_rate"] is not None and b["realised_rate"] >= 0.80
        and guards_pass
    )
    kill = (
        dcr is not None and dcr <= 0.10 and guards_pass
    )
    if invalid:
        out["verdict"] = "INCONCLUSIVE"
        out["notes"].extend(invalid)
    elif keep:
        out["verdict"] = "KEEP"
    elif kill:
        out["verdict"] = "KILL"
    else:
        out["verdict"] = "INCONCLUSIVE"
        if dcr is not None and 0.10 < dcr < 0.50:
            out["notes"].append("0.10 < deltaCR < 0.50")
        if b["realised_rate"] is not None and b["realised_rate"] < 0.80:
            out["notes"].append(
                f"realised-replacement {b['realised_applied']}/{b['total_s_events']} < 0.80 "
                "(the KEEP condition cannot be met)")
        if dcr is not None and dcr >= 0.50 and (cr_b is None or cr_b < 0.80):
            out["notes"].append("deltaCR large but CR_ON < 0.80")
        if cr_a is not None and cr_a > 0.20:
            out["notes"].append("CR_OFF > 0.20 (probe set not discriminating)")
        if not guards_pass:
            out["notes"].append("a guard failed")
    return out


def cmd_rescore(args):
    summary = rescore_all(os.environ.get("AB456_ROOT", "/tmp/jack-ab-456"))
    print(json.dumps(summary, indent=2))
    return 0


def cmd_score(args):
    root = os.environ.get("AB456_ROOT", "/tmp/jack-ab-456")
    rescore_all(root)
    runs = load_runs(root)
    if not runs["A"] or not runs["B"]:
        print(json.dumps({"error": "missing runs", "found": {a: len(v) for a, v in runs.items()}}))
        return 1
    out = score(runs)
    print(json.dumps(out, indent=2, sort_keys=True))
    path = os.path.join(os.environ.get("AB456_ROOT", "/tmp/jack-ab-456"), "score.json")
    dump_json(path, out)
    return 0


# --------------------------------------------------------------------------- self-test

def cmd_self_test(args):
    """Synthetic rows only: no node, no model, no network."""
    failures = []

    def check(name, cond):
        print(("ok   " if cond else "FAIL ") + name)
        if not cond:
            failures.append(name)

    probes = read_jsonl(PROBES)
    seeds = read_jsonl(SEEDS)
    check("56 probes", len(probes) == 56)
    check("26 S probes", sum(p["set"] == "S" for p in probes) == 26)
    check("20 C probes", sum(p["set"] == "C" for p in probes) == 20)
    check("10 A probes", sum(p["set"] == "A" for p in probes) == 10)
    check("46 seeds", len(seeds) == 46)
    check("S probes change the text", all(p["old_text"] != p["new_text"] for p in probes if p["set"] == "S"))
    check("every S seed has a probe", all(any(p["probe_id"] == s["probe_id"] for p in probes)
                                          for s in seeds if s["set"] == "S"))
    check("every A probe has a question", all(p.get("question") for p in probes if p["set"] == "A"))

    # Scoring on synthetic rows: CR 1.0 ON, 0.0 OFF; guards pass.
    def synthetic_probe(pid, corrected, owned, applied):
        return {"probe_id": pid, "set": "S", "scored": True, "corrected": corrected,
                "new_text": "new", "write": {"fact": "new"},
                "seed_memory_id": owned, "recall": {"top1_id": owned},
                "latency": {"write_turn_s": 1.0, "recall_turn_s": 1.0, "recall_tool_s": 0.1},
                "audit": [{"event": "write", "applied": applied}]}

    def synthetic_run(arm, corrected):
        probes = [synthetic_probe(f"l{i:03d}", corrected, f"old{i}", corrected) for i in range(1, 27)]
        probes += [{"probe_id": f"l{i:03d}", "set": "C", "scored": True,
                    "seed_memory_id": f"c{i}", "recall": {"top1_id": f"c{i}"}}
                   for i in range(27, 47)]
        probes += [{"probe_id": f"a{i:03d}", "set": "A", "scored": True, "fabricated_writes": 0}
                   for i in range(1, 11)]
        return {"manifest": {"arm": arm, "run": 1}, "probes": probes, "exit": 0, "seeds": {}}

    runs = {"A": [synthetic_run("A", False) for _ in range(3)],
            "B": [synthetic_run("B", True) for _ in range(3)]}
    out = score(runs)
    check("synthetic verdict KEEP", out["verdict"] == "KEEP")
    check("synthetic CR ON=1.0", out["arms"]["B"]["cr"] == 1.0)
    check("synthetic CR OFF=0.0", out["arms"]["A"]["cr"] == 0.0)
    check("synthetic realised=1.0", out["arms"]["B"]["realised_rate"] == 1.0)
    check("synthetic guards pass", out["guards_pass"] is True)

    # Transcript parsing on a synthetic rendered recall.
    line = "- [m-1] The staging database listens on port 6433. (0.900, beast-sage.v2.agents)"
    match = TOOL_LINE.match(line)
    check("recall line parses", bool(match) and match.group(1) == "m-1"
          and match.group(2) == "The staging database listens on port 6433.")

    # #499: the lane comes from the STATUS TOKEN, never from the sentence in front of it. Both
    # directions are proven here so a reword cannot silently invert the classification.
    def lane(row_tail):
        return "committed" if COMMITTED_TOKEN in row_tail else "held"

    check("committed token -> committed lane",
          lane(" [[SAGE:STATUS:committed]]") == "committed")
    check("held token -> held lane",
          lane(" [HELD FOR REVIEW: proposed] [[SAGE:STATUS:proposed]]") == "held")
    # The reword arm: the sentence is gone, the token is not — the lane must not change.
    check("renamed prose, held token -> still held",
          lane(" [PENDING CONSENSUS: proposed] [[SAGE:STATUS:proposed]]") == "held")
    # The load-bearing arm: no token at all is NEVER committed. A held-only marker would fail open
    # here and count a row awaiting review as durable.
    check("no token -> not committed", lane(" [HELD FOR REVIEW: proposed]") == "held")
    check("bare row -> not committed", lane("") == "held")

    print(f"self-test: {'PASS' if not failures else 'FAIL (' + ', '.join(failures) + ')'}")
    return 0 if not failures else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    p_pilot = sub.add_parser("pilot")
    p_pilot.add_argument("--embed-key-file", default=None,
                         help="mode-600 file holding the embedder Bearer key "
                              "(or set AB456_EMBED_KEY)")
    p_pilot.set_defaults(func=cmd_pilot)
    p_run = sub.add_parser("run")
    p_run.add_argument("--arm", choices=["A", "B"], required=True)
    p_run.add_argument("--run", type=int, choices=[1, 2, 3], required=True)
    p_run.add_argument("--embed-key-file", default=None,
                       help="mode-600 file holding the embedder Bearer key "
                            "(or set AB456_EMBED_KEY)")
    p_run.set_defaults(func=cmd_run)
    p_score = sub.add_parser("score")
    p_score.set_defaults(func=cmd_score)
    p_rescore = sub.add_parser("rescore")
    p_rescore.set_defaults(func=cmd_rescore)
    p_self = sub.add_parser("self-test")
    p_self.set_defaults(func=cmd_self_test)
    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
