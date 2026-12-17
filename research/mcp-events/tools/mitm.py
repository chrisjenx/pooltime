#!/usr/bin/env python3
"""Research-only HTTPS proxy. CONNECT to api.anthropic.com is TLS-terminated with a local CA's leaf
cert; inference paths (/v1/messages*) go to the pool ($MITM_POOL, Authorization replaced with
$MITM_POOL_TOK). Everything else passes through to the real api.anthropic.com unchanged (bodies are
NOT logged; only method, path, status). Other hosts are blind-tunnelled.
Env: MITM_PORT, MITM_LOG, MITM_CERT, MITM_KEY, MITM_POOL (http://127.0.0.1:3460), MITM_POOL_TOK,
MITM_REROUTE=1 to reroute inference (0 = pure passthrough)."""
import http.client, json, os, socket, ssl, threading, time, urllib.parse
PORT = int(os.environ.get("MITM_PORT", "3473")); LOG = os.environ["MITM_LOG"]
POOL = urllib.parse.urlparse(os.environ.get("MITM_POOL", "http://127.0.0.1:3460"))
TOK = os.environ.get("MITM_POOL_TOK", ""); REROUTE = os.environ.get("MITM_REROUTE", "1") == "1"
HOST = "api.anthropic.com"
sctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); sctx.load_cert_chain(os.environ["MITM_CERT"], os.environ["MITM_KEY"])
sctx.set_alpn_protocols(["http/1.1"])
cctx = ssl.create_default_context()
lock = threading.Lock()
def log(o):
    o["t"] = time.time()
    with lock, open(LOG, "a") as f: f.write(json.dumps(o) + "\n")
def pipe(a, b):
    try:
        while (d := a.recv(65536)): b.sendall(d)
    except Exception: pass
    finally:
        for s in (a, b):
            try: s.shutdown(socket.SHUT_RDWR)
            except Exception: pass
def read_head(f):
    line = f.readline()
    if not line: return None
    hs = []
    while (h := f.readline()) not in (b"\r\n", b"\n", b""): hs.append(h.decode("latin1").rstrip("\r\n"))
    return line.decode("latin1").rstrip("\r\n"), [tuple(x.split(":", 1)) for x in hs]
def read_body(f, hdrs):
    d = {k.strip().lower(): v.strip() for k, v in hdrs}
    if "content-length" in d: return f.read(int(d["content-length"]))
    if d.get("transfer-encoding", "").lower() == "chunked":
        out = b""
        while True:
            n = int(f.readline().split(b";")[0], 16)
            if n == 0: f.readline(); return out
            out += f.read(n); f.readline()
    return b""
def serve_tls(c):
    t = sctx.wrap_socket(c, server_side=True); f = t.makefile("rb")
    while True:
        h = read_head(f)
        if not h: break
        (reqline, hdrs) = h; m, path, _ = reqline.split(" ", 2); body = read_body(f, hdrs)
        fwd = [(k.strip(), v.strip()) for k, v in hdrs if k.strip().lower() not in ("host", "connection", "content-length", "transfer-encoding", "proxy-connection", "accept-encoding")]
        infer = path.startswith("/v1/messages") and REROUTE
        t0 = time.time()
        if infer:
            fwd = [(k, v) for k, v in fwd if k.lower() not in ("authorization", "x-api-key")] + [("Authorization", "Bearer " + TOK)]
            up = http.client.HTTPConnection(POOL.hostname, POOL.port, timeout=900)
        else:
            up = http.client.HTTPSConnection(HOST, 443, context=cctx, timeout=900)
        up.putrequest(m, path, skip_host=True, skip_accept_encoding=True); up.putheader("Host", HOST if not infer else f"{POOL.hostname}:{POOL.port}")
        for k, v in fwd: up.putheader(k, v)
        up.putheader("Content-Length", str(len(body))); up.endheaders(body)
        r = up.getresponse()
        out = [f"HTTP/1.1 {r.status} {r.reason}\r\n"]
        for k, v in r.getheaders():
            if k.lower() in ("transfer-encoding", "connection", "content-length"): continue
            out.append(f"{k}: {v}\r\n")
        out.append("Transfer-Encoding: chunked\r\n\r\n"); t.sendall("".join(out).encode("latin1"))
        while (ch := r.read1(65536)): t.sendall(b"%x\r\n" % len(ch) + ch + b"\r\n")
        t.sendall(b"0\r\n\r\n")
        log({"m": m, "path": path.split("?")[0], "status": r.status, "to": "pool" if infer else "anthropic", "ms": int((time.time() - t0) * 1000)})
    t.close()
def handle(c):
    buf = b""
    while b"\r\n\r\n" not in buf:
        d = c.recv(4096)
        if not d: return
        buf += d
    parts = buf.split(b"\r\n")[0].decode().split()
    if parts[0] != "CONNECT": log({"plain": parts[:2]}); c.close(); return
    host, port = parts[1].rsplit(":", 1)
    c.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
    if host == HOST:
        log({"intercept": parts[1]})
        try: serve_tls(c)
        except Exception as e: log({"err": repr(e)[:200]})
        return
    log({"tunnel": parts[1]})
    try: u = socket.create_connection((host, int(port)), timeout=30)
    except Exception: c.close(); return
    u.settimeout(None); threading.Thread(target=pipe, args=(c, u), daemon=True).start(); pipe(u, c)
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(("127.0.0.1", PORT)); s.listen(64)
while True:
    c, _ = s.accept(); threading.Thread(target=handle, args=(c,), daemon=True).start()
