"""Smoke-test the shipping x64 DLL and CLI from a local release directory.

No GNB configuration, physical remote device, installation or elevation needed.
Run with Python 3 on Windows after building the native and Flutter targets.
"""
import argparse
import ctypes
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CHECKS = {"lan_interface", "lan_beacon", "directory", "gnb_runtime", "gnb_peer", "proxy_tun"}


class Health(BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.requests.append((self.path, self.headers.get("Authorization")))
        if self.path == "/health" and self.server.case == "redirect":
            self.send_response(302)
            self.send_header("Location", "/portal")
            self.end_headers()
            return
        if self.path == "/portal" or self.server.case == "html":
            self.send_response(200)
            body = b"<html>LOCAL-FIXTURE</html>"
        else:
            self.send_response(200 if self.path == "/health" else 404)
            body = b"ok"
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def check_doctor(report, expected_directory="ok"):
    items = report["items"]
    assert len(items) == 6 and {item["id"] for item in items} == CHECKS
    checks = {item["id"]: item["status"] for item in items}
    assert checks["directory"] == expected_directory, checks
    assert "127.0.0.1" not in json.dumps(items) and "LOCAL-FIXTURE" not in json.dumps(items)
    assert checks["gnb_peer"] != "ok" and checks["gnb_runtime"] != "ok", checks
    assert not any("relay" in item["id"] for item in items)


def run(release, temp, server):
    url = f"http://127.0.0.1:{server.server_port}"
    profile = temp / "user"
    profile.mkdir()
    settings = dict(server_url=url, registration_code="", device_alias="LOCAL-FIXTURE",
                    short_id=None, lan_discovery=False, allow_remote=None, network_route_mode="auto")
    (profile / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
    os.environ["YQDESK_PROGRAM_DATA"] = str(temp / "service")
    os.environ["NO_PROXY"] = "localhost,127.0.0.1"
    cli = release / "yq-cli.exe"
    report = subprocess.check_output([str(cli), "--data-dir", str(temp / "cli"),
                                      "--server", url, "--json", "doctor"], timeout=15)
    check_doctor(json.loads(report))
    assert b"127.0.0.1" not in report and b"LOCAL-FIXTURE" not in report
    print("CLI: six diagnostic checks, no raw server address")

    api = ctypes.CDLL(str(release / "yq_ffi.dll"))
    api.yq_ffi_init.argtypes = [ctypes.c_char_p]
    api.yq_ffi_get_state_json.restype = ctypes.c_void_p
    api.yq_ffi_get_state_json.argtypes = []
    api.yq_ffi_dispatch_json.restype = ctypes.c_void_p
    api.yq_ffi_dispatch_json.argtypes = [ctypes.c_char_p]
    api.yq_ffi_free_string.argtypes = [ctypes.c_void_p]
    api.yq_ffi_free_string.restype = None
    api.yq_ffi_shutdown.restype = None

    def read(ptr):
        assert ptr
        try:
            return json.loads(ctypes.string_at(ptr))
        finally:
            api.yq_ffi_free_string(ptr)

    def state():
        return read(api.yq_ffi_get_state_json())

    def poll_clients(last=0):
        revisions = []
        for poll in (api.yq_ffi_get_ui_json_since, api.yq_ffi_get_ui_json_since_v2,
                     api.yq_ffi_get_ui_json_since_v3):
            poll.argtypes = [ctypes.c_uint64, ctypes.POINTER(ctypes.c_uint64)]
            poll.restype = ctypes.c_void_p
            rev = ctypes.c_uint64()
            full = read(poll(last, ctypes.byref(rev)))
            assert rev.value > last
            assert full["serverUrl"] == url and not full["allowRemote"]
            assert isinstance(full["session"]["fileTransfer"]["transfers"], list)
            if last:
                check_doctor(full["doctor"])
            revisions.append(rev.value)
        return max(revisions)

    def dispatch(op, **kwargs):
        command = json.dumps(dict(op=op, **kwargs)).encode()
        response = read(api.yq_ffi_dispatch_json(command))
        assert response["ok"], op

    def wait_for(predicate):
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            current = state()
            if predicate(current):
                return current
            time.sleep(0.01)
        raise AssertionError("Native state did not settle within four seconds")

    assert api.yq_ffi_init(str(profile).encode()) == 0
    try:
        first = state()
        assert first["serverUrl"] == url and not first["allowRemote"]
        assert first["needsAccessSetup"] and not first.get("connectionTrace")
        before = poll_clients()
        dispatch("network_doctor_run")
        snapshot = wait_for(lambda s: s["doctor"]["checkedUnixMs"] and not s["doctor"]["running"])
        check_doctor(snapshot["doctor"])
        poll_clients(before)
        print("DLL: UI polling v1, v2 and v3 agree on initial state and diagnostic changes")
        assert server.requests == [("/health", None)] * 2, "unexpected request during diagnosis"
        print("DLL: six diagnostic checks, CLI and GUI requested only /health")
        for case in ("redirect", "html"):
            server.case = case
            server.requests.clear()
            result = subprocess.run(
                [str(cli), "--data-dir", str(temp / "cli"), "--server", url, "--json", "doctor"],
                stdout=subprocess.PIPE, timeout=15,
            )
            # A configured but unreachable directory is a diagnostic failure.
            assert result.returncode == 1, (case, result.returncode)
            check_doctor(json.loads(result.stdout), "error")
            dispatch("network_doctor_run")
            snapshot = wait_for(lambda s: s["doctor"]["checkedUnixMs"] and not s["doctor"]["running"])
            check_doctor(snapshot["doctor"], "error")
            assert server.requests == [("/health", None)] * 2, "unexpected redirect or retry"
        print("CLI and DLL: rejected redirects and login HTML, no follow-up requests")
        ids = set()
        for _ in range(10):
            dispatch("connect", target="YQ1.INVALID-FIXTURE", code="FAKESECRET", permission="view")
            result = wait_for(lambda s: s["session"]["phase"] == "error")
            trace = result["connectionTrace"]
            assert set(trace) == {"attemptId", "events"}
            assert re.fullmatch("[0-9a-f]{8}", trace["attemptId"])
            ids.add(trace["attemptId"])
            events = trace["events"]
            assert [event["stage"] for event in events] == ["started", "checking", "failed"]
            assert events[-1]["reason"] == "invalid_target"
            times = [e["elapsedMs"] for e in events]
            assert times == sorted(times) and all(isinstance(t, int) and t >= 0 for t in times)
            assert all(set(e) <= {"stage", "elapsedMs", "reason"} for e in events)
            assert result["session"]["rttMs"] == 0
            dispatch("disconnect_session")
            assert state()["connectionTrace"] == trace
        assert len(ids) == 10
        print("DLL: ten rejected tickets, distinct attempt IDs, monotonic sanitized events, no path or RTT")
    finally:
        api.yq_ffi_shutdown()

    assert api.yq_ffi_init(str(profile).encode()) == 0
    try:
        assert not state().get("connectionTrace")
        print("DLL: no previous attempt after process runtime restart")
    finally:
        api.yq_ffi_shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("release", type=Path, help="Directory containing yq_ffi.dll and yq-cli.exe")
    path = parser.parse_args().release.resolve(strict=True)
    if not __debug__:
        raise RuntimeError("Python assertions must be enabled")
    with tempfile.TemporaryDirectory(prefix="yqdesk-rc1-") as temp_dir, os.add_dll_directory(str(path)):
        with ThreadingHTTPServer(("127.0.0.1", 0), Health) as local:
            local.case = "ok"
            local.requests = []
            thread = threading.Thread(target=local.serve_forever, daemon=True)
            thread.start()
            try:
                run(path, Path(temp_dir), local)
            finally:
                local.shutdown()
                thread.join()
