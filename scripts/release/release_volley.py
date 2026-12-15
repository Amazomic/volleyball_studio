import argparse
from contextlib import redirect_stdout, redirect_stderr
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import threading
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile

REPO = "Amazomic/volleyball_studio"
URL = f"https://github.com/{REPO}"
REQUIRED_GATES = ("application", "windows-build", "windows-install", "windows-upgrade",
                  "windows-download", "linux-build", "linux-install", "snap-package")
TEMPLATE = "v1.01"

RELEASE_STAGES = (
    "Preparation", "Dependencies", "Release candidate", "Application tests",
    "Merge branches", "Windows build", "Windows installer tests",
    "Linux DEB and Snap", "Checksums and evidence", "Tag and draft",
    "Upload artifacts", "Publish and verify", "Record release", "Deploy Studio",
)

class ReleaseProgress:
    def __init__(self, tag, stages=RELEASE_STAGES, emit=None):
        self.tag = tag
        self.stages = tuple(stages)
        self.completed = []
        self.current = None
        self.emit = emit or (lambda line: print(line, flush=True))

    @staticmethod
    def bar(fraction):
        filled = int(max(0, min(1, fraction)) * 24)
        return "[" + "#" * filled + "-" * (24 - filled) + "]"

    def overview(self):
        for i, stage in enumerate(self.stages, 1):
            state = "PASS" if stage in self.completed else ("RUN " if stage == self.current else "WAIT")
            self.emit(f"  {i:02d}/{len(self.stages):02d} [{state}] {stage}")

    def begin(self, stage):
        if self.current is not None or len(self.completed) >= len(self.stages) or self.stages[len(self.completed)] != stage:
            raise ValueError("Unexpected release stage: " + stage)
        self.current = stage
        self.emit(f"\n=== Volleyball Studio {self.tag} | {stage} ===")
        self.overview()
        self.update(0, 1, "Starting")

    def update(self, done, total, detail, estimated=False):
        if self.current is None or total <= 0 or not 0 <= done <= total:
            raise ValueError("Invalid stage progress")
        fraction = done / total
        finished = len(self.completed)
        overall = (finished + fraction) / len(self.stages)
        self.emit(f"OVERALL {self.bar(overall)} {100 * overall:.1f}% stage-weighted | "
                  f"{finished}/{len(self.stages)} stages completed")
        qualifier = " estimated" if estimated else ""
        self.emit(f"CURRENT {self.bar(fraction)} {100 * fraction:.1f}%{qualifier} | "
                  f"{finished+1}/{len(self.stages)} {self.current} | {detail}")

    def complete(self):
        if self.current is None:
            raise ValueError("No current stage to complete")
        stage = self.current
        self.completed.append(stage)
        self.current = None
        fraction = len(self.completed)/len(self.stages)
        self.emit(f"OVERALL {self.bar(fraction)} {100*fraction:.1f}% | "
                  f"{len(self.completed)}/{len(self.stages)} stages completed")
        self.emit(f"PASS {stage} | 100.0%")

    def restore_before(self, stage):
        if self.current is not None or self.completed:
            raise ValueError("Progress restoration requires a fresh session")
        self.completed = list(self.stages[:self.stages.index(stage)])
        self.emit("RESUME: restored completed stages from verified release evidence")
        self.overview()

    def fail(self, reason):
        self.emit(f"FAILED {self.current or 'preflight'} | "
                  f"{len(self.completed)}/{len(self.stages)} stages completed | {reason}")

class ReleaseLog:
    def __init__(self, console, file):
        self.console, self.file = console, file

    def write(self, text):
        self.console.write(text)
        self.file.write(text)
        self.flush()
        return len(text)

    def flush(self):
        self.console.flush()
        self.file.flush()

def version_tag(value):
    if not re.fullmatch(r"v?[0-9]+\.[0-9]{2}", value):
        raise ValueError("Expected version MAJOR.MM, e.g. 1.03")
    return "v" + value.removeprefix("v")

def asset_names(tag):
    return [f"volleyboll_studio_{tag}_online_installer.exe",
            f"volleyboll_studio_{tag}_online_installer.deb",
            f"volleyball-studio_{tag[1:]}_amd64.snap",
            f"Volleyball-Studio-{tag}-setup-windows-x64.zip",
            f"Volleyball-Studio-{tag}-cuda-x64.zip",
            f"Volleyball-Studio-{tag}-models.zip",
            "SHA256SUMS-windows.txt", "SHA256SUMS-linux.txt", "SHA256SUMS-snap.txt"]

