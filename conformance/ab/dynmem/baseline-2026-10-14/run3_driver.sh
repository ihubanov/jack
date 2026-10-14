#!/bin/bash
# Run3: does the REAL Hunch library (same main model, calibrated yes/no off logprobs) select memories more
# accurately than raw cosine top-k at high noise? topk vs hunch, noise 500 & 1000, seeds 1,2,3, same code version.
set -u
cd /media/data/fun-noSync/tools/claude-local
D=scratchpad/dynmem-harness
R=$D/ctxmem_results
PY=python3

echo "===== RUN3 TOPK (raw cosine top-k, baseline) ====="
$PY $D/run_ctx_vs_mem.py --seeds 1,2,3 --noise 500,1000 --recall-mode topk \
    --trace $R/run3_topk_trace.jsonl 2>$R/run3_topk.err | tee $R/run3_topk.log
echo "TOPK_EXIT=${PIPESTATUS[0]}"

echo "===== RUN3 HUNCH (real hunch-public library, same main model, deliberate) ====="
$PY $D/run_ctx_vs_mem.py --seeds 1,2,3 --noise 500,1000 --recall-mode hunch --cand-n 20 --hunch-threshold 0.5 \
    --trace $R/run3_hunch_trace.jsonl 2>$R/run3_hunch.err | tee $R/run3_hunch.log
echo "HUNCH_EXIT=${PIPESTATUS[0]}"

echo "===== RUN3 DONE ====="
