#!/usr/bin/env python3
"""Logging reverse proxy: listen on $RP_PORT, forward to $RP_UPSTREAM (http://host:port).
Logs method, path, status and (for non-inference paths) bodies to $RP_LOG. Auth headers redacted.
Optional $RP_OVERRIDES: JSON file {"GET /path": {"status":200,"body":{...}}} answered locally."""
import http.client, http.server, json, os, sys, time, urllib.parse, socketserver

PORT = int(os.environ.get("RP_PORT", "3471"))
UP = urllib.parse.urlparse(os.environ.get("RP_UPSTREAM", "http://127.0.0.1:3460"))
LOG = os.environ.get("RP_LOG", "rproxy.log")
OVR = os.environ.get("RP_OVERRIDES")
SECRET_H = {"authorization", "x-api-key", "cookie", "proxy-authorization"}

def log(obj):
    obj["t"] = time.time()
    with open(LOG, "a") as f:
        f.write(json.dumps(obj) + "\n")

def red_headers(h):
    return {k: ("<redacted>" if k.lower() in SECRET_H else v) for k, v in h.items()}

class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def _do(self):
        n = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(n) if n else b""
        path = self.path
        infer = path.startswith("/v1/messages")
        entry = {"m": self.command, "path": path, "req_h": red_headers(self.headers)}
        if not infer and body:
            entry["req_body"] = body[:4000].decode("utf-8", "replace")
        if infer and body:
            try:
                j = json.loads(body)
                entry["model"] = j.get("model"); entry["tools"] = [t.get("name") for t in j.get("tools", [])]
                entry["betas_hdr"] = self.headers.get("anthropic-beta")
            except Exception: pass
        ovr = json.load(open(OVR)) if OVR and os.path.exists(OVR) else {}
        key = f"{self.command} {path.split('?')[0]}"
        if key in ovr:
            o = ovr[key]; data = json.dumps(o.get("body", {})).encode()
            self.send_response(o.get("status", 200)); self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(data))); self.end_headers(); self.wfile.write(data)
            entry.update(status=o.get("status", 200), overridden=True); log(entry); return
        conn = http.client.HTTPConnection(UP.hostname, UP.port, timeout=600)
        hdrs = {k: v for k, v in self.headers.items() if k.lower() not in ("host", "connection", "accept-encoding")}
        conn.request(self.command, path, body=body or None, headers=hdrs)
        r = conn.getresponse()
        entry["status"] = r.status
        entry["resp_h"] = dict(r.getheaders())
        self.send_response(r.status)
        for k, v in r.getheaders():
            if k.lower() in ("transfer-encoding", "connection", "content-length"): continue
            self.send_header(k, v)
        self.send_header("transfer-encoding", "chunked"); self.end_headers()
        captured = b""
        while True:
            chunk = r.read1(65536)
            if not chunk: break
            if not infer and len(captured) < 8000: captured += chunk
            self.wfile.write(b"%x\r\n" % len(chunk) + chunk + b"\r\n"); self.wfile.flush()
        self.wfile.write(b"0\r\n\r\n"); self.wfile.flush()
        if not infer: entry["resp_body"] = captured[:8000].decode("utf-8", "replace")
        log(entry)
    do_GET = do_POST = do_PUT = do_DELETE = do_PATCH = do_HEAD = _do

class S(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True

S(("127.0.0.1", PORT), H).serve_forever()
