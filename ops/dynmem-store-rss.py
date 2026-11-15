#!/usr/bin/env python3
"""#574 measurement: how much RAM does Jack's dynmem store hold for a given on-disk size?

WHAT IS MEASURED.  `open_vector_store` (`crates/jack-dynmem/src/vector.rs`) loads
`<dir>/chunks.jsonl` into a `Vec<Chunk>` and holds it for the life of the session. Two things can
account for the resident cost, and they are not the same number:

  * the PARSED STORE — the `Vec<Chunk>` and the chunk text it owns (`[heap]` / anonymous growth
    that is genuinely retained by the store), and
  * the LOADER'S OWN BUFFERS — before #574 the loader called `fs::read_to_string`, so the entire
    file existed as one contiguous `String` before the first chunk was parsed, on top of the parsed
    copy. That is one enormous anonymous mapping, and it is held by the LOADING process, which is
    why stopping the sub-agent that "caused" the memory never freed it.

A single RSS number cannot tell those apart. This harness therefore reports, per store:

  * PEAK RSS from `/proc/<pid>/status` `VmHWM` — exact, monotonic, not a sampling artefact, and
  * THE LARGEST SINGLE MAPPING from `/proc/<pid>/smaps` — its address range, its size, its RSS and
    its PATHNAME. The region name is the discriminator: `[heap]`/anonymous is retained store or a
    loader buffer; `file:` is page cache for the binary and its libraries, which the kernel can drop
    and which therefore does not count as the store's cost.

The largest-mapping number is the whole point of the issue: a ~3x-of-file-size anonymous mapping is
the loader's whole-file read, and it is exactly what a streaming loader removes.

NEWLINE EXPECTATION.  Rows are generated in the PRODUCTION shape, not a dense fixture:
`{id, text, vec: [], meta: {sessionId, workspace}}`. The write seam (`jack-core/src/dynmem.rs`,
`DynmemStore::record`) writes `vec: Vec::new(), model: None, producer: None` — sparse-only — and
serde skips the two `None` options, so `model`/`producer` are ABSENT from a production line. A
generator that fills 1536-dim dense vectors on every row measures a store Jack never writes, and a
correct harness then looks broken. `--vec-dim N` exists for the dense case and is not the default.

USAGE
  # the sweep: generate, measure and tabulate each size (this is the 512 MB A/B)
  ops/dynmem-store-rss.py --driver TARGET/release/examples/open_store --mb 0,128,512

  # one existing store
  ops/dynmem-store-rss.py --driver …/open_store --store-dir /scratch/574/store-512

  # generate only, no driver
  ops/dynmem-store-rss.py --gen /scratch/574/store-512 --mb 512 [--text-bytes 300] [--vec-dim 0]

  # analyzer only: prove the smaps classifier can fire, with synthetic text
  ops/dynmem-store-rss.py --self-test

EXIT  0 measured · 2 no samples from the driver · 3 harness error (no driver, no mode, self-test
      failure).
"""

import argparse
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time

# The stderr line `examples/open_store.rs` emits once the store is loaded, queried and settled.
STATUS_PREFIX = "STORE-STATUS"
# How long to wait for that line before declaring the driver broken. A 512 MB store is ~1.1M rows;
# a release build parses that in a couple of seconds, so anything near this bound is a fault, not a
# slow machine.
STATUS_TIMEOUT_S = 300

# Row text is real prose from a fixed vocabulary, never a degenerate repeat: BM25's IDF needs a
# non-uniform term distribution, and `"x" * 300` would make every row the same document.
WORDS = (
    "loader store chunk transcript session subagent mapping allocation resident budget "
    "content payload fold recall sparse dense embedding model namespace workspace rollback "
    "regression measurement harness sample steady plateau mapping anonymous contiguous "
    "prompt turn message history watermark index corpus token overlap ranking score cosine "
    "worker child parent process memory release eviction retain growth reclaim cap bound "
    "kernel page cache file buffer stream line reader parse serialise record append dedupe "
    "config home directory failure error retry timeout endpoint network judge pin thread "
    "tool result image text write edit read bash monitor soak witness gate schema contract"
).split()

