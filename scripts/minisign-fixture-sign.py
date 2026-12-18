#!/usr/bin/env python3
"""minisign-format signer for the committed TEST fixture key (never a release key).

`scripts/install-smoke-bootstrap.sh` needs a SIGNED artifact to drive the real `bootstrap.sh`
through the network path (#387), and CI has no release secret — so it signs with the same
test-only fixture keypair the Rust updater tests use, and runs a throwaway copy of the script
whose `RELEASE_PUBKEY` literal is swapped to the matching fixture pubkey. The shipped script's
literal is never touched.

Signs pre-hashed (`ED`): BLAKE2b-512 over the file, then Ed25519 — the same shape the release
workflow produces (`minisign -Sm`) and the updater's `allow_legacy = false` insists on.
Stdlib only, no `minisign` binary required.

Usage: minisign-fixture-sign.py <secret.key> <artifact> <out.minisig>
"""
import base64
import hashlib
import sys

P = 2 ** 255 - 19
L = 2 ** 252 + 27742317777372353535851937790883648493
D = (-121665 * pow(121666, P - 2, P)) % P
I = pow(2, (P - 1) // 4, P)
BY = (4 * pow(5, P - 2, P)) % P


def _xrecover(y):
    xx = (y * y - 1) * pow(D * y * y + 1, P - 2, P) % P
    x = pow(xx, (P + 3) // 8, P)
    if (x * x - xx) % P != 0:
        x = (x * I) % P
    if x % 2 != 0:
        x = P - x
    return x


BX = _xrecover(BY) % P
B = (BX, BY % P)


def _add(p1, p2):
    x1, y1 = p1
    x2, y2 = p2
    den = (D * x1 * x2 * y1 * y2) % P
    return ((x1 * y2 + x2 * y1) * pow(1 + den, P - 2, P) % P,
            (y1 * y2 + x1 * x2) * pow(1 - den, P - 2, P) % P)


def _mul(pt, e):
    q = (0, 1)
    while e:
        if e & 1:
            q = _add(q, pt)
        pt = _add(pt, pt)
        e >>= 1
    return q


def _encode(pt):
    x, y = pt
    b = bytearray(y.to_bytes(32, "little"))
    if x & 1:
        b[31] |= 0x80
    return bytes(b)


def _clamp(h):
    a = bytearray(h[:32])
    a[0] &= 248
    a[31] &= 63
    a[31] |= 64
    return int.from_bytes(a, "little")


def main():
    key_path, art, out = sys.argv[1], sys.argv[2], sys.argv[3]
    lines = [ln.strip() for ln in open(key_path).read().splitlines() if ln.strip()]
    if len(lines) < 2 or not lines[0].startswith("untrusted comment:"):
        raise SystemExit("not a minisign secret key file")
    blob = base64.b64decode(lines[1])
    keynum = blob[54:]
    keyid = keynum[0:8]
    seed = keynum[8:40]
    pub = keynum[40:72]

    h = hashlib.sha512(seed).digest()
    a = _clamp(h)
    prefix = h[32:]
    A = _encode(_mul(B, a))
    if A != pub:
        raise SystemExit("the secret key's derived pubkey does not match its stored pubkey")

    with open(art, "rb") as fh:
        msg = hashlib.blake2b(fh.read(), digest_size=64).digest()

    # RFC 8032: the nonce is the reduced full hash, NOT a clamped scalar (clamping is only for
    # the secret scalar `a`). Clamping here produces a signature that looks well-formed and fails
    # verification — the mistake this comment exists to prevent.
    r = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % L
    R = _encode(_mul(B, r))
    k = int.from_bytes(hashlib.sha512(R + A + msg).digest(), "little") % L
    s = (r + k * a) % L
    sig = b"ED" + keyid + R + s.to_bytes(32, "little")
    if len(sig) != 74:
        raise SystemExit("internal: signature is %d bytes, expected 74" % len(sig))

    # minisign's global signature covers the RAW trusted-comment text (no "trusted comment: "
    # prefix) appended to the 64-byte device signature — the rule recovered byte-for-byte from
    # the committed fixture (`crates/jack-cli/tests/fixtures/update/hello.txt.minisig`). Tier-1
    # `minisign -V` verifies this line, so getting the prefix wrong yields a .minisig that Tier 2
    # accepts and Tier 1 rejects.
    comment = "jack smoke fixture"
    gmsg = sig[10:] + comment.encode()
    gr = int.from_bytes(hashlib.sha512(prefix + gmsg).digest(), "little") % L
    gR = _encode(_mul(B, gr))
    gk = int.from_bytes(hashlib.sha512(gR + A + gmsg).digest(), "little") % L
    gs = (gr + gk * a) % L
    gsig = gR + gs.to_bytes(32, "little")
    if len(gsig) != 64:
        raise SystemExit("internal: global signature is %d bytes, expected 64" % len(gsig))

    with open(out, "w") as fh:
        fh.write("untrusted comment: signature from jack update fixture key\n")
        fh.write(base64.b64encode(sig).decode() + "\n")
        fh.write("trusted comment: %s\n" % comment)
        fh.write(base64.b64encode(gsig).decode() + "\n")


main()
