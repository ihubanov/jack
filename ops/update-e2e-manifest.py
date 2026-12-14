#!/usr/bin/env python3
"""Write a `jack update` manifest carrying an EXPLICIT digest and signature (#299).

The imperative proof of the updater (recorded in
`docs/provenance/core/299-client-update-layout.md`) needs manifest shapes a release writes only by
accident: a wrong sha256, a mangled platform signature, a truncated size. This writes exactly what
it is told, so the bad case is the caller's choice instead of something to reintroduce by hand each
time. The version is pinned to a sentinel no real build carries, so the updater never mistakes it
for already-current.

It serves nothing: point `JACK_UPDATE_URL` at the file, or serve its directory with
`python3 -m http.server 8899`, and the digest/signature inside are what the updater judges. The
platform and URL are fixed to the one the manual run used (`linux-arm64` on 127.0.0.1:8899).

    ops/update-e2e-manifest.py <sha256> <size> <signature> <out-file>
"""
import json
import sys

sha, size, sig, dest = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]
manifest = {
    "version": "v0.2.9999",
    "sha": "dead",
    "platforms": {
        "linux-arm64": {
            "url": "http://127.0.0.1:8899/jack-linux-arm64.tar.gz",
            "sha256": sha,
            "size": size,
            "signature": sig,
        }
    },
}
json.dump(manifest, open(dest, "w"))