def digest(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()

def verify_assets(root, names, assets):
    if sorted(names) != sorted(a["name"] for a in assets):
        raise ValueError("Release asset set differs from expected")
    for a in assets:
        path = root / a["name"]
        if (a["state"] != "uploaded" or a["size"] != path.stat().st_size
                or a["digest"] != "sha256:" + digest(path)):
            raise ValueError("Asset digest/size mismatch: " + a["name"])

def require_receipts(receipts):
    if any(receipts.get(name) != "PASS" for name in REQUIRED_GATES):
        raise ValueError("Release gates incomplete: " + ", ".join(
            n for n in REQUIRED_GATES if receipts.get(n) != "PASS"))

def parse_upload_meter(line):
    fields = line.split()
    if len(fields) != 12 or not all(fields[i].isdigit() for i in (0, 2, 4)):
        return None
    return {"percent": int(fields[4]), "sent": fields[5], "speed": fields[7],
            "elapsed": fields[9], "left": fields[10]}

def format_upload_progress(name, index, count, verified, size, total, meter):
    percent = min(100, max(0, meter["percent"]))
    overall = 100 * (verified + size * percent / 100) / total
    return (f"UPLOAD {index}/{count} {name}: {percent}% ({meter['sent']} / "
            f"{size / 1048576:.1f} MiB), avg {meter['speed']} B/s, "
            f"elapsed {meter['elapsed']}, ETA {meter['left']}; "
            f"estimated total {overall:.1f}%, verified {verified} / {total} bytes")

def inspect_draft_assets(assets, expected):
    verified, starters, seen = set(), {}, set()
    for asset in assets:
        name = asset["name"]
        if name not in expected or name in seen:
            raise ValueError("Unexpected or duplicate draft asset: " + name)
        seen.add(name)
        size, sha = expected[name]
        if (asset["state"] == "uploaded" and asset["size"] == size
                and asset.get("digest") == "sha256:" + sha):
            verified.add(name)
        elif (asset["state"] == "starter" and asset["size"] == 0
              and not asset.get("digest") and isinstance(asset.get("id"), int)):
            starters[name] = asset["id"]
        else:
            raise ValueError("Refusing to overwrite mismatching draft asset: " + name)
    return verified, starters

def read_upload_evidence(work, tag):
    evidence = json.loads((work / "evidence.json").read_text(encoding="utf-8"))
    if evidence.get("mode") != "release":
        raise ValueError("Resume requires completed production release evidence")
    require_receipts(evidence["gates"])
    for key in ("source_sha", "previous_sha", "reviewed_develop"):
        if not re.fullmatch(r"[0-9a-f]{40}", evidence.get(key, "")):
            raise ValueError("Invalid evidence SHA: " + key)
    if version_tag(evidence["previous"]) != evidence["previous"] or evidence["previous"] == tag:
        raise ValueError("Invalid previous version in evidence")
    publish = work / "publish"
    names = asset_names(tag)
    if sorted(p.name for p in publish.iterdir()) != sorted(names) or set(evidence["assets"]) != set(names):
        raise ValueError("Saved asset set differs from release manifest")
    for name in names:
        if not (publish/name).is_file() or digest(publish/name) != evidence["assets"][name]:
            raise ValueError("Saved asset digest mismatch: " + name)
    return evidence

def find_release(tag):
    pages = json.loads(run("gh", "api", "--paginate", "--slurp",
                           f"repos/{REPO}/releases?per_page=100", capture=True))
    matches = [item for page in pages for item in page if item["tag_name"] == tag]
    if len(matches) != 1:
        raise ValueError("Expected exactly one GitHub release for " + tag)
    return matches[0]

def normalized_notes(text):
    return text.replace("\r\n", "\n").strip()

def check_draft(draft, tag, notes, release_id):
    if (draft["id"] != release_id or draft["tag_name"] != tag or not draft["draft"]
            or draft["prerelease"] or normalized_notes(draft["body"]) != normalized_notes(notes)):
        raise ValueError("Draft metadata changed during upload")
    expected = f"https://uploads.github.com/repos/{REPO}/releases/{release_id}/assets{{?name,label}}"
    if draft["upload_url"] != expected:
        raise ValueError("Unexpected release upload endpoint")

def fetch_draft(tag, notes, release_id):
    draft = json.loads(run("gh", "api", f"repos/{REPO}/releases/{release_id}", capture=True))
    check_draft(draft, tag, notes, release_id)
    return draft

def parse_upload_result(output):
    fields = output.strip().split("|")
    if len(fields) == 5:
        try:
            return {"http": int(fields[0]), "sent_bytes": int(fields[1]),
                    "remote_ip": fields[2], "local_ip": fields[3],
                    "elapsed_seconds": float(fields[4])}
        except ValueError:
            pass
    return {"http": 0, "sent_bytes": 0, "remote_ip": "", "local_ip": "",
            "elapsed_seconds": 0.0}

def retryable_upload_error(rc, http):
    return http in (408, 429, 500, 502, 503, 504) or (
        http < 400 and rc in (5, 6, 7, 18, 28, 35, 52, 55, 56, 92, 95))

def curl_upload(path, url, token, progress):
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", token):
        raise ValueError("Invalid GitHub credential format")
    env = dict(os.environ, LC_ALL="C")
    with tempfile.TemporaryDirectory(prefix="volley-upload-") as tmp:
        response = Path(tmp)/"response.json"
        args = ["curl.exe", "--disable", "--config", "-", "--request", "POST",
                "--upload-file", str(path), "--header", "Content-Type: application/octet-stream",
                "--header", "Accept: application/vnd.github+json",
                "--header", "X-GitHub-Api-Version: 2022-11-28",
                "--connect-timeout", "30", "--speed-time", "90", "--speed-limit", "1024",
                "--max-time", "10800", "--progress-meter", "--no-progress-bar",
                "--output", str(response), "--write-out",
                "%{http_code}|%{size_upload}|%{remote_ip}|%{local_ip}|%{time_total}", url]
        with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True, encoding="utf-8",
                              errors="replace", env=env) as proc:
            try:
                proc.stdin.write('header = "Authorization: Bearer ' + token + '"\n')
                proc.stdin.close()
                last = None
                last_report = 0.0
                for line in proc.stderr:
                    meter = parse_upload_meter(line)
                    if meter:
                        now = time.monotonic()
                        if last is None or now - last_report >= 10 or (
                                meter["percent"] == 100 and last["percent"] != 100):
                            progress(meter)
                            last_report = now
                        last = meter
                    elif line.strip().startswith("curl:"):
                        print(line.strip().replace(token, "[redacted]"), flush=True)
                http_code = proc.stdout.read().strip()
                exit_code = proc.wait()
            except BaseException:
                proc.kill()
                proc.wait()
                raise
        info = parse_upload_result(http_code)
        status = " (interim response; upload not confirmed)" if 100 <= info["http"] < 200 else ""
        print(f"TRANSFER {path.name}: sent {info['sent_bytes']:,} / "
              f"{path.stat().st_size:,} bytes in {info['elapsed_seconds']:.1f}s; "
              f"local {info['local_ip'] or '-'} -> remote {info['remote_ip'] or '-'}; "
              f"HTTP {info['http']}{status}, curl={exit_code}", flush=True)
        return exit_code, info["http"]

