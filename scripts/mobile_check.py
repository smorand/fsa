#!/usr/bin/env python3
"""SPEC-0134 FR-8: no horizontal page scroll on any screen at 360, 390 and 768 px.

Starts a throwaway server (temp directory, release or debug binary from target/), runs
the setup form, seeds a project with a long named file, then loads each screen in
headless Chrome through a local proxy. The proxy adds the session cookie and appends a
script that clicks every tab, measures scrollWidth against innerWidth and writes the
verdict into document.title, which `--dump-dom` prints. The proxy is the only place a
script is injected: the product itself serves no inline script.

Exit 0 when nothing overflows (or Chrome is missing: "skipped: Chrome not found"), 1 otherwise.
Opt in: `make test-mobile`. Not part of `make check`.
"""
import http.client
import http.cookiejar
import http.server
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
WIDTHS = (360, 390, 768)
HEIGHT = 900
MOUNT = "mobile"
# `--live-assets`: serve css and js from the source tree, to iterate without rebuilding the
# binary (which embeds them). The final run, and `make test-mobile`, never use it.
LIVE_ASSETS = "--live-assets" in sys.argv
LONG_NAME = "a-very-long-file-name-that-never-fits-a-phone-screen-" + "x" * 60 + ".md"

# (label, path). "anon" screens are loaded without the session cookie.
SCREENS = [
    ("home", "/app/home"),
    ("project", f"/app/projects/{MOUNT}"),
    ("models", "/app/models"),
    ("converters", "/app/converters"),
    ("settings", "/app/settings"),
    ("drive", "/app/drive"),
    ("sharepoint", "/app/sharepoint"),
    ("users", "/app/users"),
    ("deleted-projects", "/app/deleted-projects"),
    ("change-logs", "/app/change-logs"),
    ("tokens", "/app/tokens"),
    ("access-tokens", "/app/access-tokens"),
    ("account", "/app/account"),
    ("trash", "/app/trash"),
    ("file-metadata", f"/app/file-metadata?mount_id={MOUNT}&path=/{LONG_NAME}"),
]
ANON = [("login", "/login")]
SETUP = [("setup", "/setup")]