# `.gitignore`d scratch locations are the caller's business; nothing is written outside `--gen`,
# `--store-dir` or `--scratch`.
DEFAULT_SETTLE_MS = 500
DEFAULT_SEARCH_K = 4


# --------------------------------------------------------------------------- store generation
def _text_pool(text_bytes, seed, size=4096):
    """`size` distinct prose strings of about `text_bytes` bytes each.

    A pool rather than per-row generation because a 512 MB production-shaped store is ~1.1M rows and
    rebuilding every string from the word list would dominate the run in Python. Cycling a 4096-entry
    pool still gives varied documents (production transcripts repeat themselves too) while keeping
    generation I/O-bound.
    """
    rng = random.Random(seed)
    pool = []
    for _ in range(size):
        parts = []
        n = 0
        while n < text_bytes:
            word = rng.choice(WORDS)
            parts.append(word)
            n += len(word) + 1
        pool.append(" ".join(parts))
    return pool


def _row_id(i):
    """A 36-character uuid4-shaped id. Deterministic, so a regenerated store is byte-identical."""
    return "%08x-0000-4000-8000-%012x" % (i & 0xFFFFFFFF, i)


def gen_store(dir_path, mb, text_bytes=300, vec_dim=0, seed=574):
    """Write `<dir_path>/chunks.jsonl` in the production row shape until it reaches `mb` MiB.

    Returns `(file_bytes, rows)`. `mb == 0` writes an EMPTY file, which is the baseline arm: the
    driver's own floor (binary, libc, jemalloc) with no store content at all.
    """
    os.makedirs(dir_path, exist_ok=True)
    path = os.path.join(dir_path, "chunks.jsonl")
    target = mb * 1024 * 1024
    if target == 0:
        open(path, "wb").close()
        return 0, 0

    pool = _text_pool(text_bytes, seed)
    # One session and one workspace, like a single run's store. `model`/`producer` are only present
    # on the dense arm: `add_chunk` refuses a vector with no producing model, and serde omits both
    # fields when they are `None`, which is the sparse-only production case.
    if vec_dim:
        vec_body = "[" + ",".join(["0.01"] * vec_dim) + "]"
        vec_field = '"vec":%s,"model":"gte-qwen2-1.5b-instruct","producer":"gte-qwen2"' % vec_body
    else:
        vec_field = '"vec":[]'

    rows = 0
    written = 0
    line = (
        '{"id":"%s","text":"%s",%s,"meta":{"sessionId":"574-session",'
        '"workspace":"/scratch/574/work"}}\n'
    )
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        while written < target:
            body = line % (_row_id(rows), pool[rows % len(pool)], vec_field)
            fh.write(body)
            written += len(body)
            rows += 1
    return os.path.getsize(path), rows


# --------------------------------------------------------------------------- /proc analysis
# A smaps mapping header: "7f8a1c000000-7f8a1c021000 rw-p 00000000 00:00 0   [heap]".
# The pathname is optional and is what names the region, so it is captured rather than dropped.
_HEADER = re.compile(
    r"^([0-9a-fA-F]+)-([0-9a-fA-F]+)\s+(\S+)\s+(\S+)\s+(\S+)\s+(\S+)(?:\s+(.*?))?\s*$"
)
_SIZE = re.compile(r"^\s*Size:\s+(\d+)\s+kB")
_RSS = re.compile(r"^\s*Rss:\s+(\d+)\s+kB")
_VMHWM = re.compile(r"^VmHWM:\s+(\d+)\s+kB", re.MULTILINE)
_VMRSS = re.compile(r"^VmRSS:\s+(\d+)\s+kB", re.MULTILINE)


def classify_region(pathname):
    """The region label for a smaps pathname. This is what separates retained heap from buffers.

    `[heap]` is the brk arena, anonymous mappings (no pathname, or `[anon:...]` on newer kernels)
    are what a large allocator request or a multi-MB `String` becomes, and a real path is a
    file-backed mapping — the binary, a library, or the store file itself in page cache. The three
    are NOT interchangeable: only the first two are memory the process retains by asking for it.
    """
    p = (pathname or "").strip()
    if not p:
        return "anon"
    if p.startswith("[anon:"):
        # "[anon:ld.so]" -> "anon:ld.so", so a named anon segment stays distinguishable from a bare
        # arena extent while still reading as anonymous rather than file-backed.
        return "anon:" + p[len("[anon:") :].rstrip("]")
    if p.startswith("["):
        return p
    return "file:" + os.path.basename(p)


