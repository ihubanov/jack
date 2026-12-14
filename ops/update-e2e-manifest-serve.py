#!/usr/bin/env python3
"""Write a GOOD manifest for a version into the served directory (#299).

The happy half of the manual proof: everything the updater checks is genuine — the digest matches
the tarball and the signature is the real one — so the flip succeeds and the cases that mutate the
file afterwards start from a known-good manifest rather than an unverified one.

The signature is read back from `/tmp/sig.json`, which is where the manual Jetson run left the
tarball's own signature; write it there first. The platform and URL are fixed to the one that run
used (`linux-arm64` on 127.0.0.1:8899), and the file lands as `jack-update.json` in the served
directory for `python3 -m http.server 8899` to hand out.

    ops/update-e2e-manifest-serve.py <version> <sha256> <size> <serve-dir>
"""
import json
import sys

version, sha, size, serve_dir = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
manifest = {
    "version": version,
    "sha": "d",
    "platforms": {
        "linux-arm64": {
            "url": "http://127.0.0.1:8899/jack-linux-arm64.tar.gz",
            "sha256": sha,
            "size": size,
            "signature": open("/tmp/sig.json").read().rstrip("\n"),
        }
    },
}
json.dump(manifest, open(serve_dir + "/jack-update.json", "w"))