# Chrome headless never goes under about 500 px of window width, so a page is measured
# inside an iframe of the exact width: its own viewport, its own media queries. The host
# page (served by the proxy, test only) clicks every tab and every modal opener of the
# framed page, measures scrollWidth against innerWidth and writes the verdict in its title.
HOST = """<!doctype html><html><head><meta charset="utf-8"><title>pending</title>
<style>body{margin:0}iframe{border:0;display:block;height:__H__px;width:__W__px}</style></head>
<body><iframe id="f" src="__SRC__"></iframe>
<script>
(function () {
  var f = document.getElementById("f");
  function widest(d, w, any) {
    var worst = "", over = 0, all = d.body.getElementsByTagName("*");
    for (var i = 0; i < all.length; i++) {
      var r = all[i].getBoundingClientRect();
      if (!r.width || r.right <= w + 1 || r.right - w <= over) continue;
      if (f.contentWindow.getComputedStyle(all[i]).position === "fixed") continue;
      var scroll = false;
      for (var p = all[i].parentElement; p && p !== d.body; p = p.parentElement) {
        var o = f.contentWindow.getComputedStyle(p).overflowX;
        if (o === "auto" || o === "scroll" || o === "hidden") { scroll = true; break; }
      }
      if (!scroll || any) { over = r.right - w; worst = all[i].tagName.toLowerCase() + "." + String(all[i].className).split(" ")[0] + "#" + all[i].id; }
    }
    return worst || (any ? "" : "(inside a clipped box) " + widest(d, w, true));
  }
  function run() {
    var win = f.contentWindow, d = f.contentDocument, bad = [];
    function measure(tag) {
      var de = d.documentElement;
      if (de.scrollWidth > win.innerWidth) bad.push(tag + " " + de.scrollWidth + ">" + win.innerWidth + " " + widest(d, win.innerWidth));
    }
    measure("page");
    var tabs = d.querySelectorAll("[data-tab]");
    for (var i = 0; i < tabs.length; i++) { tabs[i].click(); measure("tab:" + tabs[i].getAttribute("data-tab")); }
    var op = d.querySelectorAll("[data-modal-open],[data-open-modal],[data-open]");
    for (var j = 0; j < op.length; j++) {
      op[j].click(); measure("open:" + j);
      var ov = d.querySelectorAll(".overlay.open");
      for (var k = 0; k < ov.length; k++) ov[k].classList.remove("open");
    }
    // Explorer on a phone: the action sheet, then the bulk bar over a ticked list.
    var more = d.querySelector("[data-more]");
    if (more) {
      more.click();
      measure("sheet");
      var sh = d.querySelector(".sheet");
      if (win.innerWidth <= 600 && !sh) bad.push("sheet missing");
      if (sh) { var sr = sh.getBoundingClientRect(); if (sr.height > win.innerHeight) bad.push("sheet taller than the screen"); sh.parentNode.remove(); }
      var all = d.getElementById("exp-select-all");
      if (all) { all.click(); measure("bulk"); all.click(); }
    }
    var menus = d.querySelectorAll(".dd");
    for (var m = 0; m < menus.length; m++) {
      menus[m].classList.add("open");
      var mn = menus[m].querySelector(".menu");
      if (mn) {
        var mr = mn.getBoundingClientRect();
        if (mr.right > win.innerWidth || mr.left < 0) bad.push("menu:" + m + " " + Math.round(mr.left) + ".." + Math.round(mr.right));
      }
      menus[m].classList.remove("open");
    }
    document.title = (bad.length ? "OVERFLOW " + bad.join(" | ") : "OK") + " iw=" + win.innerWidth;
  }
  f.addEventListener("load", function () { setTimeout(function () {
    var q = new URLSearchParams(location.search).get("click");
    if (q) { var el = f.contentDocument.querySelector(q); if (el) el.click(); }
    setTimeout(new URLSearchParams(location.search).has("noprobe") ? function () {} : run, 500);
  }, 2500); });
})();
</script></body></html>"""


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def find_binary():
    cands = [os.path.join(ROOT, "target", p, "fsa") for p in ("release", "debug")]
    cands = [c for c in cands if os.path.exists(c)]
    if not cands:
        sys.exit("error: no binary under target/, run `make build` first")
    return max(cands, key=os.path.getmtime)


def start_server(tmp, port):
    env = dict(os.environ)
    env.update(
        FSA_DATABASE_URL=f"sqlite://{tmp}/a.db",
        FSA_KEY_FILE=f"{tmp}/key",
        HOME=f"{tmp}/home",
    )
    os.makedirs(env["HOME"], exist_ok=True)
    log = open(os.path.join(tmp, "server.log"), "w")
    proc = subprocess.Popen(
        [find_binary(), "serve", "--port", str(port)],
        env=env, stdout=log, stderr=subprocess.STDOUT, cwd=tmp,
        start_new_session=True,
    )
    code = None
    for _ in range(300):
        time.sleep(0.2)
        if proc.poll() is not None:
            sys.exit("error: server exited:\n" + open(os.path.join(tmp, "server.log")).read())
        m = re.search(r"setup code: (\S+)", open(os.path.join(tmp, "server.log")).read())
        if m:
            try:
                socket.create_connection(("127.0.0.1", port), 0.5).close()
            except OSError:
                continue
            code = m.group(1)
            break
    if not code:
        proc.kill()
        sys.exit("error: no setup code in the server log")
    return proc, code