def upload_missing_assets(publish, tag, notes, expected, progress=None):
    draft = find_release(tag)
    release_id = draft["id"]
    check_draft(draft, tag, notes, release_id)
    verified, _ = inspect_draft_assets(draft["assets"], expected)
    total = sum(size for size, _ in expected.values())
    def confirmed_bytes():
        return sum(expected[name][0] for name in verified)
    print(f"UPLOAD RESUME: {len(verified)}/{len(expected)} assets verified; "
          f"{confirmed_bytes()}/{total} bytes ({100*confirmed_bytes()/total:.1f}%)", flush=True)
    if progress:
        progress.update(confirmed_bytes(), total, f"{len(verified)}/{len(expected)} assets verified")
    token = run("gh", "auth", "token", "--hostname", "github.com", capture=True)
    for index, name in enumerate(expected, 1):
        for attempt in range(1, 4):
            draft = fetch_draft(tag, notes, release_id)
            verified, starters = inspect_draft_assets(draft["assets"], expected)
            if name in verified:
                print(f"VERIFIED {index}/{len(expected)} {name}; "
                      f"{len(verified)}/{len(expected)} files, {confirmed_bytes()}/{total} bytes", flush=True)
                break
            if name in starters:
                print(f"REMOVE EMPTY STARTER {name} (draft only)", flush=True)
                run("gh", "api", "--method", "DELETE", f"repos/{REPO}/releases/assets/{starters[name]}")
            size, _ = expected[name]
            print(f"UPLOAD {index}/{len(expected)} {name}, {size} bytes, attempt {attempt}/3; "
                  f"verified {confirmed_bytes()}/{total} bytes", flush=True)
            url = (f"https://uploads.github.com/repos/{REPO}/releases/{release_id}/assets?"
                   + urllib.parse.urlencode({"name": name}))
            if progress:
                progress.update(confirmed_bytes(), total, f"{name}, attempt {attempt}/3; verified bytes")
            def report(meter):
                print(format_upload_progress(name, index, len(expected),
                                             confirmed_bytes(), size, total, meter), flush=True)
                if progress:
                    transferred = size * min(100, max(0, meter["percent"])) / 100
                    progress.update(min(total, confirmed_bytes() + transferred), total,
                                    f"{name} {meter['percent']}%; {len(verified)}/{len(expected)} verified; "
                                    f"attempt {attempt}/3, ETA {meter['left']}", estimated=True)
            rc, http = curl_upload(publish/name, url, token, report)
            print(f"UPLOAD RESPONSE {name}: curl={rc}, HTTP={http}; verifying remote digest", flush=True)
            draft = fetch_draft(tag, notes, release_id)
            verified, _ = inspect_draft_assets(draft["assets"], expected)
            if name in verified:
                print(f"VERIFIED {name}: {len(verified)}/{len(expected)} files, "
                      f"{confirmed_bytes()}/{total} bytes ({100*confirmed_bytes()/total:.1f}%)", flush=True)
                if progress:
                    progress.update(confirmed_bytes(), total, f"{len(verified)}/{len(expected)} assets verified")
                break
            if progress:
                progress.update(confirmed_bytes(), total, f"{name} not verified; transfer reset")
            transient = retryable_upload_error(rc, http)
            if not transient or attempt == 3:
                raise ValueError(f"Upload not verified: {name}; curl={rc}, HTTP={http}. Resume the draft.")
            delay = 15 * attempt
            print(f"RETRY {name} in {delay}s; verified assets remain untouched", flush=True)
            time.sleep(delay)
    if verified != set(expected):
        raise ValueError("Not all draft assets were verified")

def replace_once(text, pattern, replacement):
    new, count = re.subn(pattern, lambda _: replacement, text)
    if count != 1:
        raise ValueError(f"Template contract changed: {pattern}, count={count}")
    return new

def render_windows_templates(repo, dest, tag, main_size, main_expanded, main_hash,
                             cuda_size, cuda_expanded, cuda_hash):
    shutil.copytree(repo / "scripts/windows-installer" / TEMPLATE, dest, dirs_exist_ok=True)
    for name in ("Volleyball-Studio.iss", "Get-InstallerPayload.ps1", "Start-VolleyballStudio.ps1"):
        path = dest / name
        s = path.read_text(encoding="utf-8-sig")
        s = s.replace(TEMPLATE, tag).replace("1.01.0.0", tag[1:] + ".0.0")
        s = s.replace("AppVersion=1.01", "AppVersion=" + tag[1:])
        s = s.replace("VersionInfoProductTextVersion=1.01", "VersionInfoProductTextVersion=" + tag[1:])
        s = s.replace(f"VolleyballStudio-{tag}-launch", "VolleyballStudio-v1.01-launch")
        s = s.replace(f"VolleyballStudio\\{tag}\\data", r"VolleyballStudio\v1.01\data")
        if name.endswith(".iss"):
            s = replace_once(s, r'#define MainHash "[0-9a-f]{64}"', f'#define MainHash "{main_hash}"')
            s = replace_once(s, r'#define CudaHash "[0-9a-f]{64}"', f'#define CudaHash "{cuda_hash}"')
            s = replace_once(s, r'ExternalSize: \d+; Hash: "\{#MainHash\}"',
                             f'ExternalSize: {main_expanded}; Hash: "{{#MainHash}}"')
            s = replace_once(s, r'ExternalSize: \d+; Hash: "\{#CudaHash\}"',
                             f'ExternalSize: {cuda_expanded}; Hash: "{{#CudaHash}}"')
        elif name == "Get-InstallerPayload.ps1":
            for suffix, size, sha in (("setup-windows-x64", main_size, main_hash),
                                      ("cuda-x64", cuda_size, cuda_hash)):
                file = f"Volleyball-Studio-{tag}-{suffix}.zip"
                s = replace_once(s, rf"Name='{re.escape(file)}';Size=\d+L;Hash='[0-9a-f]{{64}}'",
                                 f"Name='{file}';Size={size}L;Hash='{sha}'")
        path.write_text(s, encoding="utf-8-sig")

def model_lock(text, tag, size, sha):
    rows = text.splitlines()
    if sum(r.startswith("models\t") for r in rows) != 1:
        raise ValueError("Expected exactly one models lock entry")
    name = f"Volleyball-Studio-{tag}-models.zip"
    return "\n".join(f"models\t{name}\t{size}\t{sha}\t{URL}/releases/download/{tag}/{name}"
                     if r.startswith("models\t") else r for r in rows) + "\n"

def run(*args, cwd=None, capture=False, env=None, on_line=None):
    cmd = [str(x) for x in args]
    print(">", subprocess.list2cmdline(cmd), flush=True)
    if capture:
        p = subprocess.run(cmd, cwd=cwd, env=env, stdout=subprocess.PIPE,
                           stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace")
        if p.stderr:
            print(p.stderr, end="", flush=True)
        p.check_returncode()
        return p.stdout.strip()
    with subprocess.Popen(cmd, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, encoding="utf-8", errors="replace", bufsize=1) as p:
        try:
            for line in p.stdout:
                print(line, end="", flush=True)
                if on_line:
                    on_line(line.rstrip())
            rc = p.wait()
        except BaseException:
            p.kill()
            p.wait()
            raise
        if rc:
            raise subprocess.CalledProcessError(rc, cmd)

def git(repo, *args):
    return run("git", "-C", repo, *args, capture=True)

def gh(*args, capture=False):
    return run("gh", *args, "--repo", REPO, capture=capture)

def powershell(script, *args, cwd=None, on_line=None):
    return run("powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
               "-File", script, *args, cwd=cwd, on_line=on_line)

def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2)+"\n", encoding="utf-8")

def latest_release():
    value = json.loads(run("gh", "api", f"repos/{REPO}/releases/latest", capture=True))
    if value["draft"] or value["prerelease"]:
        raise ValueError("Previous release is not stable")
    return value["tag_name"]

def remote(repo, name):
    lines = git(repo, "ls-remote", "origin", name).splitlines()
    if len(lines) != 1:
        raise ValueError("Expected unique remote ref: " + name)
    return lines[0].split()[0]