def parse_smaps(text):
    """Every mapping in a smaps dump as a dict: start, end, range, perms, size_kb, rss_kb, path,
    region. A block with no `Size:` is skipped rather than guessed at."""
    mappings = []
    current = None
    for raw in text.splitlines():
        head = _HEADER.match(raw)
        if head and not raw.lstrip().startswith(("Size:", "Rss:", "Pss:", "Vm")):
            if current is not None and current.get("size_kb") is not None:
                mappings.append(current)
            start, end, perms, _off, _dev, _inode = head.group(1, 2, 3, 4, 5, 6)
            path = head.group(7) or ""
            current = {
                "start": int(start, 16),
                "end": int(end, 16),
                "range": "%s-%s" % (start, end),
                "perms": perms,
                "size_kb": None,
                "rss_kb": 0,
                "path": path.strip(),
            }
            current["region"] = classify_region(current["path"])
            continue
        if current is None:
            continue
        size = _SIZE.match(raw)
        if size:
            current["size_kb"] = int(size.group(1))
            continue
        rss = _RSS.match(raw)
        if rss:
            current["rss_kb"] = int(rss.group(1))
    if current is not None and current.get("size_kb") is not None:
        mappings.append(current)
    return mappings


def largest_mapping(mappings):
    """The single largest mapping by SIZE (its virtual extent, i.e. the contiguous block), tie-broken
    by RSS.

    Size, not RSS: the question is "is the store one enormous contiguous block", and a reservation
    that has not been faulted in yet still IS the block. RSS of the same mapping is reported beside
    it so a large-but-untouched reservation cannot be mistaken for resident cost.
    """
    if not mappings:
        return None
    return max(mappings, key=lambda m: (m["size_kb"], m["rss_kb"]))


def totals(mappings):
    """RSS split by region class, so 'retained' and 'file-backed' can be read separately."""
    out = {"anon": 0, "heap": 0, "file": 0, "other": 0}
    for m in mappings:
        region = m["region"]
        if region == "[heap]":
            out["heap"] += m["rss_kb"]
        elif region == "anon" or region.startswith("anon:"):
            out["anon"] += m["rss_kb"]
        elif region.startswith("file:"):
            out["file"] += m["rss_kb"]
        else:
            out["other"] += m["rss_kb"]
    return out


def parse_vmhwm(status_text):
    """`VmHWM` in KiB from `/proc/<pid>/status`, or None. Exact: the kernel's own peak, not a max
    over samples, so a peak between two samples cannot be missed."""
    m = _VMHWM.search(status_text)
    return int(m.group(1)) if m else None


def parse_vmrss(status_text):
    """`VmRSS` in KiB — the RSS AT THE MOMENT OF READING, after the driver settled.

    Reported beside the peak because the two answer different questions. A peak far above the
    settled RSS is a transitory allocation the loader freed (a whole-file `String` that was dropped);
    a settled RSS equal to the peak means the bytes are RETAINED by the living store. Reading only
    `VmHWM` cannot tell those apart, and reporting a freed transient as "the store holds N bytes"
    would be the exact error this harness exists to avoid.
    """
    m = _VMRSS.search(status_text)
    return int(m.group(1)) if m else None


def parse_status(stdout_or_err):
    """The driver's `STORE-STATUS` line as a dict of str -> str. Anchored on the prefix so any other
    driver output is ignored."""
    for line in stdout_or_err.splitlines():
        line = line.strip()
        if line.startswith(STATUS_PREFIX + " "):
            row = {}
            for token in line[len(STATUS_PREFIX) + 1 :].split():
                key, _, value = token.partition("=")
                if key:
                    row[key] = value
            return row
    return None