class Proxy(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, upstream_port, cookie):
        self.upstream_port = upstream_port
        self.cookie = cookie
        super().__init__(("127.0.0.1", 0), Handler)


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *a):
        pass

    def do_GET(self):
        if self.path.startswith("/__frame?"):
            q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            html = (HOST.replace("__W__", q["w"][0]).replace("__H__", str(HEIGHT))
                    .replace("__SRC__", q["u"][0].replace('"', "&quot;"))).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(html)))
            self.end_headers()
            self.wfile.write(html)
            return
        if LIVE_ASSETS and self.path.startswith("/app/assets/"):
            f = os.path.join(ROOT, "crates/core/web/assets", self.path.split("?")[0][len("/app/assets/"):])
            if os.path.isfile(f):
                data = open(f, "rb").read()
                self.send_response(200)
                self.send_header("Content-Type", "text/css" if f.endswith(".css") else "application/javascript")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                return
        conn = http.client.HTTPConnection("127.0.0.1", self.server.upstream_port, timeout=30)
        headers = {"Host": f"127.0.0.1:{self.server.upstream_port}"}
        if self.server.cookie:
            headers["Cookie"] = self.server.cookie
        conn.request("GET", self.path, headers=headers)
        resp = conn.getresponse()
        body = resp.read()
        ctype = resp.getheader("Content-Type", "")
        self.send_response(resp.status)
        for k, v in resp.getheaders():
            if k.lower() in ("content-length", "content-security-policy", "transfer-encoding", "connection"):
                continue
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


def setup_and_seed(base, code):
    jar = http.cookiejar.CookieJar()
    op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar), NoRedirect)

    def get(path):
        try:
            return op.open(base + path, timeout=30).read().decode()
        except urllib.error.HTTPError as e:
            return e.read().decode() if e.code in (302, 303) else ""

    def post(path, fields, json_body=None):
        if json_body is not None:
            data, ctype = json_body.encode(), "application/json"
        else:
            data, ctype = urllib.parse.urlencode(fields).encode(), "application/x-www-form-urlencoded"
        req = urllib.request.Request(base + path, data=data, headers={"Content-Type": ctype})
        try:
            return op.open(req, timeout=30).status
        except urllib.error.HTTPError as e:
            return e.code

    def csrf(html, action=""):
        # Several forms carry a token (logout first); the one of the wanted form follows its action.
        m = re.search(re.escape(action) + r'[^>]*>\s*<input type="hidden" name="csrf_token" value="([^"]+)"', html)
        return m.group(1) if m else ""

    page = get("/setup")
    st = post("/setup", dict(csrf_token=csrf(page, 'action="/setup"'), setup_code=code, email="admin@example.com",
                             password="Mobile-check-1234", confirm_password="Mobile-check-1234"))
    if st not in (200, 302, 303):
        sys.exit(f"error: setup answered {st}")
    home = get("/app/home")
    st = post("/app/projects/create", dict(csrf_token=csrf(home, 'action="/app/projects/create"'), project_id=MOUNT))
    if st not in (200, 302, 303):
        sys.exit(f"error: project creation answered {st}")
    import json
    for name in (LONG_NAME, "short.txt", "notes.md"):
        post(f"/api/fs/{MOUNT}/write", None, json.dumps({"path": "/" + name, "content": "# hello\n" * 40}))
    cookies = "; ".join(f"{c.name}={c.value}" for c in jar)
    return cookies


def enable_google_and_restart(tmp, port, proc, cookie):
    """SPEC-0135: the login page carries a second button when Google sign in is on. Turn it on
    through the admin settings, restart on the same database and port, and return the new
    process, so the login page is measured with the button."""
    import json
    body = json.dumps({"value": {"google": {"enabled": True, "client_id": "mobile.apps.googleusercontent.com",
                                            "client_secret": "mobile-check-secret-0123456789"}}})
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    conn.request("PUT", "/api/admin/settings/auth", body=body,
                 headers={"Cookie": cookie, "Content-Type": "application/json", "Host": f"127.0.0.1:{port}"})
    resp = conn.getresponse()
    resp.read()
    if resp.status != 200:
        sys.exit(f"error: enabling Google sign in answered {resp.status}")
    os.killpg(proc.pid, 15)
    proc.wait(timeout=10)
    env = dict(os.environ, FSA_DATABASE_URL=f"sqlite://{tmp}/a.db", FSA_KEY_FILE=f"{tmp}/key", HOME=f"{tmp}/home")
    log = open(os.path.join(tmp, "server2.log"), "w")
    proc = subprocess.Popen([find_binary(), "serve", "--port", str(port)], env=env, stdout=log,
                            stderr=subprocess.STDOUT, cwd=tmp, start_new_session=True)
    for _ in range(300):
        time.sleep(0.2)
        if proc.poll() is not None:
            sys.exit("error: server exited:\n" + open(os.path.join(tmp, "server2.log")).read())
        try:
            socket.create_connection(("127.0.0.1", port), 0.5).close()
            return proc
        except OSError:
            continue
    proc.kill()
    sys.exit("error: the restarted server did not listen")


