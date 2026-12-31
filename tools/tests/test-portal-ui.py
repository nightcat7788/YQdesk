"""Exercise the shipped portal with synthetic devices in isolated headless Chrome.

Run from the repository root with python -B tools/tests/test-portal-ui.py.
The page cannot send traffic to a directory, start a remote session or use
a user's browser profile. Performance samples are informational.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import html
import json
import os
import re
import shutil
import statistics
import subprocess
import tempfile
import threading

SOURCE = Path("crates/yq-server/src/web/index.html").read_text("utf-8")
WIDTHS = (320, 360, 760, 1024, 1280)
PAGES = ("public", "local", "qr", "guest")
PROBE = r"""
(async () => {
  const check = (ok, reason) => { if (!ok) throw Error(reason); };
  const requests = [];
  let resolve;
  window.fetch = (path) => {
    requests.push(path);
    if (path.endsWith('/close')) return Promise.resolve({});
    return new Promise(done => { resolve = done; });
  };
  const local = location.pathname.startsWith('/local');
  check(localPreview === local, 'preview incorrectly enabled');
  check(el('previewPanel').classList.contains('hidden') !== local, 'preview panel');
  const mark = document.querySelector('header svg.brand-mark');
  check(mark?.getBoundingClientRect().width === 32 && mark.getAttribute('aria-hidden') === 'true'
        && mark.querySelector('path[fill="#8CBCFA"]') && mark.querySelector('path[fill="#62D4C5"]'),
        'missing portal logo or incorrect header layout');
  const icon = document.querySelector('link[rel="icon"]')?.href;
  check(icon?.startsWith('data:image/svg+xml,'), 'favicon must load without a network request');
  const svg = new DOMParser().parseFromString(decodeURIComponent(icon.split(',')[1]), 'image/svg+xml');
  check(svg.documentElement.getAttribute('viewBox') === '0 0 16 16'
        && svg.querySelector('path[fill="#346FBB"]') && svg.querySelector('path[fill="#147C78"]'),
        'invalid small YQdesk favicon');
  accountToken = 'fixture';
  accountUser = 'Test';
  syncAccountUi();
  const devices = n => Array.from({length:n}, (_,i) => ({
    short_id: String(100000000+i), alias: 'QA-device-'+i, platform:'windows', online:true
  }));
  const layout = () => {
    check(document.body.scrollWidth <= document.documentElement.clientWidth, 'page overflow');
    for (const n of document.querySelectorAll('main input,main button,main select,header button')) {
      const r = n.getBoundingClientRect();
      check(r.left >= -0.5 && r.right <= document.documentElement.clientWidth + 0.5, 'overflow '+n.id);
    }
  };
  cachedDevices = devices(3);
  renderDeviceWall();
  layout();
  const first = el('deviceGrid').querySelector('button');
  first.focus({ preventScroll:true });
  cachedDevices = devices(3);
  renderDeviceWall();
  check(document.activeElement === first, 'lost focus on refresh');
  check(el('portalErrorBanner').getAttribute('role') === 'alert', 'error not announced');
  const search = el('deviceSearchInput');
  search.value = 'missing';
  renderDeviceWall();
  check(el('deviceWallEmpty').textContent.includes('没有匹配') &&
        document.activeElement === search, 'wrong empty state or lost focus');
  search.value = '';
  renderDeviceWall();
  if (!local) {
    check(!el('deviceGrid').querySelector('[data-online]'), 'public dial button');
    await startNormalWebSession('100000000','','view');
    await bootstrapGuestShare('fixture');
    check(requests.length === 0, 'unexpected public POST');
    if (location.search) check(el('qrId').textContent === '100 000 001', 'QR ID');
  } else {
    const buttons = el('deviceGrid').querySelectorAll('button');
    buttons[0].click();
    el('quickCode').value = 'test';
    buttons[3].click();
    check(!el('quickCode').value && el('quickCode').type === 'password', 'code reused');
    const firstRequest = startNormalWebSession('100000000','test','view');
    buttons[3].click();
    el('quickConnectForm').dispatchEvent(new Event('submit',{cancelable:true}));
    await startNormalWebSession('100000001','test','control');
    check(requests.length === 1 && buttons[3].disabled, 'duplicate POST');
    el('cancelConnect').click();
    const stale = resolve;
    const retry = startNormalWebSession('100000001','','view');
    stale({ok:true, json:async () => ({sessionId:'old',sessionSecret:'fixture'})});
    await firstRequest;
    check(requests.length === 3 && requests[2].endsWith('/old/close') &&
          pendingConnect && !activeSession, 'late response opened or disturbed retry');
    resolve({ok:false, status:403, json:async () => ({error:'fixture'})});
    await retry;
    check(!activeSession && !pendingConnect && !buttons[3].disabled &&
          document.activeElement === el('quickCode') &&
          el('quickShortId').value === '100 000 001', 'retry state');
  }
  const samples = [];
  if (innerWidth === 1280) {
    cachedDevices = devices(500);
    renderDeviceWall();
    void el('deviceGrid').offsetHeight;
    for (let i=0;i<5;i++) {
      const t = performance.now();
      search.value = i%2 ? 'QA' : 'device';
      search.dispatchEvent(new Event('input'));
      void el('deviceGrid').offsetHeight;
      samples.push(performance.now()-t);
    }
  }
  window.report = {ok:true, samples};
})().catch(err => {window.report={error:String(err)};});
"""
END = "    })();\n  </script>"
assert SOURCE.count(END) == 1
PAGE = SOURCE.replace(END, PROBE + END)
LOCAL = PAGE.replace('data-preview="off"', 'data-preview="local"', 1)
FRAMES = [
    (name, width, {"qr": "/qr?id=100000001", "guest": "/s/fixture"}.get(name, "/" + name))
    for name in PAGES for width in WIDTHS
]
MAIN = '<!doctype html><meta charset="utf-8">' + "".join(
    f'<iframe src="{path}" width="{width}" height="860" style="border:0"></iframe>'
    for _, width, path in FRAMES
) + """<script>window.onload=()=>{
let result=document.createElement('pre');
result.id='out';
result.textContent=JSON.stringify(Array.from(document.querySelectorAll('iframe'), f=>f.contentWindow.report));
document.body.replaceChildren(result);
};</script>"""


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == "/":
            data = MAIN
        elif self.path in ("/local", "/qr?id=100000001"):
            data = LOCAL
        elif self.path in ("/public", "/s/fixture"):
            data = PAGE
        else:
            self.send_error(404)
            return
        encoded = data.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html;charset=utf-8")
        self.send_header("Content-Security-Policy", "default-src 'none'; frame-src 'self'; "
                         "style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:; "
                         "connect-src 'none'; form-action 'none'")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


def main():
    browser = (os.getenv("CHROME") or shutil.which("google-chrome") or shutil.which("chromium")
               or Path(os.getenv("ProgramFiles", ".")) / "Google/Chrome/Application/chrome.exe")
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server, tempfile.TemporaryDirectory(
            prefix="yqdesk-ui-", ignore_cleanup_errors=True) as profile:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            result = subprocess.run([
                str(browser), "--headless", "--no-first-run", "--no-default-browser-check",
                "--disable-background-networking", "--disable-extensions", "--disable-sync",
                "--disable-component-update", "--disable-default-apps", "--no-proxy-server",
                "--user-data-dir=" + profile, "--window-size=1500,1000", "--hide-scrollbars",
                "--force-device-scale-factor=1", "--dump-dom", f"http://127.0.0.1:{server.server_port}/"
            ], capture_output=True, timeout=60, check=True,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        finally:
            server.shutdown()
    match = re.search(r'<pre id="out">(.*?)</pre>', result.stdout.decode("utf8"), re.S)
    if not match:
        raise RuntimeError("Chrome did not return fixture results")
    rows = json.loads(html.unescape(match[1]))
    for (name, width, _), row in zip(FRAMES, rows, strict=True):
        if not row or not row.get("ok"):
            raise AssertionError((name, width, row))
        if row["samples"]:
            print(name, "500-device repeated filter median (ms)", round(statistics.median(row["samples"]), 2))
    print(len(rows), "portal cases passed")


if __name__ == "__main__":
    main()
