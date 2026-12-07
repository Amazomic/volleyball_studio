import argparse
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
import urllib.error
import urllib.request
import zipfile

REPO = "Amazomic/volleyball_studio"
URL = f"https://github.com/{REPO}"
REQUIRED_GATES = ("application", "windows-build", "windows-install", "windows-upgrade",
                  "windows-download", "linux-build", "linux-install", "snap-package")
TEMPLATE = "v1.01"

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

def run(*args, cwd=None, capture=False, env=None):
    cmd = [str(x) for x in args]
    print(">", subprocess.list2cmdline(cmd), flush=True)
    p = subprocess.run(cmd, cwd=cwd, env=env, check=True,
                       stdout=subprocess.PIPE if capture else None,
                       text=True, encoding="utf-8", errors="replace")
    return p.stdout.strip() if capture else None

def git(repo, *args):
    return run("git", "-C", repo, *args, capture=True)

def gh(*args, capture=False):
    return run("gh", *args, "--repo", REPO, capture=capture)

def powershell(script, *args, cwd=None):
    return run("powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
               "-File", script, *args, cwd=cwd)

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

def build_windows(repo, work, publish, previous, tag, sha, old_main, old_cuda, old_models, compiler, notes):
    exe = repo/"rust/target/release/volley-app.exe"
    native_hash = digest(exe)
    names = asset_names(tag)
    main, cuda, models = [publish/n for n in names[3:6]]
    shutil.copyfile(old_cuda, cuda)
    shutil.copyfile(old_models, models)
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

