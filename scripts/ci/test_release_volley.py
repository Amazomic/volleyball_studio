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

    def test_release_progress_tracks_actual_stages_and_retry_reset(self):
        lines = []
        p = release.ReleaseProgress("v1.03", ["prepare", "upload", "publish"], emit=lines.append)
        p.begin("prepare")
        p.update(1, 2, "checked source")
        self.assertIn("0/3", lines[-2])
        self.assertIn("50.0%", lines[-1])
        p.complete()
        p.begin("upload")
        p.update(90, 100, "estimated transfer", estimated=True)
        self.assertIn("1/3", lines[-2])
        self.assertIn("90.0%", lines[-1])
        p.update(20, 100, "retry; verified bytes")
        self.assertIn("20.0%", lines[-1])
        self.assertNotIn("2/3 completed", lines[-2])
        p.fail("network")
        self.assertEqual(p.completed, ["prepare"])
        self.assertIn("FAILED", lines[-1])

    def test_live_subprocess_output_is_also_logged(self):
        import io
        import sys
        from contextlib import redirect_stdout, redirect_stderr
        console = io.StringIO()
        log = io.StringIO()
        observed = []
        with redirect_stdout(release.ReleaseLog(console, log)), redirect_stderr(release.ReleaseLog(console, log)):
            release.run(sys.executable, "-u", "-c",
                        "import sys; print('build output'); print('test output', file=sys.stderr)",
                        on_line=observed.append)
        self.assertIn("build output", console.getvalue())
        self.assertIn("test output", console.getvalue())
        self.assertEqual(console.getvalue(), log.getvalue())
        self.assertIn("build output", observed)
        self.assertIn("test output", observed)

    def test_release_progress_resumes_only_explicit_verified_prefix(self):
        lines = []
        p = release.ReleaseProgress("v1.03", ["prepare", "upload", "publish"], emit=lines.append)
        with self.assertRaises(ValueError):
            p.begin("upload")
        p.restore_before("upload")
        p.begin("upload")
        self.assertEqual(p.completed, ["prepare"])
        p.update(7, 9, "confirmed")
        self.assertIn("77.8%", lines[-1])
        p.complete()
        p.begin("publish")
        p.complete()
        self.assertEqual(p.completed, ["prepare", "upload", "publish"])
        self.assertIn("100.0%", lines[-2])

    def test_visible_release_runner_keeps_live_stdout_and_exit_file(self):
        launcher = (ROOT / "scripts/release-volley.ps1").read_text(encoding="utf-8-sig")
        self.assertIn("LogFile", launcher)
        self.assertIn("Volleyball Studio ", launcher)
        self.assertNotIn("-RedirectStandardOutput", launcher)
        self.assertNotIn("-WindowStyle Hidden", launcher)
        self.assertIn("release.exit", launcher)

    def test_upload_progress_is_byte_weighted_and_distinguishes_transfer_from_verification(self):
        sample = release.parse_upload_meter(" 50 1024M 0 0 50 512M 0 600k 0:29:00 0:14:30 0:14:30 615k")
        self.assertEqual(sample["percent"], 50)
        self.assertEqual(sample["sent"], "512M")
        self.assertEqual(sample["speed"], "600k")
        self.assertEqual(sample["left"], "0:14:30")
        self.assertIsNone(release.parse_upload_meter("  % Total    % Received % Xferd"))
        line = release.format_upload_progress("big.zip", 2, 9, 100, 1000, 2000, sample)
        self.assertIn("50%", line)
        self.assertIn("30.0%", line)
        self.assertIn("verified 100", line)

    def test_curl_upload_streams_a_fixture_and_reports_progress(self):
        import http.server
        import os
        import shutil
        from contextlib import redirect_stdout
        import io
        if not shutil.which("curl.exe"):
            self.skipTest("Windows curl.exe unavailable")
        payload = os.urandom(2*1024*1024)
        received = []
        class Receiver(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                received.append((self.headers.get("Authorization"),
                                 self.rfile.read(int(self.headers["Content-Length"]))))
                self.send_response(201)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")
            def log_message(self, *args):
                pass
        server = http.server.ThreadingHTTPServer(("127.0.0.1",0),Receiver)
        thread = threading.Thread(target=server.serve_forever,daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory() as d:
                fixture = pathlib.Path(d)/"file.zip"
                fixture.write_bytes(payload)
                progress = []
                log = io.StringIO()
                with redirect_stdout(log), patch.dict(os.environ, {"NO_PROXY":"127.0.0.1"}):
                    result = release.curl_upload(fixture, f"http://127.0.0.1:{server.server_port}/assets",
                                                 "fixture_token", progress.append)
                self.assertEqual(result, (0, 201), log.getvalue())
                self.assertEqual(received, [("Bearer fixture_token",payload)])
                self.assertTrue(progress)
                self.assertEqual(progress[-1]["percent"], 100)
                self.assertNotIn("fixture_token", log.getvalue())
        finally:
            server.shutdown()
            server.server_close()
            thread.join()

    def test_draft_metadata_normalizes_windows_line_endings_only(self):
        tag = "v1.03"
        notes = "First line\n\nSecond line"
        d = {"id": 42, "tag_name": tag, "draft": True, "prerelease": False,
             "body": notes.replace("\n","\r\n"),
             "upload_url": f"https://uploads.github.com/repos/{release.REPO}/releases/42/assets{{?name,label}}"}
        release.check_draft(d, tag, notes, 42)
        for invalid in (dict(d, draft=False), dict(d, body="different"),
                        dict(d, id=43), dict(d, upload_url="https://example.com")):
            with self.assertRaises(ValueError):
                release.check_draft(invalid, tag, notes, 42)

    def test_upload_diagnostics_report_final_transfer_and_retry_only_transient_errors(self):
        info = release.parse_upload_result("100|987654321|20.250.119.66|172.18.0.1|1848.5")
        self.assertEqual(info, {"http": 100, "sent_bytes": 987654321,
                                "remote_ip": "20.250.119.66", "local_ip": "172.18.0.1",
                                "elapsed_seconds": 1848.5})
        self.assertEqual(release.parse_upload_result(""), {"http": 0, "sent_bytes": 0,
                         "remote_ip": "", "local_ip": "", "elapsed_seconds": 0.0})
        self.assertTrue(release.retryable_upload_error(55, 100))
        self.assertTrue(release.retryable_upload_error(56, 0))
        self.assertTrue(release.retryable_upload_error(0, 503))
        self.assertFalse(release.retryable_upload_error(60, 0))
        self.assertFalse(release.retryable_upload_error(0, 401))
        self.assertFalse(release.retryable_upload_error(26, 0))
        self.assertFalse(release.retryable_upload_error(0, 422))

    def test_partial_draft_preserves_verified_assets_and_rejects_mismatches(self):
        expected = {"a": (3, "a"*64), "b": (9, "b"*64), "c": (2, "c"*64)}
        good = {"id": 10, "name": "a", "size": 3, "digest": "sha256:"+"a"*64, "state": "uploaded"}
        incomplete = {"id": 11, "name": "b", "size": 0, "digest": None, "state": "starter"}
        self.assertEqual(release.inspect_draft_assets([good, incomplete], expected), ({"a"}, {"b": 11}))
        for invalid in ([good, good], [dict(good, digest="sha256:bad")],
                        [dict(good, name="unknown")], [dict(incomplete, size=1)]):
            with self.assertRaises(ValueError):
                release.inspect_draft_assets(invalid, expected)

    def test_resume_rejects_missing_or_changed_artifacts_and_gates(self):
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            publish = root/"publish"
            publish.mkdir()
            names = release.asset_names("v1.03")
            for name in names:
                (publish/name).write_bytes(name.encode())
            data = {"mode": "release", "source_sha": "a"*40, "previous": "v1.02",
                    "previous_sha": "b"*40, "reviewed_develop": "c"*40,
                    "gates": {name: "PASS" for name in release.REQUIRED_GATES},
                    "assets": {name: release.digest(publish/name) for name in names}}
            release.write_json(root/"evidence.json", data)
            self.assertEqual(release.read_upload_evidence(root, "v1.03"), data)
            (publish/names[0]).write_bytes(b"changed")
            with self.assertRaises(ValueError):
                release.read_upload_evidence(root, "v1.03")
            (publish/names[0]).write_bytes(names[0].encode())
            data["gates"]["linux-install"] = "FAIL"
            release.write_json(root/"evidence.json", data)
            with self.assertRaises(ValueError):
                release.read_upload_evidence(root, "v1.03")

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
            self.assertIn(r"VolleyballStudio\v1.01\data", iss)
            self.assertIn(".volleyball-studio", start)
            self.assertIn("Join-Path $state 'data'", start)
            self.assertIn(r"{app}\.volleyball-studio\installer-cache\v1.03", iss)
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