def check_live_idle():
    try:
        with urllib.request.urlopen("http://127.0.0.1:8875/internal/rewrite-status",timeout=3) as response:
            state=json.load(response)
    except urllib.error.URLError as e:
        if isinstance(e.reason,ConnectionRefusedError):
            return
        raise
    if state.get("shutdown_safe") is not True or state.get("active_jobs")!=[]:
        raise ValueError("Live Studio has active work; no GPU packaging tests will be started")

def check_origin(repo):
    origin = git(repo, "remote", "get-url", "origin")
    if origin.rstrip("/").removesuffix(".git").lower() not in (
            URL.lower(), "git@github.com:" + REPO.lower()):
        raise ValueError("Refusing unexpected origin: " + origin)

def check_clean(repo):
    if git(repo, "status", "--porcelain", "--untracked-files=normal"):
        raise ValueError("Use a clean checkout; existing changes are not touched")

def download_asset(previous, name, directory, metadata):
    path = directory / name
    asset = metadata.get(name)
    if not asset or not re.fullmatch(r"sha256:[0-9a-f]{64}", asset.get("digest") or ""):
        raise ValueError("Missing verified dependency asset: " + name)
    if not path.exists():
        gh("release", "download", previous, "--dir", directory, "--pattern", name)
    if path.stat().st_size != asset["size"] or "sha256:"+digest(path) != asset["digest"]:
        raise ValueError("Cached/downloaded dependency mismatch: " + name)
    return path

def build_windows(repo, work, publish, previous, tag, sha, old_main, old_cuda, old_models, compiler, notes, progress=None):
    exe = repo/"rust/target/release/volley-app.exe"
    native_hash = digest(exe)
    names = asset_names(tag)
    main, cuda, models = [publish/n for n in names[3:6]]
    shutil.copyfile(old_cuda, cuda)
    shutil.copyfile(old_models, models)
    if progress:
        progress.update(2, 5, "Runtime and model archives copied; building application ZIP")
    info = {"version":tag,"source_commit":sha,"source_branch":"master","platform":"windows-x64",
            "binary_sha256":native_hash,"dependency_source":previous}
    with zipfile.ZipFile(old_main) as src, zipfile.ZipFile(main, "w", compression=zipfile.ZIP_DEFLATED,
                                                           compresslevel=3, allowZip64=True) as dst:
        if len(src.namelist()) != len(set(src.namelist())) or "volley-app.exe" not in src.namelist():
            raise ValueError("Invalid baseline Windows ZIP")
        for entry in src.infolist():
            n = entry.filename
            if n.startswith("/") or "\\" in n or ".." in Path(n).parts:
                raise ValueError("Invalid ZIP path: "+n)
            if n == "volley-app.exe":
                dst.write(exe,n)
            elif n == "BUILD-INFO.json":
                dst.writestr(n,json.dumps(info,indent=2)+"\n")
            elif n == "RELEASE-NOTES.md":
                dst.writestr(n,notes)
            elif n == "run-studio.cmd":
                dst.writestr(n,re.sub(rb"Volleyball Studio v[0-9]+\.[0-9]+ at",
                                      f"Volleyball Studio {tag} at".encode(),src.read(n)))
            elif n == "setup-runtime.ps1":
                s = re.sub(rb"v[0-9]+\.[0-9]+",tag.encode(),src.read(n))
                dst.writestr(n,s)
            elif entry.is_dir():
                dst.writestr(n,b"")
            else:
                with src.open(entry) as i,dst.open(n,"w") as o:
                    shutil.copyfileobj(i,o,1024*1024)
    if progress:
        progress.update(3, 5, "Application ZIP assembled; validating payload")
    with zipfile.ZipFile(main) as new, zipfile.ZipFile(old_main) as old:
        if new.testzip() is not None or hashlib.sha256(new.read("volley-app.exe")).hexdigest()!=native_hash:
            raise ValueError("Fresh Windows payload failed validation")
        if set(new.namelist())!=set(old.namelist()):
            raise ValueError("Windows payload inventory changed unexpectedly")
        for entry in old.infolist():
            if entry.filename not in ("volley-app.exe","BUILD-INFO.json","RELEASE-NOTES.md","run-studio.cmd","setup-runtime.ps1"):
                after=new.getinfo(entry.filename)
                if (entry.CRC,entry.file_size)!=(after.CRC,after.file_size):
                    raise ValueError("Dependency changed: "+entry.filename)
        expanded=sum(e.file_size for e in new.infolist())
    with zipfile.ZipFile(cuda) as z:
        cuda_expanded=sum(e.file_size for e in z.infolist())
    dest=work/"installer-source"
    render_windows_templates(repo,dest,tag,main.stat().st_size,expanded,digest(main),
                             cuda.stat().st_size,cuda_expanded,digest(cuda))
    if progress:
        progress.update(4, 5, "Payload verified; building and validating installer")
    run(compiler,"/O"+str(publish),"/F"+names[0].removesuffix(".exe"),dest/"Volleyball-Studio.iss")
    powershell(repo/"scripts/ci/test_windows_installer_icon.ps1","-Installer",publish/names[0])
    write_json(work/"BUILD-INFO-windows.json",info)
    return dest

class RangeHandler(http.server.SimpleHTTPRequestHandler):
    def send_head(self):
        path=Path(self.translate_path(self.path))
        range_header=self.headers.get("Range")
        if not range_header:
            return super().send_head()
        match=re.fullmatch(r"bytes=(\d+)-(\d*)",range_header)
        if not match or not path.is_file():
            self.send_error(416)
            return None
        size=path.stat().st_size
        start=int(match[1]); end=min(int(match[2]) if match[2] else size-1,size-1)
        if start>end:
            self.send_error(416); return None
        f=path.open("rb")
        f.seek(start)
        self.remaining=end-start+1
        self.send_response(206)
        self.send_header("Content-Length",str(self.remaining))
        self.send_header("Content-Range",f"bytes {start}-{end}/{size}")
        self.end_headers()
        return f

    def copyfile(self, source, outputfile):
        remaining=getattr(self,"remaining",None)
        if remaining is None:
            return super().copyfile(source,outputfile)
        while remaining:
            data=source.read(min(remaining,1024*1024))
            if not data:
                raise IOError("Truncated range")
            outputfile.write(data)
            remaining-=len(data)