# --------------------------------------------------------------------------- measurement
def measure(driver, store_dir, search_k=DEFAULT_SEARCH_K, settle_ms=DEFAULT_SETTLE_MS):
    """Run `driver` against one store and return the measurement dict, or None if it never reported.

    The driver opens the store through the real API, runs `search_k` real queries and then HOLDS.
    The status line therefore arrives at steady state, and a process that keeps holding is one whose
    `VmHWM` and `smaps` can be read exactly.
    """
    proc = subprocess.Popen(
        [
            driver,
            "--store-dir",
            store_dir,
            "--search",
            str(search_k),
            "--settle",
            str(settle_ms),
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        # The driver holds forever; a new process group lets it be killed with its line reader.
        start_new_session=True,
    )
    try:
        deadline = time.time() + STATUS_TIMEOUT_S
        status = None
        collected = []
        while time.time() < deadline:
            line = proc.stderr.readline()
            if not line:
                break
            text = line.decode(errors="replace").rstrip()
            collected.append(text)
            status = parse_status(text)
            if status:
                break
        if not status:
            return {
                "error": "driver never emitted %s (rc=%s)" % (STATUS_PREFIX, proc.poll()),
                "stderr": "\n".join(collected[-8:]),
            }
        status_dir = "/proc/%d" % proc.pid
        try:
            with open(status_dir + "/status") as fh:
                status_text = fh.read()
            with open(status_dir + "/smaps") as fh:
                smaps_text = fh.read()
        except (FileNotFoundError, ProcessLookupError):
            return {"error": "driver exited before it could be sampled", "status": status}
        hwm_kb = parse_vmhwm(status_text)
        rss_kb = parse_vmrss(status_text)
        mappings = parse_smaps(smaps_text)
        big = largest_mapping(mappings)
        return {
            "status": status,
            "hwm_kb": hwm_kb,
            "rss_kb": rss_kb,
            "largest": big,
            "totals": totals(mappings),
            "mappings": len(mappings),
        }
    finally:
        proc.kill()
        try:
            proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            pass


TABLE_HEADER = (
    "store_mb | file_bytes | rows       | bytes_per_row | peak_rss_mib | "
    "largest_map_mib | largest_map_region | ratio"
)


def _ratio(peak_mib, file_bytes):
    if not file_bytes:
        return "n/a"
    return "%.2fx" % (peak_mib / (file_bytes / (1024.0 * 1024.0)))


def report_row(store_mb, measured):
    """One table row plus the detail block that names the mapping the row's number came from.

    The detail is the evidence: a table row alone cannot be checked, and the region name is what
    separates retained heap from the loader's whole-file read.
    """
    status = measured["status"]
    file_bytes = int(status.get("file_bytes", 0))
    rows = int(status.get("rows", 0))
    peak_mib = (measured["hwm_kb"] or 0) / 1024.0
    big = measured["largest"]
    big_mib = (big["size_kb"] / 1024.0) if big else 0.0
    big_region = big["region"] if big else "-"
    per_row = (file_bytes / rows) if rows else 0
    row = (
        "%-8d | %-10d | %-10d | %-13.1f | %-12.1f | %-15.1f | %-18s | %s"
        % (
            store_mb,
            file_bytes,
            rows,
            per_row,
            peak_mib,
            big_mib,
            big_region,
            _ratio(peak_mib, file_bytes),
        )
    )
    print(row)
    t = measured["totals"]
    print(
        "    detail: mappings=%d  text_bytes=%s  vec_rows=%s  hits=%s"
        % (measured["mappings"], status.get("text_bytes", "?"), status.get("vec_rows", "?"),
           status.get("hits", "?"))
    )
    # PEAK vs SETTLED. The peak is what the box had to survive; the settled RSS is what the live
    # store RETAINS. Equal values mean the bytes are retained; a peak well above the settled value
    # means the loader freed a transient, and only the settled number is "what the store holds".
    rss_mib = (measured.get("rss_kb") or 0) / 1024.0
    print(
        "    settled_rss=%.1f MiB  peak_rss=%.1f MiB  %s"
        % (
            rss_mib,
            peak_mib,
            "RETAINED (peak == settled)"
            if measured.get("rss_kb")
            and abs(peak_mib - rss_mib) < max(1.0, 0.01 * max(1.0, peak_mib))
            else "PEAK ABOVE SETTLED by %.1f MiB (transient freed)" % (peak_mib - rss_mib),
        )
    )
    print(
        "    rss split: heap=%.1f MiB  anon=%.1f MiB  file=%.1f MiB  other=%.1f MiB"
        % (t["heap"] / 1024.0, t["anon"] / 1024.0, t["file"] / 1024.0, t["other"] / 1024.0)
    )
    if big:
        print(
            "    largest mapping: %s  %s  size=%.1f MiB  rss=%.1f MiB  path=%r"
            % (
                big["range"],
                big["perms"],
                big["size_kb"] / 1024.0,
                big["rss_kb"] / 1024.0,
                big["path"] or "<anonymous>",
            )
        )
    return row


def allocator_note():
    """The allocator is part of the measurement: an RSS number from a different allocator is not
    comparable with the prior table, so the values in force are printed with the numbers."""
    return "allocator: LD_PRELOAD=%r MALLOC_CONF=%r GLIBC_TUNABLES=%r" % (
        os.environ.get("LD_PRELOAD"),
        os.environ.get("MALLOC_CONF"),
        os.environ.get("GLIBC_TUNABLES"),
    )


def driver_note(driver):
    try:
        st = os.stat(driver)
        return "driver: %s (%d bytes, mtime %s)" % (
            os.path.abspath(driver),
            st.st_size,
            time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(st.st_mtime)),
        )
    except OSError as exc:
        return "driver: %s (stat failed: %s)" % (driver, exc)