def release(repo, tag, work, notes_file, compiler, plan, deployment_root=None, rehearse=False, cache=None):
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
    print(git(repo,"diff",base,develop,"--","docs/RUST_MIGRATION.md"))
    if plan:
        print("PLAN ONLY: no merge, tag, asset upload or publication.")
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
    work.mkdir(parents=True)
    publish=work/"publish";publish.mkdir()
    compiler=ensure_compiler(compiler,work)
    baseline=(cache/previous if cache else work/"baseline");baseline.mkdir(parents=True,exist_ok=True)
    meta=json.loads(gh("release","view",previous,"--json","assets",capture=True))
    assets={a["name"]:a for a in meta["assets"]}
    old_names=asset_names(previous)
    old_main,old_cuda,old_models,old_exe,old_deb=[download_asset(previous,n,baseline,assets)
             for n in (old_names[3],old_names[4],old_names[5],old_names[0],old_names[1])]
    lock=git(repo,"show",develop+":scripts/linux-installer/runtime.lock.tsv")
    row=next(r.split("\t") for r in lock.splitlines() if r.startswith("models\t"))
    if int(row[2])!=old_models.stat().st_size or row[3]!=digest(old_models):
        raise ValueError("Model archive is not the pinned model lock; refresh dependencies explicitly")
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
    receipts={}
    powershell(candidate/"scripts/check-all.ps1",cwd=candidate)
    receipts["application"]="PASS"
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
    run("cargo","build","--release","--offline","--locked","-p","volley-app",cwd=candidate/"rust")
    dest=build_windows(candidate,work,publish,previous,tag,sha,old_main,old_cuda,old_models,compiler,notes)
    receipts["windows-build"]="PASS"
    harness=work/"test_windows_installer.ps1"
    harness.write_text((candidate/"scripts/ci/test_windows_installer.ps1").read_text(encoding="utf-8-sig")
                       .replace(TEMPLATE,tag),encoding="utf-8-sig")
    check_live_idle()
    powershell(harness,"-Installer",publish/asset_names(tag)[0],"-TestRoot",work/"win-install-test")
    receipts["windows-install"]="PASS"
    powershell(candidate/"scripts/release/test-windows-upgrade.ps1","-PreviousInstaller",old_exe,
               "-Installer",publish/asset_names(tag)[0],"-TestRoot",work/"win-upgrade-test",
               "-ExpectedHash",digest(candidate/"rust/target/release/volley-app.exe"),"-Version",tag)
    receipts["windows-upgrade"]="PASS"
    downloader_test(candidate,work,publish,dest,tag)
    receipts["windows-download"]="PASS"
    model=publish/asset_names(tag)[5]
    wheels(candidate,work,model,tag,cache)
    shutil.copyfile(old_deb,work/"previous.deb")
    (work/"runtime.lock.tsv").write_text(model_lock(
        (candidate/"scripts/linux-installer/runtime.lock.tsv").read_text(),tag,model.stat().st_size,digest(model)),
        encoding="utf-8",newline="\n")
    git(candidate,"archive","--format=tar",f"--output={work/'source.tar'}",sha,
        "rust","scripts","snap","LICENSE")
    image="volley-local-release:"+tag
    run("docker","build","-f",candidate/"scripts/release/Dockerfile","-t",image,
        candidate/"scripts/linux-installer")
    check_live_idle()
    run("docker","run","--rm","--gpus","all","--mount",f"type=bind,source={work},target=/out",
        image,"bash","-c","mkdir -p /build/src && tar -xf /out/source.tar -C /build/src && "
        f"bash /build/src/scripts/release/build-linux.sh {tag} {sha} {previous}")
    for gate in ("linux-build","linux-install","snap-package"):
        if (work/f"{gate}.pass").read_text().strip()!=sha:
            raise ValueError("Linux gate receipt mismatch: "+gate)
        receipts[gate]="PASS"
    require_receipts(receipts)
    checksum_files(publish,tag)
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
    if rehearse:
        print("REHEARSAL PASS: all local gates and nine artifacts; no GitHub release or tag created.")
        return
    if remote(repo,"refs/heads/master")!=sha or git(repo,"ls-remote","--tags","origin",f"refs/tags/{tag}"):
        raise ValueError("Master/tag changed before publication")
    git(candidate,"tag","-a",tag,sha,"-m",f"Volleyball Studio {tag}")
    git(candidate,"push","origin",f"refs/tags/{tag}")
    if remote(repo,f"refs/tags/{tag}^{{}}")!=sha:
        raise ValueError("Published tag does not resolve to master source")
    gh("release","create",tag,*[publish/n for n in names],"--verify-tag","--draft",
       "--title",f"Volleyball Studio {tag}","--notes-file",final)
    draft=json.loads(gh("release","view",tag,"--json","tagName,isDraft,assets,body",capture=True))
    if not draft["isDraft"] or draft["tagName"]!=tag or draft["body"].strip()!=final_notes.strip():
        raise ValueError("Draft metadata mismatch")
    verify_assets(publish,names,draft["assets"])
    gh("release","edit",tag,"--draft=false","--prerelease=false","--latest")
    result=json.loads(gh("release","view",tag,"--json","tagName,isDraft,isPrerelease,assets,body,url",capture=True))
    verify_assets(publish,names,result["assets"])
    if result["isDraft"] or result["isPrerelease"] or result["tagName"]!=tag or result["body"].strip()!=final_notes.strip() or latest_release()!=tag or remote(repo,f"refs/tags/{tag}^{{}}")!=sha:
        raise ValueError("Stable publication read-back failed")
    try:
        for name in names[3:6]:
            code=run("curl.exe","--fail","--silent","--show-error","--location","--range","0-0",
                "--max-filesize","1","--output",work/"range-probe.bin","--write-out","%{http_code}",
                f"{URL}/releases/download/{tag}/{name}",capture=True)
            if code!="206" or (work/"range-probe.bin").stat().st_size!=1:
                raise ValueError("Public online installer range probe failed: "+name)
    except Exception:
        gh("release","edit",tag,"--draft=true","--latest=false")
        raise
    print("PUBLISHED "+result["url"],flush=True)
    record.write_text(f"# Volleyball Studio {tag}\n\n"+final_notes+"\n\n## Published SHA-256\n\n"
                      +"\n".join(f"- {n}: {digest(publish/n)}" for n in names)+"\n",encoding="utf-8")
    journal=candidate/"docs/RUST_MIGRATION.md"
    with journal.open("a",encoding="utf-8") as f:
        f.write(f"\n\n### {tag} — stable local release\n\n"
                f"- Published master {sha}; local application, Windows install/upgrade/downloader, "
                f"Linux DEB install/CUDA/export and Snap package gates passed. "
                f"See [release record](releases/{tag}.md). GitHub Actions not used. "
                "Strict native Snap runtime and Store promotion not certified.\n")
    git(candidate,"add",str(record.relative_to(candidate)),"docs/RUST_MIGRATION.md")
    git(candidate,"commit","-m",f"Зафиксировать опубликованный релиз {tag}")
    git(candidate,"push","origin","HEAD:refs/heads/develop")
    powershell(candidate/"scripts/deploy-volley-queue.ps1","-DeploymentRoot",deployment_root,cwd=candidate)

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
    parser.add_argument("--cache",type=Path)
    args=parser.parse_args()
    release(args.repo.resolve(),version_tag(args.version),args.work.resolve(),
            args.notes.resolve() if args.notes else None,args.compiler.resolve() if args.compiler else None,args.plan,args.deployment_root.resolve() if args.deployment_root else None,args.rehearse,args.cache.resolve() if args.cache else None)

if __name__=="__main__":
    main()