def downloader_test(repo, work, publish, dest, tag):
    from functools import partial
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),partial(RangeHandler,directory=str(publish)))
    thread=threading.Thread(target=server.serve_forever,daemon=True)
    thread.start()
    try:
        helper=work/"test-online-helper.ps1"
        text=(dest/"Get-InstallerPayload.ps1").read_text(encoding="utf-8-sig")
        text=replace_once(text,rf"https://github\.com/{REPO}/releases/download/{tag}/",
                          f"http://127.0.0.1:{server.server_port}/")
        helper.write_text(text,encoding="utf-8-sig")
        powershell(repo/"scripts/ci/test_installer_payload.ps1","-SourceDirectory",publish,
                   "-TestRoot",work/"download-test","-Helper",helper,"-Version",tag,"-FreshDownload")
    finally:
        server.shutdown(); server.server_close(); thread.join()

def wheels(repo, work, model, tag, shared=None):
    cache=work/"linux-cache"
    (cache/"wheels").mkdir(parents=True,exist_ok=True)
    shutil.copyfile(model,cache/model.name)
    for row in (repo/"scripts/linux-installer/runtime.lock.tsv").read_text().splitlines():
        kind,name,size,sha,url=row.split("\t")
        if kind=="models": continue
        path=cache/"wheels"/name
        source=(shared/"wheels"/name) if shared else path
        source.parent.mkdir(parents=True,exist_ok=True)
        if not source.exists():
            temporary=source.with_suffix(source.suffix+".partial")
            run("curl.exe","--fail","--silent","--show-error","--location","--retry","3","--output",temporary,url)
            if temporary.stat().st_size!=int(size) or digest(temporary)!=sha:
                raise ValueError("Linux dependency download hash mismatch: "+name)
            temporary.replace(source)
        if source.stat().st_size!=int(size) or digest(source)!=sha:
            raise ValueError("Linux dependency hash mismatch: "+name)
        if source!=path:
            try: os.link(source,path)
            except OSError: shutil.copyfile(source,path)
    return cache

def checksum_files(publish, tag):
    names=asset_names(tag)
    for out, group in ((names[6],(names[0],names[3],names[4])),
                       (names[7],(names[1],names[5])),(names[8],(names[2],))):
        (publish/out).write_text("".join(f"{digest(publish/n)}  {n}\n" for n in group),
                                 encoding="ascii",newline="\n")

def review_notes(path, develop):
    lines=path.read_text(encoding="utf-8-sig").strip().splitlines()
    if not lines or lines[0]!=f"Reviewed develop: {develop}":
        raise ValueError("First notes line must identify the exact reviewed develop SHA from -Plan")
    notes="\n".join(lines[1:]).strip()
    if "What's new" not in notes or "Compatibility" not in notes:
        raise ValueError("Reviewed notes must include What's new and Compatibility")
    return notes

def ensure_compiler(compiler,work):
    if compiler:
        if not compiler.is_file():
            raise ValueError("ISCC.exe not found")
        return compiler
    tool=work/"innosetup-6.7.4.exe"
    run("curl.exe","--fail","--silent","--show-error","--location","--retry","3","--output",tool,
        "https://github.com/jrsoftware/issrc/releases/download/is-6_7_4/innosetup-6.7.4.exe")
    if digest(tool)!="a549929319f9120716677c685535ca4671e4b937b5fdc87e2585f32d8eb30e8c":
        raise ValueError("Unexpected Inno Setup installer digest")
    dest=work/"inno"
    run("powershell.exe","-NoProfile","-Command",
        "$ErrorActionPreference='Stop'; $s=Get-AuthenticodeSignature -LiteralPath '"+str(tool).replace("'","''")+
        "'; if($s.Status -ne 'Valid' -or $s.SignerCertificate.Subject -notmatch 'Pyrsys'){throw 'Invalid Inno Setup signature'}")
    run(tool,"/VERYSILENT","/SUPPRESSMSGBOXES","/NORESTART","/CURRENTUSER","/PORTABLE","/DIR="+str(dest))
    compiler=dest/"ISCC.exe"
    if not compiler.is_file():
        raise ValueError("Inno Setup portable compiler unavailable")
    return compiler

def record_published_release(candidate, record, tag, final_notes, publish, names):
    record.write_text(f"# Volleyball Studio {tag}\n\n"+final_notes+"\n\n## Published SHA-256\n\n"
                      +"\n".join(f"- {n}: {digest(publish/n)}" for n in names)+"\n",encoding="utf-8")
    git(candidate,"add",str(record.relative_to(candidate)))