# --------------------------------------------------------------------------- self-test
def self_test():
    """Prove the CLASSIFIER can fire, not merely that it passed once.

    Every assertion below is a shape a real smaps dump produces, and each one fails loudly if the
    parser regresses. A classifier only ever observed to pass is indistinguishable from one that
    returns a constant — which is the whole reason this arm exists.
    """
    ok = True

    def check(name, got, want):
        nonlocal ok
        hit = got == want
        print("self-test %-34s %-28r %s" % (name, want, "ok" if hit else "MISSING (got %r)" % (got,)))
        if not hit:
            ok = False

    # A dump with a small [heap], a huge anonymous block (the whole-file read), a file-backed mapping
    # and the loader's own segments. The anonymous block IS the largest, so the classifier must pick
    # it and must NOT report the file-backed mapping that is physically bigger in RSS.
    smaps = """\
55d3a0000000-55d3a0021000 rw-p 00000000 00:00 0                          [heap]
Size:                132 kB
Rss:                 132 kB
Pss:                 132 kB

7f2c00000000-7f2c20000000 rw-p 00000000 00:00 0
Size:             524288 kB
Rss:              524288 kB
Pss:              524288 kB

7f2c40000000-7f2c40100000 r-xp 00000000 08:01 1234                       /usr/lib/x.so
Size:               1024 kB
Rss:                1024 kB
Pss:                1024 kB

7ffd1a3f0000-7ffd1a3f3000 rw-p 00000000 00:00 0                          [stack]
Size:                 12 kB
Rss:                  12 kB
Pss:                  12 kB

7ffd1a4f0000-7ffd1a4f1000 r--p 00000000 00:00 0                          [vvar]
Size:                  4 kB
Rss:                   4 kB
Pss:                   4 kB
"""
    maps = parse_smaps(smaps)
    check("parsed mappings", len(maps), 5)
    big = largest_mapping(maps)
    check("largest is the anon block", big["region"], "anon")
    check("largest size_kb", big["size_kb"], 524288)
    check("largest range", big["range"], "7f2c00000000-7f2c20000000")
    check("largest rss_kb", big["rss_kb"], 524288)
    t = totals(maps)
    check("heap rss", t["heap"], 132)
    check("anon rss", t["anon"], 524288)
    check("file rss", t["file"], 1024)
    check("other rss ([stack],[vvar])", t["other"], 16)
    check("region of [stack]", classify_region("[stack]"), "[stack]")
    check("region of file path", classify_region("/usr/lib/x.so"), "file:x.so")
    check("region of empty path", classify_region(""), "anon")
    check("region of a named anon segment", classify_region("[anon:ld.so]"), "anon:ld.so")

    # The `[heap]` case on its own: when the heap IS the largest, the answer must say so, or the
    # harness could never report the retained-store shape it exists to distinguish.
    heap_first = """\
55d3a0000000-55d3a0100000 rw-p 00000000 00:00 0                          [heap]
Size:               1024 kB
Rss:                1024 kB
7f2c40000000-7f2c40001000 r-xp 00000000 08:01 1                          /usr/lib/x.so
Size:                  4 kB
Rss:                   4 kB
"""
    check("heap can be the largest", largest_mapping(parse_smaps(heap_first))["region"], "[heap]")

    # A file-backed mapping CAN be the largest (a mapped store, say). The classifier must name it as
    # a file and not silently call every big mapping anonymous.
    file_first = """\
7f2c40000000-7f2c60000000 rw-s 00000000 08:01 1                          /scratch/574/store/chunks.jsonl
Size:             524288 kB
Rss:               16384 kB
55d3a0000000-55d3a0001000 rw-p 00000000 00:00 0                          [heap]
Size:                  4 kB
Rss:                   4 kB
"""
    fbig = largest_mapping(parse_smaps(file_first))
    check("file-backed can be the largest", fbig["region"], "file:chunks.jsonl")
    check("its rss is reported separately", fbig["rss_kb"], 16384)

    # VmHWM must be read from the exact line, and a missing one must read as None rather than 0 —
    # a fabricated zero peak would look like a store that costs nothing.
    status = "Name:\topen_store\nVmPeak:\t  700000 kB\nVmHWM:\t  679936 kB\nVmRSS:\t  600000 kB\n"
    check("VmHWM parsed", parse_vmhwm(status), 679936)
    check("VmHWM absent is None", parse_vmhwm("VmRSS:\t 1 kB\n"), None)
    check("VmHWM is not VmRSS", parse_vmhwm(status), 679936)
    check("VmRSS parsed separately", parse_vmrss(status), 600000)
    check("VmRSS absent is None", parse_vmrss("VmHWM:\t 1 kB\n"), None)

    # The driver's status line, and the fact that unrelated output is ignored.
    line = (
        "%s rows=1100 text_bytes=330000 vec_bytes=0 vec_rows=0 file_bytes=512000000 "
        "queries=4 hits=16 first_id=abc\n" % STATUS_PREFIX
    )
    parsed = parse_status("noise\n" + line)
    check("status rows", parsed["rows"], "1100")
    check("status file_bytes", parsed["file_bytes"], "512000000")
    check("status vec_rows", parsed["vec_rows"], "0")
    check("status absent", parse_status("nothing here\n"), None)

    # Generation must produce the PRODUCTION row shape: no vector, no model, no producer. A dense
    # fixture would not reproduce the baseline this harness is measuring against.
    import json

    tmp = tempfile.mkdtemp(prefix="dynmem-store-rss-selftest-")
    try:
        path = os.path.join(tmp, "prod")
        file_bytes, rows = gen_store(path, 1, text_bytes=300)
        with open(os.path.join(path, "chunks.jsonl"), encoding="utf-8") as fh:
            first = json.loads(fh.readline())
        check("generated row has vec []", first["vec"], [])
        check("generated row omits model", "model" in first, False)
        check("generated row omits producer", "producer" in first, False)
        check("generated row meta keys", sorted(first["meta"]), ["sessionId", "workspace"])
        check("generated text length >= target", len(first["text"]) >= 300, True)
        check("generated rows > 0", rows > 0, True)
        check("generated file near 1 MiB", file_bytes >= 1024 * 1024, True)
        # Distinct words, not a degenerate repeat: a document of one repeated token would make BM25's
        # IDF meaningless and hide a ranking fault behind a plausible hit count.
        check("generated text is varied", len(set(first["text"].split())) > 20, True)
        # Dense arm keeps the model namespace, because `add_chunk` refuses a model-less vector.
        dense = os.path.join(tmp, "dense")
        gen_store(dense, 1, text_bytes=64, vec_dim=4)
        with open(os.path.join(dense, "chunks.jsonl"), encoding="utf-8") as fh:
            drow = json.loads(fh.readline())
        check("dense row vec length", len(drow["vec"]), 4)
        check("dense row names its model", drow["model"], "gte-qwen2-1.5b-instruct")
        # The empty arm exists and is empty, not missing.
        empty = os.path.join(tmp, "empty")
        check("empty arm", gen_store(empty, 0), (0, 0))
        check("empty arm file exists", os.path.exists(os.path.join(empty, "chunks.jsonl")), True)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    print("SELF-TEST " + ("PASS" if ok else "FAIL"))
    return 0 if ok else 3


