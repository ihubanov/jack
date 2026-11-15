#!/usr/bin/env bash
# #574 measurement — how many bytes does the dynmem store hold per byte on disk?
#
#   ops/dynmem-store-rss.sh --driver <release>/examples/open_store --mb 0,128,512
#   ops/dynmem-store-rss.sh --driver …/open_store --store-dir /scratch/574/store-512
#   ops/dynmem-store-rss.sh --gen /scratch/574/store-512 --mb 512 [--text-bytes 300]
#   ops/dynmem-store-rss.sh --self-test
#
# Opens a store through the REAL API (`jack_dynmem::open_vector_store`, the same loader a session
# uses), runs real queries, then samples the live process: PEAK RSS from `/proc/<pid>/status`
# `VmHWM` and THE LARGEST SINGLE MAPPING with its address range, size, RSS and pathname from
# `/proc/<pid>/smaps`. The region name is the point — `[heap]`/anonymous is retained store or the
# loader's whole-file read; `file:` is page cache that does not count.
#
# Rows are generated in the PRODUCTION shape: `{id, text, vec: [], meta}`. The write seam writes
# `vec: Vec::new(), model: None, producer: None`, and serde omits the two `None` options, so a
# production line has no vector and no model at all. Dense vectors are a fixture
# (`--vec-dim N`), and a store filled with them is not the store Jack writes.
#
# ALWAYS REPORT THE ALLOCATOR. An RSS number from a different allocator is not comparable with the
# prior table, so the script prints `LD_PRELOAD` / `MALLOC_CONF` / `GLIBC_TUNABLES` above its rows.
# The prior #564 soaks ran under jemalloc + profshim:
#   LD_PRELOAD="/tmp/jemsrc/jemalloc-5.3.0/lib/libjemalloc.so.2 $OUT/libprofshim.so"
#   MALLOC_CONF="prof:true,prof_active:true,prof_final:true,lg_prof_sample:19,prof_prefix:…"
# Do NOT infer the allocator from what happens to be exported: read the printed line.
#
# Partition this must run on: the Jetson, never a laptop. The 512 MB arm pushes seconds of multi-GB
# RSS and the operator's live sessions share this box. `--scratch` on the Jetson's big disk
# (`/home/sniffski/Documents/…`, 283 GB free) — `/` has ~2 GB and `/tmp` is on it.
#
# Named WITHOUT "gate" on purpose: this is a measurement harness, not a gate. The gate-wiring
# meta-gate keys on `ops/*gate*`, and it correctly demands that every such script be named in
# `.gitlab-ci.yml` or declared manual-only — a multi-GB RSS sweep cannot run on shared CI.
#
# The logic lives in dynmem-store-rss.py (python3, stdlib only). Exit: 0 measured · 2 no samples ·
# 3 harness error.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
exec python3 "$HERE/dynmem-store-rss.py" "$@"