def release(repo, tag, work, notes_file, compiler, plan, deployment_root=None, rehearse=False, cache=None, progress=None):
    progress = progress or ReleaseProgress(tag, RELEASE_STAGES[:1] if plan else RELEASE_STAGES[:9] if rehearse else RELEASE_STAGES)
    progress.begin("Preparation")
    check_origin(repo)
    git(repo,"fetch","origin","--tags")
    previous=latest_release()
    if not re.fullmatch(r"v[0-9]+\.[0-9]{2}",previous):
        raise ValueError("Unexpected previous stable release naming; review baseline")
    if tuple(map(int,tag[1:].split(".")))<=tuple(map(int,previous[1:].split("."))):
        raise ValueError("Version must be greater than previous published stable")
    if git(repo,"ls-remote","--tags","origin",f"refs/tags/{tag}"):
        raise ValueError("Tag already exists; never move or replace a release")
    published_develop=remote(repo,"refs/heads/develop")
    develop=git(repo,"rev-parse","HEAD") if rehearse else published_develop
    if rehearse:
        check_clean(repo)
        run("git","-C",repo,"merge-base","--is-ancestor",published_develop,develop)
    master=remote(repo,"refs/heads/master")
    base=git(repo,"rev-parse",previous+"^{commit}")
    run("git","-C",repo,"merge-base","--is-ancestor",base,master)
    run("git","-C",repo,"merge-base","--is-ancestor",master,develop)
    print(f"Previous {previous}: {base}\nDevelop: {develop}\nMaster: {master}")
    print(git(repo,"log","--no-merges","--format=%h %s",f"{base}..{develop}"))
    print(git(repo,"diff","--stat",base,develop))
    print(git(repo,"diff","--name-status",base,develop))
    if plan:
        print("PLAN ONLY: no merge, tag, asset upload or publication.")
        progress.complete()
        return
    if not notes_file or not notes_file.is_file():
        raise ValueError("Supply reviewed English release notes; use -Plan first")
    notes=review_notes(notes_file,develop)
    if not rehearse and git(repo,"diff","--name-only",develop,"--","scripts/release-volley.ps1","scripts/release"):
        raise ValueError("Run the release script from current published develop; local script differs")
    if not rehearse and (not deployment_root or not deployment_root.is_dir()):
        raise ValueError("A clean separate develop deployment clone is required")
    if work.exists():
        raise ValueError("Release work directory exists; preserve evidence and choose a new directory")
    if repo==work or repo in work.parents or (cache and (repo==cache or repo in cache.parents)):
        raise ValueError("Release work and verified dependency cache must be outside the source checkout")
    if git(repo,"diff","--name-only",base,develop,"--","models"):
        raise ValueError("Tracked models changed; update and verify dependency assets before release")
    try:
        os_type=run("docker","info","--format","{{.OSType}}",capture=True)
    except subprocess.CalledProcessError:
        run("docker","desktop","start")
        os_type=run("docker","info","--format","{{.OSType}}",capture=True)
    if os_type!="linux":
        raise ValueError("Docker Desktop must be running in Linux container mode")
    check_live_idle()
    progress.complete()
    progress.begin("Dependencies")
    work.mkdir(parents=True)
    publish=work/"publish";publish.mkdir()
    compiler=ensure_compiler(compiler,work)
    baseline=(cache/previous if cache else work/"baseline");baseline.mkdir(parents=True,exist_ok=True)
    meta=json.loads(gh("release","view",previous,"--json","assets",capture=True))
    assets={a["name"]:a for a in meta["assets"]}
    old_names=asset_names(previous)
    dependency_names = (old_names[3],old_names[4],old_names[5],old_names[0],old_names[1])
    dependencies = []
    for index, name in enumerate(dependency_names):
        progress.update(index, len(dependency_names)+1, f"Verifying dependency {name}")
        dependencies.append(download_asset(previous,name,baseline,assets))
    old_main,old_cuda,old_models,old_exe,old_deb = dependencies
    progress.update(len(dependencies), len(dependency_names)+1, "Checking pinned model lock")
    lock=git(repo,"show",develop+":scripts/linux-installer/runtime.lock.tsv")
    row=next(r.split("\t") for r in lock.splitlines() if r.startswith("models\t"))
    if int(row[2])!=old_models.stat().st_size or row[3]!=digest(old_models):
        raise ValueError("Model archive is not the pinned model lock; refresh dependencies explicitly")
    progress.complete()
    progress.begin("Release candidate")
    candidate=work/"source"
    env=dict(os.environ,GIT_LFS_SKIP_SMUDGE="1")
    run("git","clone","--no-checkout","--origin","origin",repo if rehearse else URL+".git",candidate,env=env)
    if rehearse:
        git(candidate,"remote","set-url","origin",URL+".git")
    run("git","-C",candidate,"checkout","--detach",develop,env=env)
    for field in ("user.name","user.email"):
        git(candidate,"config",field,git(repo,"config",field))
    check_clean(candidate)
    record=candidate/"docs/releases"/f"{tag}.md"
    record.write_text(f"# Volleyball Studio {tag}\n\nPrevious: {previous} ({base}).\n\n"
                      f"Reviewed develop: {develop}.\n\n{notes}\n",encoding="utf-8")
    git(candidate,"add",str(record.relative_to(candidate)))
    if git(candidate,"diff","--cached","--name-only"):
        git(candidate,"commit","-m",f"Подготовить описание релиза {tag}")
    reviewed=git(candidate,"rev-parse","HEAD")
    run("git","-C",candidate,"checkout","--detach",master,env=env)
    git(candidate,"merge","--no-ff","--no-edit",reviewed)
    sha=git(candidate,"rev-parse","HEAD")
    check_clean(candidate)
    if git(candidate,"diff","--name-only",base,sha,"--","models"):
        raise ValueError("Merged model changes require verified refreshed dependencies")
    progress.complete()
    progress.begin("Application tests")
    receipts={}
    def gate_line(line):
        match = re.fullmatch(r"RELEASE_GATE_PROGRESS (\d+)/(\d+) (.+)", line)
        if match:
            progress.update(int(match[1]), int(match[2]), match[3])
    powershell(candidate/"scripts/check-all.ps1","-ReportProgress",cwd=candidate,on_line=gate_line)
    receipts["application"]="PASS"
    progress.complete()
    progress.begin("Merge branches")
    if not rehearse:
        if remote(repo,"refs/heads/master")!=master or remote(repo,"refs/heads/develop")!=develop:
            raise ValueError("Remote changed during verification; no merge pushed")
        git(candidate,"push","--atomic","origin",f"{sha}:refs/heads/master",f"{sha}:refs/heads/develop")
        if remote(repo,"refs/heads/master")!=sha:
            raise ValueError("Published master SHA mismatch")
    else:
        print("REHEARSAL: isolated merged candidate; no branch or tag is pushed.")
    run("git","-C",candidate,"checkout","--detach",sha,env=env)
    check_clean(candidate)
    progress.complete()
    progress.begin("Windows build")
    progress.update(0, 5, "Compiling Windows application")
    run("cargo","build","--release","--offline","--locked","-p","volley-app",cwd=candidate/"rust")
    progress.update(1, 5, "Application compiled; copying verified dependencies")
    dest=build_windows(candidate,work,publish,previous,tag,sha,old_main,old_cuda,old_models,compiler,notes,progress)
    receipts["windows-build"]="PASS"
    progress.complete()
    progress.begin("Windows installer tests")
    progress.update(0, 3, "Clean installation, runtime and uninstall")
    harness=work/"test_windows_installer.ps1"
    harness.write_text((candidate/"scripts/ci/test_windows_installer.ps1").read_text(encoding="utf-8-sig")
                       .replace(TEMPLATE,tag),encoding="utf-8-sig")
    check_live_idle()
    powershell(harness,"-Installer",publish/asset_names(tag)[0],"-TestRoot",work/"win-install-test")
    receipts["windows-install"]="PASS"
    progress.update(1, 3, "Upgrade and data preservation")
    powershell(candidate/"scripts/release/test-windows-upgrade.ps1","-PreviousInstaller",old_exe,
               "-Installer",publish/asset_names(tag)[0],"-TestRoot",work/"win-upgrade-test",
               "-ExpectedHash",digest(candidate/"rust/target/release/volley-app.exe"),"-Version",tag)
    receipts["windows-upgrade"]="PASS"
    progress.update(2, 3, "Fresh and resumed downloads")
    downloader_test(candidate,work,publish,dest,tag)
    receipts["windows-download"]="PASS"
    progress.complete()
    progress.begin("Linux DEB and Snap")
    progress.update(0, 5, "Verifying Linux dependencies")
    model=publish/asset_names(tag)[5]
    wheels(candidate,work,model,tag,cache)
    shutil.copyfile(old_deb,work/"previous.deb")
    (work/"runtime.lock.tsv").write_text(model_lock(
        (candidate/"scripts/linux-installer/runtime.lock.tsv").read_text(),tag,model.stat().st_size,digest(model)),
        encoding="utf-8",newline="\n")
    git(candidate,"archive","--format=tar",f"--output={work/'source.tar'}",sha,
        "rust","scripts","snap","LICENSE")
    image="volley-local-release:"+tag
    progress.update(1, 5, "Building Linux packaging image")
    run("docker","build","-f",candidate/"scripts/release/Dockerfile","-t",image,
        candidate/"scripts/linux-installer")
    check_live_idle()
    progress.update(2, 5, "Building Linux DEB and testing")
    linux_gates = ("linux-build", "linux-install", "snap-package")
    seen_linux = 0
    def linux_line(_line):
        nonlocal seen_linux
        count = sum((work/f"{gate}.pass").is_file() and
                    (work/f"{gate}.pass").read_text().strip() == sha for gate in linux_gates)
        if count > seen_linux:
            seen_linux = count
            progress.update(2+count, 5, f"{count}/3 Linux build, installer and Snap receipts verified")
    run("docker","run","--rm","--gpus","all","--mount",f"type=bind,source={work},target=/out",
        image,"bash","-c","mkdir -p /build/src && tar -xf /out/source.tar -C /build/src && "
        f"bash /build/src/scripts/release/build-linux.sh {tag} {sha} {previous}",on_line=linux_line)
    for gate in ("linux-build","linux-install","snap-package"):
        if (work/f"{gate}.pass").read_text().strip()!=sha:
            raise ValueError("Linux gate receipt mismatch: "+gate)
        receipts[gate]="PASS"
    require_receipts(receipts)
    progress.complete()
    progress.begin("Checksums and evidence")
    checksum_files(publish,tag)
    progress.update(1, 2, "Checksums generated; recording release manifest")
    names=asset_names(tag)
    if sorted(p.name for p in publish.iterdir())!=sorted(names):
        raise ValueError("Unexpected or missing artifacts")
    source_label="local rehearsal candidate (not published)" if rehearse else "master commit"
    final_notes=notes+f"\n\nSource: {source_label} {sha}.\n\n"
    final_notes+=f"Previous release: [{previous}]({URL}/releases/tag/{previous}) ({base}). Reviewed develop: {develop}. [Full changelog]({URL}/compare/{previous}...{tag}).\n\n"
    final_notes+=("Local full application gate, Windows installer/upgrade/uninstall and fresh/range-resume download tests, "
                  "Linux DEB install/CUDA/export/uninstall, Snap packaging and refresh contracts passed. "
                  "GitHub Actions not used. Windows unsigned unless separately signed. Strict native Snap runtime, "
                  "Snap Store promotion and independent real-match accuracy are not certified by these gates.\n")
    final_notes+=("\n## Downloads and installation\n"
                  f"- Windows 11 x64: run {names[0]}; use the application/CUDA ZIPs alongside it for offline setup.\n"
                  f"- Debian/Ubuntu/Mint x86_64: sudo apt install ./{names[1]}. First launch verifies models and runtimes.\n"
                  f"- Local Snap: sudo snap install --dangerous ./{names[2]}. Store channels unchanged.\n")
    final_notes+="\nChecksums: SHA256SUMS-windows.txt, SHA256SUMS-linux.txt and SHA256SUMS-snap.txt.\n"
    final=work/"RELEASE-NOTES.md";final.write_text(final_notes,encoding="utf-8")
    write_json(work/"evidence.json",{"mode":"rehearsal" if rehearse else "release","source_sha":sha,"previous":previous,"previous_sha":base,"reviewed_develop":develop,"gates":receipts,
                                    "assets":{n:digest(publish/n) for n in names}})
    progress.complete()
    if rehearse:
        print("REHEARSAL PASS: all local gates and nine artifacts; no GitHub release or tag created.")
        return
    progress.begin("Tag and draft")
    if remote(repo,"refs/heads/master")!=sha or git(repo,"ls-remote","--tags","origin",f"refs/tags/{tag}"):
        raise ValueError("Master/tag changed before publication")
    git(candidate,"tag","-a",tag,sha,"-m",f"Volleyball Studio {tag}")
    git(candidate,"push","origin",f"refs/tags/{tag}")
    if remote(repo,f"refs/tags/{tag}^{{}}")!=sha:
        raise ValueError("Published tag does not resolve to master source")
    progress.update(1, 2, "Release tag verified; creating draft")
    gh("release","create",tag,"--verify-tag","--draft",
       "--title",f"Volleyball Studio {tag}","--notes-file",final)
    finish_release(repo, tag, work, deployment_root, read_upload_evidence(work, tag), progress)