# --------------------------------------------------------------------------- main
def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--driver", help="the built examples/open_store binary")
    ap.add_argument(
        "--mb",
        help="comma-separated store sizes in MiB (0 = empty store, the baseline arm)",
    )
    ap.add_argument("--store-dir", help="measure one existing store directory")
    ap.add_argument("--gen", help="generate a store here and exit (needs --mb)")
    ap.add_argument("--scratch", help="scratch dir for the sweep (default: a temp dir)")
    ap.add_argument("--text-bytes", type=int, default=300, help="per-row text length (default 300)")
    ap.add_argument("--vec-dim", type=int, default=0, help="0 = production sparse-only rows")
    ap.add_argument("--search", type=int, default=DEFAULT_SEARCH_K, help="queries the driver runs")
    ap.add_argument("--settle", type=int, default=DEFAULT_SETTLE_MS, help="driver settle, ms")
    ap.add_argument("--keep", action="store_true", help="keep generated stores after measuring")
    ap.add_argument("--self-test", action="store_true", help="analyzer + generator checks only")
    args = ap.parse_args()

    if args.self_test:
        return self_test()

    sizes = None
    if args.mb:
        try:
            sizes = [int(v) for v in args.mb.split(",") if v.strip() != ""]
        except ValueError:
            print("harness error: --mb must be comma-separated integers", file=sys.stderr)
            return 3

    # generate-only
    if args.gen and sizes is not None and not args.driver:
        if len(sizes) != 1:
            print("harness error: --gen takes exactly one --mb", file=sys.stderr)
            return 3
        file_bytes, rows = gen_store(args.gen, sizes[0], args.text_bytes, args.vec_dim)
        print(
            "GEN dir=%s mb=%d file_bytes=%d rows=%d text_bytes=%d vec_dim=%d"
            % (args.gen, sizes[0], file_bytes, rows, args.text_bytes, args.vec_dim)
        )
        return 0

    if not args.driver:
        print("harness error: --driver is required (or use --gen / --self-test)", file=sys.stderr)
        return 3
    if not os.access(args.driver, os.X_OK):
        print("harness error: --driver is not executable: %s" % args.driver, file=sys.stderr)
        return 3

    plan = []
    scratch = args.scratch
    temp_scratch = False
    if args.store_dir:
        plan.append((None, args.store_dir))
    elif sizes is not None:
        if not scratch:
            scratch = tempfile.mkdtemp(prefix="dynmem-store-rss-")
            temp_scratch = True
        for mb in sizes:
            plan.append((mb, os.path.join(scratch, "store-%d" % mb)))
    else:
        print("harness error: give --mb or --store-dir", file=sys.stderr)
        return 3

    print(driver_note(args.driver))
    print(allocator_note())
    if args.vec_dim:
        print("NOTE: --vec-dim %d — DENSE rows; production writes vec: []" % args.vec_dim)
    print()
    print(TABLE_HEADER)

    rc = 0
    try:
        for mb, dir_path in plan:
            if mb is not None:
                file_bytes, rows = gen_store(dir_path, mb, args.text_bytes, args.vec_dim)
                print(
                    "  # generated %s: file_bytes=%d rows=%d text_bytes=%d vec_dim=%d"
                    % (dir_path, file_bytes, rows, args.text_bytes, args.vec_dim)
                )
            measured = measure(
                args.driver, dir_path, search_k=args.search, settle_ms=args.settle
            )
            if not measured or "error" in measured:
                detail = (measured or {}).get("stderr", "")
                print(
                    "  !! %s: %s" % (dir_path, (measured or {}).get("error", "no measurement"))
                )
                if detail:
                    print("\n".join("     " + ln for ln in detail.splitlines()))
                rc = 2
                continue
            report_row(mb if mb is not None else -1, measured)
            print()
    finally:
        if temp_scratch and scratch and not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)

    if temp_scratch and args.keep:
        print("kept: %s" % scratch)
    return rc


if __name__ == "__main__":
    sys.exit(main())
