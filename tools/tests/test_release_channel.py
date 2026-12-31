"""Windows sign-off and platform separation tests. No tags or releases are created."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = (ROOT / ".github/workflows/release.yml").read_text("utf-8")


class ReleaseWorkflowTests(unittest.TestCase):
    def test_test_builds_cannot_publish(self):
        self.assertIn("workflow_dispatch:", WORKFLOW)
        self.assertIn("contents: read", WORKFLOW)
        for forbidden in ("push:", "contents: write", "action-gh-release", "gh release", "merge-multiple"):
            self.assertNotIn(forbidden, WORKFLOW)
        self.assertEqual(WORKFLOW.count("actions/upload-artifact@"), 3)
        self.assertEqual(WORKFLOW.count("if: github.event.repository.private"), 3)

    def test_each_target_builds_independently(self):
        for job, target in (("windows-desktop", "windows-x64"), ("linux-server", "linux-x64"),
                            ("android-apk", "android-arm64")):
            self.assertIn(f"  build-{job}:\n    if: inputs.target == '{target}'\n    needs: release-checks", WORKFLOW)
        self.assertIn("check_gnb_source.py --distribution", WORKFLOW)
        windows = WORKFLOW.split("  build-windows-desktop:")[1].split("  build-android-apk:")[0]
        for required in ("-IncludeGnb -ForDistribution", "test-package.ps1", "SHA256SUMS.txt"):
            self.assertIn(required, windows)
        self.assertNotIn(".apk", windows)
        self.assertNotIn(".tar.gz", windows)


@unittest.skipUnless(shutil.which("pwsh"), "PowerShell 7 required")
class ReleaseGateTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for sub in ("tools", "app_flutter", "packaging/windows", "out"):
            (self.root / sub).mkdir(parents=True)
        shutil.copyfile(ROOT / "tools/test-windows-release.ps1", self.root / "tools/test-windows-release.ps1")
        (self.root / "app_flutter/pubspec.yaml").write_text("version: 0.5.0+17\n")
        (self.root / "out/YQdesk-Setup-0.5.0-x64.exe").write_bytes(b"setup")
        (self.root / "out/YQdesk-windows-x64.zip").write_bytes(b"zip")
        (self.root / "out/SHA256SUMS.txt").write_text("fixture")
        (self.root / "packaging/windows/test-package.ps1").write_text(
            "param($OutputDir,[switch]$IncludeGnb)\n"
            "if (!$IncludeGnb -or $env:CASE -eq 'invalid-package') { throw 'Invalid package' }\n"
            "Write-Output 'package checked'\n")

    def run_gate(self, case):
        # Only the outer release decision runs here. Its dependencies (Git,
        # license check, package verification and OS trust) are isolated.
        fixture = r"""
$ErrorActionPreference = 'Stop'
$env:YQDESK_WINDOWS_SIGNER_SHA256 = 'B' * 64
function git {
    $global:LASTEXITCODE = 0
    if ($args -contains 'status') {
        if ($env:CASE -eq 'dirty') { ' M changed' }
    } elseif ($env:CASE -eq 'wrong-tag' -and $args -contains 'refs/tags/v0.5.0^{commit}') {
        'c' * 40
    } else { 'a' * 40 }
}
function python {
    if ($args -notcontains '--distribution' -or $args -notcontains '--tracked') { throw 'Missing distribution guard' }
    $global:LASTEXITCODE = [int]($env:CASE -eq 'unapproved')
}
function Get-AuthenticodeSignature($LiteralPath) {
    $cert = [pscustomobject]@{ Hash = 'B' * 64 }
    $cert | Add-Member ScriptMethod GetCertHashString { param($algorithm)
        if ("$algorithm" -ne 'SHA256') { throw 'Wrong fingerprint format' }
        $this.Hash
    }
    $status = 'Valid'
    if ($env:CASE -eq 'unsigned' -and $LiteralPath -like '*Setup*') { $status = 'NotSigned' }
    if ($env:CASE -eq 'wrong-publisher' -and $LiteralPath -like '*yq_ffi.dll') { $cert.Hash = 'C' * 64 }
    [pscustomobject]@{ Status = $status; SignatureType = 'Authenticode'; SignerCertificate = $cert }
}
$tag = if ($env:CASE -eq 'wrong-version') { 'v0.6.0' } else { 'v0.5.0' }
./tools/test-windows-release.ps1 -OutputDir out -Tag $tag -Commit ('a' * 40) -SetupSha256 $env:EXE -PortableSha256 $env:ZIP -Approve:($env:CASE -ne 'no-approval')
"""
        env = dict(os.environ, CASE=case, EXE=hashlib.sha256(b"setup").hexdigest(),
                   ZIP=hashlib.sha256(b"zip").hexdigest())
        if case == "changed-zip":
            env["ZIP"] = "0" * 64
        if case == "changed-setup":
            env["EXE"] = "0" * 64
        return subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-Command", fixture],
                              cwd=self.root, env=env, capture_output=True, encoding="utf-8", timeout=30)

    def test_accepts_only_approved_pair(self):
        result = self.run_gate("accepted")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("package checked", result.stdout)
        self.assertIn("verified for manual publication", result.stdout)
        (self.root / "out/unapproved.apk").write_bytes(b"other")
        self.assertNotEqual(self.run_gate("extra").returncode, 0)

    def test_rejects_failed_checks(self):
        for case, reason in (("no-approval", "Explicit acceptance"), ("wrong-version", "tag does not match"),
                             ("wrong-tag", "Unexpected release commit"), ("dirty", "checkout must be clean"),
                             ("unapproved", "distribution approval failed"), ("changed-zip", "Files differ"),
                             ("changed-setup", "Files differ"), ("invalid-package", "Invalid package"),
                             ("unsigned", "unapproved Authenticode"), ("wrong-publisher", "unapproved Authenticode")):
            with self.subTest(case=case):
                result = self.run_gate(case)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stderr)
