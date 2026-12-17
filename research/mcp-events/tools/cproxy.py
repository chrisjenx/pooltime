#!/usr/bin/env python3
"""HTTP CONNECT proxy that logs target hosts (no decryption). $CP_PORT, $CP_LOG."""
import os, socket, threading, time, json
PORT = int(os.environ.get("CP_PORT", "3472")); LOG = os.environ.get("CP_LOG", "cproxy.log")
def log(o):
    o["t"] = time.time()
    with open(LOG, "a") as f: f.write(json.dumps(o) + "\n")
def pipe(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d: break
            b.sendall(d)
    except Exception: pass
    finally:
        for s in (a, b):
            try: s.shutdown(socket.SHUT_RDWR)
            except Exception: pass
def handle(c):
    buf = b""
    while b"\r\n\r\n" not in buf:
        d = c.recv(4096)
        if not d: return
        buf += d
    line = buf.split(b"\r\n")[0].decode()
    parts = line.split()
    if parts[0] != "CONNECT":
        log({"plain": line}); c.close(); return
    host, port = parts[1].rsplit(":", 1)
    log({"connect": parts[1]})
    try: u = socket.create_connection((host, int(port)), timeout=30)
    except Exception as e:
        c.sendall(b"HTTP/1.1 502 Bad Gateway\r\n\r\n"); c.close(); return
    u.settimeout(None)
    c.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
    threading.Thread(target=pipe, args=(c, u), daemon=True).start()
    pipe(u, c)
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", PORT)); s.listen(64)
while True:
    c, _ = s.accept(); threading.Thread(target=handle, args=(c,), daemon=True).start()