def status_of(proxy_port, path):
    conn = http.client.HTTPConnection("127.0.0.1", proxy_port, timeout=30)
    conn.request("GET", path)
    return conn.getresponse().status


def measure(proxy_port, path, width):
    url = f"http://127.0.0.1:{proxy_port}/__frame?w={width}&u={urllib.parse.quote(path, safe='')}"
    st = status_of(proxy_port, path)
    if st == 404:
        return "OK n/a (404, feature off)"
    with tempfile.TemporaryDirectory() as prof:
        cmd = [CHROME, "--headless=new", "--disable-gpu", "--no-first-run", f"--user-data-dir={prof}",
               f"--window-size={width + 40},{HEIGHT + 120}", "--virtual-time-budget=6000", "--dump-dom", url]
        try:
            out = subprocess.run(cmd, capture_output=True, text=True, timeout=60).stdout
        except subprocess.TimeoutExpired:
            return "ERROR chrome timeout"
    m = re.search(r"<title>(.*?)</title>", out, re.S)
    return m.group(1).strip() if m else "ERROR no title"


def main():
    if not os.path.exists(CHROME):
        print("skipped: Chrome not found")
        return 0
    tmp = tempfile.mkdtemp(prefix="fsa-mobile-")
    port = free_port()
    proc, code = start_server(tmp, port)
    proxies = []
    try:
        base = f"http://127.0.0.1:{port}"
        anon = Proxy(port, None)
        proxies.append(anon)
        threading.Thread(target=anon.serve_forever, daemon=True).start()
        rows = []  # (label, width, verdict)
        for label, path in SETUP:
            for w in WIDTHS:
                rows.append((label, w, measure(anon.server_address[1], path, w)))
        cookie = setup_and_seed(base, code)
        authed = Proxy(port, cookie)
        proxies.append(authed)
        threading.Thread(target=authed.serve_forever, daemon=True).start()
        for label, path in ANON:
            for w in WIDTHS:
                rows.append((label, w, measure(anon.server_address[1], path, w)))
        for label, path in SCREENS:
            for w in WIDTHS:
                rows.append((label, w, measure(authed.server_address[1], path, w)))
        proc = enable_google_and_restart(tmp, port, proc, cookie)
        for w in WIDTHS:
            res = measure(anon.server_address[1], "/login", w)
            # The button must really be there: a 404 free page without it would pass for nothing.
            if "Sign in with Google" not in urllib.request.urlopen(base + "/login", timeout=30).read().decode():
                res = "ERROR the Google button is missing"
            rows.append(("login+google", w, res))
    finally:
        for p in proxies:
            p.shutdown()
        try:
            os.killpg(proc.pid, 15)
            proc.wait(timeout=10)
        except Exception:
            proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)

    bad = [r for r in rows if not r[2].startswith("OK")]
    print(f"{'screen':<18}" + "".join(f"{w:>8}" for w in WIDTHS))
    labels = []
    for r in rows:
        if r[0] not in labels:
            labels.append(r[0])
    for label in labels:
        cells = []
        for w in WIDTHS:
            v = next(r[2] for r in rows if r[0] == label and r[1] == w)
            cells.append("n/a" if "n/a" in v else "ok" if v.startswith("OK") else "OVER")
        print(f"{label:<18}" + "".join(f"{c:>8}" for c in cells))
    for label, w, v in bad:
        print(f"  {label} @{w}: {v}")
    print("no overflow" if not bad else f"{len(bad)} overflowing cases")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