def check_release_ancestry(repo, candidate, sha, record):
    if remote(repo, "refs/heads/master") != sha:
        raise ValueError("Master no longer equals the frozen release SHA")
    develop = remote(repo, "refs/heads/develop")
    git(candidate, "fetch", "origin", "develop")
    if git(candidate, "rev-parse", "FETCH_HEAD") != develop:
        raise ValueError("Develop changed during release verification")
    run("git", "-C", candidate, "merge-base", "--is-ancestor", sha, develop)
    if git(candidate, "diff", "--name-only", sha, develop, "--", str(record.relative_to(candidate))):
        raise ValueError("Release record changed since the frozen build")
    return develop

def finish_release(repo, tag, work, deployment_root, evidence, progress=None):
    progress = progress or ReleaseProgress(tag)
    check_origin(repo)
    if not deployment_root or not deployment_root.is_dir():
        raise ValueError("A clean separate develop deployment clone is required")
    sha = evidence["source_sha"]
    candidate = work/"source"
    publish = work/"publish"
    record = candidate/"docs/releases"/f"{tag}.md"
    final_notes = (work/"RELEASE-NOTES.md").read_text(encoding="utf-8").strip()
    names = asset_names(tag)
    check_origin(candidate)
    check_clean(candidate)
    if git(candidate, "rev-parse", "HEAD") != sha:
        raise ValueError("Saved release checkout differs from the frozen source")
    if remote(repo, f"refs/tags/{tag}^{{}}") != sha:
        raise ValueError("Release tag differs from the frozen source")
    if latest_release() != evidence["previous"]:
        raise ValueError("Previous stable release changed; do not overwrite a publication")
    if git(candidate, "rev-parse", evidence["previous"]+"^{commit}") != evidence["previous_sha"]:
        raise ValueError("Previous release source changed")
    run("git", "-C", candidate, "merge-base", "--is-ancestor", evidence["reviewed_develop"], sha)
    record_prefix = (f"# Volleyball Studio {tag}\n\nPrevious: {evidence['previous']} "
                     f"({evidence['previous_sha']}).\n\nReviewed develop: {evidence['reviewed_develop']}.\n\n")
    reviewed_record = record.read_text(encoding="utf-8")
    if not reviewed_record.startswith(record_prefix):
        raise ValueError("Saved release record does not match reviewed evidence")
    if not final_notes.startswith(reviewed_record[len(record_prefix):].strip()
                                  + f"\n\nSource: master commit {sha}."):
        raise ValueError("Saved release notes do not match reviewed source")
    for gate in ("linux-build", "linux-install", "snap-package"):
        if (work/f"{gate}.pass").read_text().strip() != sha:
            raise ValueError("Saved Linux receipt mismatch: " + gate)
    info = json.loads((work/"BUILD-INFO-windows.json").read_text(encoding="utf-8"))
    with zipfile.ZipFile(publish/names[3]) as archive:
        if (info["version"] != tag or info["source_commit"] != sha
                or json.loads(archive.read("BUILD-INFO.json")) != info):
            raise ValueError("Windows provenance does not match the frozen release")
    check_release_ancestry(repo, candidate, sha, record)
    expected = {name: ((publish/name).stat().st_size, evidence["assets"][name]) for name in names}
    draft_metadata = find_release(tag)
    check_draft(draft_metadata, tag, final_notes, draft_metadata["id"])
    inspect_draft_assets(draft_metadata["assets"], expected)
    if progress.current is None:
        progress.restore_before("Tag and draft")
        progress.begin("Tag and draft")
    progress.complete()
    progress.begin("Upload artifacts")
    upload_missing_assets(publish, tag, final_notes, expected, progress)
    draft=json.loads(gh("release","view",tag,"--json","tagName,isDraft,assets,body",capture=True))
    if not draft["isDraft"] or draft["tagName"]!=tag or normalized_notes(draft["body"])!=normalized_notes(final_notes):
        raise ValueError("Draft metadata mismatch")
    verify_assets(publish,names,draft["assets"])
    progress.complete()
    progress.begin("Publish and verify")
    check_release_ancestry(repo, candidate, sha, record)
    if remote(repo,f"refs/tags/{tag}^{{}}")!=sha or latest_release()!=evidence["previous"]:
        raise ValueError("Release lineage changed before publication")
    gh("release","edit",tag,"--draft=false","--prerelease=false","--latest")
    try:
        result=json.loads(gh("release","view",tag,"--json","tagName,isDraft,isPrerelease,assets,body,url",capture=True))
        verify_assets(publish,names,result["assets"])
        if result["isDraft"] or result["isPrerelease"] or result["tagName"]!=tag or normalized_notes(result["body"])!=normalized_notes(final_notes) or latest_release()!=tag or remote(repo,f"refs/tags/{tag}^{{}}")!=sha:
            raise ValueError("Stable publication read-back failed")
        progress.update(1, 4, "Stable release and remote checksums verified")
        for index, name in enumerate(names[3:6], 2):
            code=run("curl.exe","--fail","--silent","--show-error","--location","--range","0-0",
                "--max-filesize","1","--output",work/"range-probe.bin","--write-out","%{http_code}",
                f"{URL}/releases/download/{tag}/{name}",capture=True)
            if code!="206" or (work/"range-probe.bin").stat().st_size!=1:
                raise ValueError("Public online installer range probe failed: "+name)
            progress.update(index, 4, f"Public range download verified: {name}")
    except Exception:
        gh("release","edit",tag,"--draft=true","--latest=false")
        raise
    print("PUBLISHED "+result["url"],flush=True)
    progress.complete()
    progress.begin("Record release")
    develop = check_release_ancestry(repo, candidate, sha, record)
    git(candidate, "merge", "--ff-only", develop)
    record_published_release(candidate, record, tag, final_notes, publish, names)
    git(candidate,"commit","-m",f"Зафиксировать опубликованный релиз {tag}")
    git(candidate,"push","origin","HEAD:refs/heads/develop")
    progress.complete()
    progress.begin("Deploy Studio")
    powershell(candidate/"scripts/deploy-volley-queue.ps1","-DeploymentRoot",deployment_root,cwd=candidate)
    progress.complete()

