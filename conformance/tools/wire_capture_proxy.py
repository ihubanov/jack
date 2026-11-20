#!/usr/bin/env python3
"""Logging forward-proxy for the Anthropic-Messages wire (clean-room instrument, issue #8).

Sits between the reference and the real local gateway: the reference points ANTHROPIC_BASE_URL at
this proxy, the proxy forwards to the upstream gateway and logs BOTH directions byte-for-byte
(request headers/body, response status/headers, and the raw SSE stream).

Usage:
  python3 wire_capture_proxy.py <listen_port> <upstream_host> <upstream_port> <outdir>
  e.g. python3 wire_capture_proxy.py 8789 <gateway> 9510 "$TMPDIR/wire"
"""
import sys, os, json, tempfile, http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LISTEN = int(sys.argv[1]) if len(sys.argv) > 1 else 8789
UPH = sys.argv[2] if len(sys.argv) > 2 else "<gateway>"
if UPH.startswith("<"):
    sys.exit("error: no upstream host — pass <upstream_host> as argument 2 (the built-in default "
             "was redacted for publication; set the real gateway host explicitly).")
UPP = int(sys.argv[3]) if len(sys.argv) > 3 else 9510
OUT = sys.argv[4] if len(sys.argv) > 4 else os.path.join(tempfile.gettempdir(), "wire")
os.makedirs(OUT, exist_ok=True)
N = [0]

HOP = {"host", "content-length", "connection", "transfer-encoding", "accept-encoding"}


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass

    def _handle(self):
        n = int(self.headers.get("Content-Length", 0)) or 0
        body = self.rfile.read(n) if n else b""
        N[0] += 1
        i = N[0]
        headers = {k: v for k, v in self.headers.items() if k.lower() not in HOP}
        # record the request (redact auth token)
        reqh = dict(headers)
        if "authorization" in {k.lower() for k in reqh}:
            for k in list(reqh):
                if k.lower() == "authorization": reqh[k] = "<redacted>"
        if "x-api-key" in {k.lower() for k in reqh}:
            for k in list(reqh):
                if k.lower() == "x-api-key": reqh[k] = "<redacted>"
        with open(os.path.join(OUT, f"{i:03d}-request.json"), "w") as f:
            json.dump({"method": self.command, "path": self.path, "headers": reqh,
                       "body_len": len(body), "body": body.decode("utf-8", "replace")}, f, indent=2)
        sys.stderr.write(f"[wire] {i:03d} {self.command} {self.path} ({len(body)}B) -> {UPH}:{UPP}\n")

        conn = http.client.HTTPConnection(UPH, UPP, timeout=300)
        conn.request(self.command, self.path, body=body, headers=headers)
        resp = conn.getresponse()
        rh = dict(resp.getheaders())
        # stream the response back while capturing raw bytes
        with open(os.path.join(OUT, f"{i:03d}-response.http"), "wb") as f:
            f.write(f"HTTP/1.1 {resp.status} {resp.reason}\n".encode())
            for k, v in resp.getheaders():
                f.write(f"{k}: {v}\n".encode())
            f.write(b"\n")
        self.send_response(resp.status)
        for k, v in resp.getheaders():
            if k.lower() in ("content-length", "transfer-encoding", "connection"): continue
            self.send_header(k, v)
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        try:
            raw = resp.read()  # full body
        except Exception as e:
            raw = b""
        with open(os.path.join(OUT, f"{i:03d}-response.http"), "ab") as f:
            f.write(raw)
        # write back to client in chunks
        for off in range(0, len(raw), 4096):
            chunk = raw[off:off+4096]
            self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
        self.wfile.write(b"0\r\n\r\n")
        conn.close()

    do_POST = _handle
    do_GET = _handle


if __name__ == "__main__":
    srv = ThreadingHTTPServer(("127.0.0.1", LISTEN), H)
    sys.stderr.write(f"[wire] listening 127.0.0.1:{LISTEN} -> {UPH}:{UPP}, out={OUT}\n")
    srv.serve_forever()
