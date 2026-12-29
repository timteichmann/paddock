#!/usr/bin/env python3
# Copyright (C) 2026 Tim Teichmann
# SPDX-License-Identifier: GPL-2.0-or-later
"""Runs the squid.conf that paddock writes in a real Squid, against servers on
this host: no Podman and no network needed, but squid (built with OpenSSL),
openssl and curl. Only addresses, ports and paths in it are changed.

  tests/proxy.py
"""
import http.server, os, re, shutil, socket, ssl, subprocess, sys, tempfile, threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
PADDOCK = os.path.realpath(os.environ.get("PADDOCK", HERE / "../target/release/paddock"))
IP = "127.0.0.254"  # of the proxy; the agent is 127.0.0.2
failed = 0


def check(what, ok, detail=""):
    global failed
    print(f"  {'PASS' if ok else 'FAIL'} {what}")
    if not ok:
        failed += 1
        print(f"       {str(detail)[-800:]}")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Answer(http.server.BaseHTTPRequestHandler):
    """Tells which name the TLS connection asked for."""

    def do_GET(self):
        body = f"reached {getattr(self.connection, 'asked', 'plain')}\n".encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def serve(cert=None):
    s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Answer)
    s.handle_error = lambda *_: None
    if cert:
        c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        c.load_cert_chain(cert)
        c.sni_callback = lambda sock, name, _: setattr(sock, "asked", name)
        s.socket = c.wrap_socket(s.socket, server_side=True, do_handshake_on_connect=False)
    threading.Thread(target=s.serve_forever, daemon=True).start()
    return s.server_address[1]


def source(name):
    """A script in src/proxy.rs."""
    text = (HERE / "../src/proxy.rs").read_text()
    raw = re.search(rf'const {name}: &str = r#"(.*?)"#;', text, re.S)
    return raw[1] if raw else re.search(rf'const {name}: &str = "(.*?)";', text, re.S)[1].replace("\\\n", "")