def resume_release(repo, tag, work, deployment_root, progress=None):
    progress = progress or ReleaseProgress(tag)
    check_origin(repo)
    git(repo, "fetch", "origin", "--tags")
    develop = remote(repo, "refs/heads/develop")
    if git(repo, "diff", "--name-only", develop, "--", "scripts/release-volley.ps1", "scripts/release"):
        raise ValueError("Run resume from current published develop; local script differs")
    print("RESUME: validating saved release evidence and frozen artifacts", flush=True)
    finish_release(repo, tag, work, deployment_root, read_upload_evidence(work, tag), progress)


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("--version",required=True)
    parser.add_argument("--repo",type=Path,required=True)
    parser.add_argument("--work",type=Path,required=True)
    parser.add_argument("--notes",type=Path)
    parser.add_argument("--compiler",type=Path)
    parser.add_argument("--deployment-root",type=Path)
    parser.add_argument("--plan",action="store_true")
    parser.add_argument("--rehearse",action="store_true")
    parser.add_argument("--resume",action="store_true")
    parser.add_argument("--cache",type=Path)
    parser.add_argument("--log-file",type=Path)
    args=parser.parse_args()
    if args.resume and (args.plan or args.rehearse):
        parser.error("--resume cannot be combined with --plan or --rehearse")
    if args.log_file:
        with args.log_file.open("x", encoding="utf-8", buffering=1) as log:
            with redirect_stdout(ReleaseLog(sys.stdout, log)), redirect_stderr(ReleaseLog(sys.stderr, log)):
                execute_release(args)
    else:
        execute_release(args)

def execute_release(args):
    tag = version_tag(args.version)
    progress = ReleaseProgress(tag, RELEASE_STAGES[:1] if args.plan else RELEASE_STAGES[:9] if args.rehearse else RELEASE_STAGES)
    try:
        if args.resume:
            resume_release(args.repo.resolve(),tag,args.work.resolve(),
                           args.deployment_root.resolve() if args.deployment_root else None,progress)
        else:
            release(args.repo.resolve(),tag,args.work.resolve(),
                    args.notes.resolve() if args.notes else None,args.compiler.resolve() if args.compiler else None,args.plan,args.deployment_root.resolve() if args.deployment_root else None,args.rehearse,args.cache.resolve() if args.cache else None,progress)
    except BaseException as exc:
        progress.fail(str(exc))
        raise

if __name__=="__main__":
    main()
