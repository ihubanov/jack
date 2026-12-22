#!/bin/sh
cd /media/data/fun-noSync/.worktrees/jack/775-sender-close || exit 1
gh pr view 795 -R ihubanov/jack-internal --json number,state,labels,baseRefName,title --jq '{n:.number, s:.state, l:[.labels[].name], base:.baseRefName, t:.title}'
echo "=== closing keywords in body (should be none) ==="
gh pr view 795 -R ihubanov/jack-internal --json body --jq .body | grep -inE '^(closes|fixes|resolves) #[0-9]+' || echo NONE
echo "=== head commit ==="
git log --oneline origin/by-jack/775-sender-close -1