class Squid:
    def __init__(self, r, name, https, plain, extra=None):
        """The proxy of an instance that paddock creates."""
        d = r / name
        stub, cfg = d / "stub", d / "home/.config/paddock"
        for p in ("bin", "home", "stub/img", "home/.config/paddock"):
            (d / p).mkdir(parents=True)
        (stub / ".paddock-stub").touch()
        (d / "bin/podman").symlink_to(HERE / "podman-stub")
        for i in ("claude:1.0.0", "proxy:latest"):
            (stub / f"img/localhost%paddock-{i}").write_text("built=1\n")
        (cfg / "images").write_text("claude=1.0.0\n")
        if extra:
            (cfg / "squid-extra.conf").write_text(extra)
        env = {"HOME": str(d / "home"), "STUB": str(stub), "LC_ALL": "C.UTF-8", "PATH": f"{d}/bin:{os.environ['PATH']}",
               "PADDOCK_DATA_DIR": str(HERE.parent / "share")}
        subprocess.run([PADDOCK, "create", "claude", "a", str(d / "ws"), "--domains", "ok.test,ok2.test,.wild.test,private.test"],
                       env=env, check=True, capture_output=True)
        self.dir = cfg / "instances/a/proxy"
        pem = subprocess.run(["sh", "-c", source("MAKE_CERT").replace("/tmp/", f"{d}/")], capture_output=True, check=True).stdout
        (self.dir / "tls.pem").write_bytes(pem)
        self.port, inner = free_port(), free_port()
        self.log, self.cache_log = d / "access", d / "cache"
        conf = (self.dir / "squid.conf").read_text()
        for old, new in [
            ("10.89.1.254", IP), ("10.89.1.0/24", "127.0.0.0/24"), ("3128", str(self.port)), ("3129", str(inner)),
            ("/etc/paddock", str(self.dir)), ("stdio:/dev/stdout", f"stdio:{self.log}"), ("/dev/stderr", str(self.cache_log)),
            ("/tmp/squid.pid", f"{d}/pid"), ("port_https port 443", f"port_https port 443 {https}"),
            ("port_http port 80", f"port_http port 80 {plain}"), (" 127.0.0.0/8 ", " "),
            ("icp_port 0", f"icp_port 0\nhosts_file {r}/hosts"),
        ]:
            assert old in conf, old
            conf = conf.replace(old, new)
        (self.dir / "squid.conf").write_text(conf)
        self.process = subprocess.Popen(["squid", "-N", "-f", self.dir / "squid.conf"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def probe(self):
        return subprocess.run(["bash", "-c", source("PROBE"), "_", IP, str(self.port)]).returncode == 0

    def get(self, url, *args, via=None):
        """What curl shows, the answer to CONNECT and curl's exit status. `via`
        is the host that CONNECT names instead of the one in the URL."""
        host, port = re.search(r"//([^/:]+):(\d+)", url).groups()
        if via:
            args = ["--connect-to", f"{host}:{port}:{via}:{port}", *args]
        p = subprocess.run(["curl", "-sk", "-m", "10", "--noproxy", "", "--interface", "127.0.0.2", "-x", f"http://{IP}:{self.port}",
                            "-w", " %{http_connect} %{http_code}", *args, url], capture_output=True, text=True)
        text, connect, code = p.stdout.rsplit(" ", 2)
        return text.strip(), int(connect), int(code), p.returncode

    def requests(self):
        return [l.split()[2:] for l in self.log.read_text().splitlines()]


def main(r):
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-subj", "/CN=x",
                    "-days", "2", "-keyout", r / "key", "-out", r / "cert"], check=True, capture_output=True)
    (r / "server.pem").write_text((r / "key").read_text() + (r / "cert").read_text())
    (r / "hosts").write_text("127.0.0.1 ok.test ok2.test www.wild.test evil.test\n10.1.2.3 private.test\n")
    https, plain = serve(r / "server.pem"), serve()
    # As a company's proxy, which lets everything through.
    corp = free_port()
    (r / "corp.conf").write_text(f"""http_port 127.0.0.1:{corp}
icp_port 0
pid_filename {r}/corp.pid
hosts_file {r}/hosts
cache deny all
cache_log {r}/corp.cache
access_log stdio:{r}/corp.access
shutdown_lifetime 0 seconds
http_access allow all
""")
    corp_squid = subprocess.Popen(["squid", "-N", "-f", r / "corp.conf"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    squids = {
        "": Squid(r, "direct", https, plain),
        "with a cache_peer: ": Squid(r, "peer", https, plain, f"cache_peer 127.0.0.1 parent {corp} 0 no-query default name=corp\nnever_direct allow all\n"),
    }
    try:
        for how, s in squids.items():
            url = lambda host, port=https: f"https://{host}:{port}/"
            check(f"{how}the probe gets through", s.probe(), s.cache_log.read_text())
            g = s.get(url("ok.test"))
            check(f"{how}the first tunnel works", g == ("reached ok.test", 200, 200, 0), g)
            check(f"{how}... and is logged once, without the probe", s.requests() == [["127.0.0.2", "CONNECT", "ok.test", str(https), "TCP_TUNNEL", "200"]], s.requests())
            g = s.get(url("www.wild.test"))
            check(f"{how}a subdomain works", g[0] == "reached www.wild.test", g)
            g = s.get(url("ok2.test"), via="ok.test")
            check(f"{how}another allowed name works", g[0] == "reached ok2.test", g)
            g = s.get(url("ok.test"), "--tls-max", "1.2")
            check(f"{how}TLS 1.2 works", g[0] == "reached ok.test", g)
            g = s.get(url("evil.test"))
            check(f"{how}a denied host gets 403", g[1:] == (403, 0, 7) or g[1] == 403, g)
            g = s.get(url("evil.test"), via="ok.test")
            check(f"{how}a denied name in an allowed tunnel is not reached", "reached" not in g[0] and g[3] != 0, g)
            denied = ["CONNECT", "evil.test", str(https), "TCP_DENIED", "403"]
            check(f"{how}... and is logged as denied", [l[1:] for l in s.requests()].count(denied) == 2, s.requests())
            for host, port, what in ("private.test", https, "a private address"), ("ok.test", plain + 1, "another port"), ("127.0.0.1", 3129, "an address"):
                g = s.get(url(host, port))
                check(f"{how}{what} gets 403", g[1] == 403, g)
            g = s.get(f"http://ok.test:{plain}/")
            check(f"{how}plain HTTP works", g[0] == "reached plain", g)
            g = s.get(f"http://evil.test:{plain}/")
            check(f"{how}... and is denied for another host", g[2] == 403, g)
            with socket.create_connection((IP, s.port), source_address=("127.0.0.2", 0)) as c:
                c.settimeout(5)
                c.sendall(f"CONNECT ok.test:{plain} HTTP/1.1\r\n\r\n".encode())
                check(f"{how}no tunnel to port 80", b" 403 " in c.recv(100))
            with socket.create_connection((IP, s.port), source_address=("127.0.0.2", 0)) as c:
                c.settimeout(3)
                c.sendall(f"CONNECT ok.test:{https} HTTP/1.1\r\n\r\n".encode())
                c.recv(100)
                c.sendall(b"GET / HTTP/1.0\r\n\r\n")
                try:
                    got = c.recv(1000)
                except (TimeoutError, ConnectionError):
                    got = b""
                check(f"{how}a tunnel without TLS reaches nothing", b"reached" not in got, got)
            # As after `domains add`.
            allow = s.dir / "allowlist.txt"
            allow.write_text(allow.read_text() + "evil.test\n")
            subprocess.run(["squid", "-k", "reconfigure", "-f", s.dir / "squid.conf"], check=True, capture_output=True)
            time.sleep(0.3)
            check(f"{how}the probe gets through after a reload", s.probe(), s.cache_log.read_text())
            g = s.get(url("evil.test"), via="ok.test")
            check(f"{how}... and a name that is allowed now is reached", g[0] == "reached evil.test", g)
        corp_log = (r / "corp.access").read_text()
        check("the cache_peer is used", "ok.test" in corp_log, corp_log)
    finally:
        for p in [corp_squid, *(s.process for s in squids.values())]:
            p.terminate()
        for p in [corp_squid, *(s.process for s in squids.values())]:
            p.wait(20)


if missing := [c for c in ("squid", "openssl", "curl") if not shutil.which(c)]:
    print(f"  SKIP: {' '.join(missing)} not installed")
    sys.exit(0)
with tempfile.TemporaryDirectory() as tmp:
    main(Path(tmp).resolve())
print(f"\n{failed} failed")
sys.exit(failed > 0)
