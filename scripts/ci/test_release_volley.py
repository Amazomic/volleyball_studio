import hashlib
import importlib.util
import pathlib
import tempfile
import threading
import urllib.request
from functools import partial
import unittest
from unittest.mock import patch

ROOT = pathlib.Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("release_volley", ROOT / "scripts/release/release_volley.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)

class ReleaseTests(unittest.TestCase):
    def test_detached_release_has_unlimited_scheduler_and_explicit_exit(self):
        launcher = (ROOT / "scripts/release-volley.ps1").read_text(encoding="utf-8-sig")
        self.assertIn("[switch]$Detached", launcher)
        self.assertIn("New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero)", launcher)
        self.assertIn("Register-ScheduledTask", launcher)
        self.assertIn("Start-ScheduledTask", launcher)
        self.assertIn("exit 0", launcher)
        self.assertIn("exit 1", launcher)
        self.assertIn("release.log", launcher)
        self.assertIn("release.exit", launcher)

    def test_version_and_assets(self):
        self.assertEqual(release.version_tag("1.03"), "v1.03")
        for bad in ("v1.03-beta", "1.3.0", "../1.03", "1.03/other"):
            with self.assertRaises(ValueError):
                release.version_tag(bad)
        self.assertEqual(len(release.asset_names("v1.03")), 9)
        self.assertIn("volleyball-studio_1.03_amd64.snap", release.asset_names("v1.03"))
        self.assertFalse(any("portable" in n for n in release.asset_names("v1.03")))

    def test_verify_exact_assets(self):
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            names = release.asset_names("v1.03")
            for name in names:
                (root/name).write_bytes(name.encode())
            assets = [{"name": n, "size": (root/n).stat().st_size,
                       "digest": "sha256:"+hashlib.sha256((root/n).read_bytes()).hexdigest(),
                       "state":"uploaded"} for n in names]
            release.verify_assets(root, names, assets)
            for invalid in (assets[:-1], assets+[assets[0]], [dict(a, digest="sha256:bad") for a in assets]):
                with self.assertRaises(ValueError):
                    release.verify_assets(root, names, invalid)

    def test_versioned_templates_preserve_data_and_mutex(self):
        with tempfile.TemporaryDirectory() as d:
            dest = pathlib.Path(d)
            release.render_windows_templates(ROOT, dest, "v1.03", 123, 456, "a"*64, 789, 1011, "b"*64)
            iss = (dest/"Volleyball-Studio.iss").read_text(encoding="utf-8-sig")
            start = (dest/"Start-VolleyballStudio.ps1").read_text(encoding="utf-8-sig")
            helper = (dest/"Get-InstallerPayload.ps1").read_text(encoding="utf-8-sig")
            self.assertIn("AppVersion=1.03", iss)
            self.assertIn("ExternalSize: 456", iss)
            self.assertIn("ExternalSize: 1011", iss)
            self.assertIn("Size=123L", helper)
            self.assertIn("Size=789L", helper)
            self.assertIn("/releases/download/v1.03/", helper)
            self.assertIn("a"*64, helper)
            self.assertIn("b"*64, iss)
            self.assertIn(r"VolleyballStudio\v1.01\data", start)
            for s in (iss,start):
                self.assertIn("VolleyballStudio-v1.01-launch", s)

    def test_model_lock_updates_only_model_row(self):
        lock = (ROOT/"scripts/linux-installer/runtime.lock.tsv").read_text()
        result = release.model_lock(lock,"v1.03",123,"a"*64)
        self.assertIn("models\tVolleyball-Studio-v1.03-models.zip\t123\t"+"a"*64,result)
        self.assertEqual(result.splitlines()[1:],lock.splitlines()[1:])

    def test_notes_are_bound_to_reviewed_sha(self):
        with tempfile.TemporaryDirectory() as d:
            notes=pathlib.Path(d)/"notes.md"
            notes.write_text("Reviewed develop: "+"a"*40+"\n## What's new\nChange\n## Compatibility\nReviewed.")
            self.assertIn("Change",release.review_notes(notes,"a"*40))
            with self.assertRaises(ValueError):
                release.review_notes(notes,"b"*40)

    def test_range_server_serves_exact_bytes(self):
        with tempfile.TemporaryDirectory() as d:
            (pathlib.Path(d)/"fixture.zip").write_bytes(b"0123456789")
            server=release.http.server.ThreadingHTTPServer(("127.0.0.1",0),
                partial(release.RangeHandler,directory=d))
            thread=threading.Thread(target=server.serve_forever,daemon=True)
            thread.start()
            try:
                req=urllib.request.Request(f"http://127.0.0.1:{server.server_port}/fixture.zip",
                                            headers={"Range":"bytes=4-6"})
                with urllib.request.urlopen(req) as response:
                    self.assertEqual(response.status,206)
                    self.assertEqual(response.headers["Content-Range"],"bytes 4-6/10")
                    self.assertEqual(response.read(),b"456")
            finally:
                server.shutdown()
                server.server_close()
                thread.join()

    def test_published_release_records_only_versioned_notes(self):
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            record = root / "docs" / "releases" / "v1.03.md"
            record.parent.mkdir(parents=True)
            assets = root / "assets"
            assets.mkdir()
            (assets / "fixture.zip").write_bytes(b"fixture")
            with patch.object(release, "git") as git_call:
                release.record_published_release(root, record, "v1.03", "Verified notes", assets, ["fixture.zip"])
            git_call.assert_called_once_with(root, "add", str(record.relative_to(root)))
            self.assertIn("Verified notes", record.read_text(encoding="utf-8"))
            self.assertIn(hashlib.sha256(b"fixture").hexdigest(), record.read_text(encoding="utf-8"))
            self.assertEqual(list((root / "docs").rglob("*.md")), [record])

    def test_publish_refuses_incomplete_receipts(self):
        with self.assertRaises(ValueError):
            release.require_receipts({"windows":"PASS"})
        release.require_receipts({name:"PASS" for name in release.REQUIRED_GATES})

if __name__ == "__main__":
    unittest.main()