import assert from "node:assert/strict";
import {readFileSync,mkdirSync,mkdtempSync,rmSync,existsSync,readFileSync as read,writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join,resolve} from "node:path";
import {spawn,spawnSync} from "node:child_process";

const root=resolve(import.meta.dirname,"../..");
const ps=join(root,"scripts","open-volley-studio.ps1");
const text=readFileSync(ps,"utf8");
assert.match(text,/System\.Threading\.Mutex/);
assert.match(text,/WaitOne\(/);
assert.match(text,/origin\/develop/);
assert.match(text,/Get-LiveSha/);
assert.match(text,/\/build/);
assert.match(text,/\/stop/);
assert.match(text,/\/daemon/);
assert.match(text,/Global\\VolleyballStudioDeploy_/);
assert.match(text,/studio-build-commit/);
assert.match(text,/\$ErrorActionPreference="Continue"/);
assert.match(text,/\$exitCode=\$LASTEXITCODE/);
assert.doesNotMatch(text,/Коммит сборки/);
assert.match(text,/finally\s*\{/);
assert.match(text,/function Wait-For-Idle/);
assert.match(text,/shutdown_safe/);
assert.match(text,/active_jobs/);
assert.match(text,/SUPERSEDED:/);
assert.match(text,/\[int\]\$RestartFromPid/);
assert.match(text,/if\(\(Restart-Satisfied\) -and \(Published-Sha\) -eq \$published\)/);
assert.match(text,/if\(\$live -eq \$target -and \(Restart-Satisfied\)\)/);
assert.match(text,/\$deployedPid -eq \$previousPid/);
assert.match(text,/VOLLEY_STUDIO_RESTART_GENERATION/);
assert.match(text,/Invoke-Launcher "\/status"/);
assert.match(text,/if\(\$local -eq \$published -and \(Get-LiveSha\) -eq \$published\)/);
assert.ok(text.indexOf("if($local -eq $published") < text.indexOf("        Wait-For-Idle",text.indexOf("function Invoke-Deployment")),"Already-live SHA must skip before waiting for active jobs");
if(process.platform==="win32"){
  const temp=mkdtempSync(join(tmpdir(),"volley-deploy-rewind-"));
  const origin=join(temp,"origin.git"),source=join(temp,"source"),deployment=join(temp,"deployment");
  const git=(cwd,...args)=>{
    const result=spawnSync("git",args,{cwd,encoding:"utf8",windowsHide:true});
    assert.equal(result.status,0,result.stderr||String(result.error||""));
    return result.stdout.trim();
  };
  const extract=name=>{
    const start=text.indexOf("function "+name);
    const end=text.indexOf("\nfunction ",start+1);
    assert.ok(start>=0&&end>start,name);
    return text.slice(start,end);
  };
  const probe=[
    '$ErrorActionPreference="Stop"',
    '$root=$env:VOLLEY_TEST_DEPLOY_ROOT',
    extract("Git-Text("),extract("Confirm-Checkout {"),extract("Update-Checkout {"),
    'Update-Checkout',
  ].join("\n");
  const sync=()=>spawnSync("powershell.exe",["-NoProfile","-NonInteractive","-EncodedCommand",Buffer.from(probe,"utf16le").toString("base64")],{
    env:{...process.env,VOLLEY_TEST_DEPLOY_ROOT:deployment},encoding:"utf8",windowsHide:true
  });
  const expectSha=sha=>{
    const result=sync();
    assert.equal(result.status,0,result.stderr||String(result.error||""));
    assert.equal(result.stdout.trim(),sha);
    assert.equal(git(deployment,"rev-parse","HEAD"),sha);
    assert.equal(git(deployment,"rev-parse","origin/develop"),sha);
    assert.equal(git(deployment,"branch","--show-current"),"develop");
  };
  try{
    git(temp,"init","--bare","-b","develop",origin);
    git(temp,"init","-b","develop",source);
    git(source,"config","user.name","Studio Test");
    git(source,"config","user.email","studio-test@example.invalid");
    git(source,"config","commit.gpgsign","false");
    git(source,"remote","add","origin",origin);
    writeFileSync(join(source,"start-volley-ui.cmd"),"@echo off\r\n");
    git(source,"add","start-volley-ui.cmd");
    git(source,"commit","-m","Published");
    const published=git(source,"rev-parse","HEAD");
    git(source,"push","origin","develop");
    git(temp,"clone",origin,deployment);
    writeFileSync(join(source,"candidate.txt"),"candidate");
    git(source,"add","candidate.txt");
    git(source,"commit","-m","Candidate");
    const candidate=git(source,"rev-parse","HEAD");
    git(source,"push","origin","develop");
    expectSha(candidate);

    writeFileSync(join(deployment,"runtime.txt"),"runtime");
    git(source,"push","--force","origin",published+":refs/heads/develop");
    expectSha(published);
    assert.equal(existsSync(join(deployment,"candidate.txt")),false);
    assert.equal(read(join(deployment,"runtime.txt"),"utf8"),"runtime");

    git(source,"reset","--keep",published);
    writeFileSync(join(source,"replacement.txt"),"replacement");
    git(source,"add","replacement.txt");
    git(source,"commit","-m","Replacement");
    const replacement=git(source,"rev-parse","HEAD");
    git(deployment,"checkout","-B","develop",candidate);
    git(source,"push","origin","develop");
    writeFileSync(join(deployment,"start-volley-ui.cmd"),"modified");
    const dirty=sync();
    assert.notEqual(dirty.status,0);
    assert.match(dirty.stderr,/uncommitted tracked changes/);
    assert.equal(read(join(deployment,"start-volley-ui.cmd"),"utf8"),"modified");
    git(deployment,"restore","start-volley-ui.cmd");

    writeFileSync(join(deployment,".git","info","exclude"),"replacement.txt\n");
    writeFileSync(join(deployment,"replacement.txt"),"local");
    const collision=sync();
    assert.notEqual(collision.status,0);
    assert.equal(git(deployment,"rev-parse","HEAD"),candidate);
    assert.equal(read(join(deployment,"replacement.txt"),"utf8"),"local");
    rmSync(join(deployment,"replacement.txt"));
    expectSha(replacement);
  }finally{rmSync(temp,{recursive:true,force:true});}
}
if(process.platform==="win32"){
  const launcher=readFileSync(join(root,"scripts","start-volley-rust-dev.ps1"),"utf8");
  const extract=(source,name)=>{
    const start=source.indexOf("function "+name+" {");
    assert.ok(start>=0,name);
    const end=source.indexOf("\nfunction ",start+1);
    assert.ok(end>start,name);
    return source.slice(start,end);
  };
  const probe=[
    '$ErrorActionPreference="Stop"',
    'Add-Type -AssemblyName System.Net.Http',
    extract(text,"Get-LiveSha"),extract(text,"Get-LivePid"),extract(text,"Wait-For-Idle"),extract(launcher,"Read-Status"),
    '$IdleTimeoutSeconds=1; $bindUrl="http://127.0.0.1:1"',
    'function Invoke-WebRequest {throw $script:offline}',
    'function Invoke-RestMethod {throw $script:offline}',
    'foreach($offline in @([System.Net.WebException]::new("offline"),[System.Net.Http.HttpRequestException]::new("offline"))){',
    '  if((Get-LiveSha) -ne "" -or (Get-LivePid) -ne 0 -or $null -ne (Read-Status)){throw "cold start regression"}',
    '  Wait-For-Idle',
    '}',
    '$WorkerId="background"; $IdleTimeoutSeconds=0; $script:checks=0',
    'function Invoke-RestMethod {$script:checks++; [pscustomobject]@{name="Volleyball Studio - development instance";shutdown_safe=($script:checks -gt 2);active_jobs=@()}}',
    'function Start-Sleep {if($script:checks -gt 3){throw "busy loop"}}',
    'Wait-For-Idle',
    'if($script:checks -ne 3){throw "background worker did not wait for idle"}',
    '$offline=[System.InvalidOperationException]::new("unexpected failure")',
    '$caught=$false; try {Get-LiveSha} catch {$caught=$true}; if(-not $caught){throw "unexpected error swallowed"}',
  ].join("\n");
  for(const shell of ["powershell.exe","pwsh.exe"]){
    const result=spawnSync(shell,["-NoProfile","-NonInteractive","-EncodedCommand",Buffer.from(probe,"utf16le").toString("base64")],{encoding:"utf8",windowsHide:true});
    if(shell==="pwsh.exe"&&result.error?.code==="ENOENT"){console.log("NOT TESTED: PowerShell 7 executable not installed");continue;}
    assert.equal(result.status,0,result.stderr||String(result.error||""));
  }
}
if(process.platform==="win32"){
  const start=text.indexOf("function Restart-Satisfied {"),end=text.indexOf("function Invoke-Deployment {",start);
  assert.ok(start>=0&&end>start);
  const probe=text.slice(start,end)+[
    '$ErrorActionPreference="Stop"',
    'function Get-LivePid {return $fakePid}',
    '$RestartFromPid=0; $fakePid=0; if(-not (Restart-Satisfied)){throw "normal deploy"}',
    '$RestartFromPid=41; $fakePid=41; if(Restart-Satisfied){throw "same PID must rebuild"}',
    '$fakePid=0; if(Restart-Satisfied){throw "missing live PID"}',
    '$fakePid=42; if(-not (Restart-Satisfied)){throw "already restarted"}'
  ].join("\n");
  const result=spawnSync("powershell.exe",["-NoProfile","-NonInteractive","-EncodedCommand",Buffer.from(probe,"utf16le").toString("base64")],{encoding:"utf8",windowsHide:true});
  assert.equal(result.status,0,result.stderr);
}
if(process.platform==="win32"){
  const temp=mkdtempSync(join(tmpdir(),"volley-deploy-queue-test-"));
  const trace=join(temp,"trace.txt"),state=join(temp,"state.txt");
  const run=version=>new Promise((done,reject)=>{
    const child=spawn("powershell.exe",[
      "-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-File",ps,
      "-Action","Probe","-DeploymentRoot",join(temp,"fake-deploy"),
      "-ProbeTrace",trace,"-ProbeState",state,"-ProbeVersion",version,
      "-ProbeDelayMilliseconds","170","-LockTimeoutSeconds","15"
    ],{windowsHide:true});
    let stdout="",stderr="";
    child.stdout.on("data",chunk=>stdout+=chunk);
    child.stderr.on("data",chunk=>stderr+=chunk);
    child.on("error",reject);
    child.on("close",code=>code===0?done(stdout):reject(new Error(`exit ${code}: ${stderr} ${stdout}`)));
  });
  try{
    const scripts=join(temp,"scripts"),deployment=join(temp,"fake deploy");
    mkdirSync(scripts);
    const copy=join(scripts,"open-volley-studio.ps1");
    const mocks=[
      'function Confirm-Checkout {}',
      'function Published-Sha {return "candidate"}',
      'function Git-Text {return "previous"}',
      'function Invoke-Launcher($command) {if($command -ne "/status"){throw "unexpected $command"}}',
      'function Invoke-RestMethod { $idle=Test-Path (Join-Path $root "idle"); [pscustomobject]@{name="Volleyball Studio - development instance";shutdown_safe=$idle;active_jobs=@(if(-not $idle){"busy"})} }',
      'function Update-Checkout {Set-Content (Join-Path $root "updated") "candidate"; return "candidate"}',
      'function Get-LiveSha {return "candidate"}'
    ].join("\n");
    writeFileSync(copy,text.replace("function Invoke-Queue {",()=>mocks+"\nfunction Invoke-Queue {"));
    writeFileSync(join(temp,"start-volley-ui.cmd"),read(join(root,"start-volley-ui.cmd")));
    const launcher=read(join(root,"scripts","start-volley-rust-dev.ps1"),"utf8");
    const statusCode='$runtime=Join-Path $env:VOLLEY_TEST_DEPLOY_ROOT ".studio-runtime"\n'+launcher.slice(launcher.indexOf("function Show-LaunchStatus"),launcher.lastIndexOf("switch($Action)"))+"\nShow-LaunchStatus";
    const status=()=>{
      const result=spawnSync("powershell.exe",["-NoProfile","-NonInteractive","-EncodedCommand",Buffer.from(statusCode,"utf16le").toString("base64")],{
        env:{...process.env,VOLLEY_TEST_DEPLOY_ROOT:deployment},encoding:"utf8",windowsHide:true
      });
      assert.equal(result.status,0,result.stderr);
      return result.stdout;
    };
    const queued=spawnSync("cmd.exe",["/d","/c","start-volley-ui.cmd","/deploy",deployment],{cwd:temp,encoding:"utf8",windowsHide:true,timeout:15000});
    assert.equal(queued.status,0,queued.stderr);
    assert.match(queued.stdout,/QUEUED: PID \d+.*busy, jobs=1/);
    const [,pid,log]=queued.stdout.match(/QUEUED: PID (\d+).* LOG (.+)/);
    rmSync(copy);
    try{
      for(let i=0;i<80&&!read(log,"utf8").includes("WAITING: Studio busy");i++)await new Promise(resolve=>setTimeout(resolve,100));
      assert.ok(status().includes("ACTIVE: PID "+pid+" WAITING: Studio busy"));
      assert.equal(existsSync(join(deployment,"updated")),false);
    }finally{
      writeFileSync(join(deployment,"idle"),"");
      for(let i=0;i<100&&!read(log,"utf8").includes("DONE");i++)await new Promise(resolve=>setTimeout(resolve,100));
    }
    assert.match(read(log,"utf8"),/SKIPPED: Studio already serves candidate\s+DONE/);
    assert.match(status(),/No active Studio launch\s+LAST: SKIPPED/);
    await Promise.all(Array.from({length:4},()=>run("v1")));
    let lines=read(trace,"utf8").trim().split(/\r?\n/);
    assert.equal(lines.filter(x=>x==="build:v1").length,1,"Concurrent identical requests must build only once");
    assert.equal(lines.filter(x=>x==="skip:v1").length,3);
    await Promise.all([run("v2"),run("v2")]);
    lines=read(trace,"utf8").trim().split(/\r?\n/);
    assert.equal(lines.filter(x=>x==="build:v2").length,1);
    assert.equal(lines.filter(x=>x==="skip:v2").length,1);
    assert.equal(read(state,"utf8").trim(),"v2");
  }finally{rmSync(temp,{recursive:true,force:true});}
}
if(process.platform==="win32"){
  const temp=mkdtempSync(join(tmpdir(),"volley-daemon-inherit-"));
  try{
    writeFileSync(join(temp,"start-volley-ui.cmd"),'@echo off\r\nstart "" /b powershell.exe -NoProfile -Command Start-Sleep -Seconds 8\r\necho launched\r\n');
    const start=Date.now();
    const elapsed=await new Promise((done,reject)=>{
      const child=spawn("powershell.exe",["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-File",ps,"-Action","LauncherProbe","-DeploymentRoot",temp],{windowsHide:true});
      let output="";
      child.stdout.on("data",chunk=>output+=chunk);
      child.stderr.on("data",chunk=>output+=chunk);
      child.on("error",reject);
      child.on("exit",code=>code===0?done(Date.now()-start):reject(new Error(`exit ${code}: ${output}`)));
    });
    assert.ok(elapsed<5000,`Launcher waited for detached child: ${elapsed}ms`);
    writeFileSync(join(temp,"start-volley-ui.cmd"),'@echo off\r\nexit /b 17\r\n');
    const failed=await new Promise((done,reject)=>{
      const child=spawn("powershell.exe",["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-File",ps,"-Action","LauncherProbe","-DeploymentRoot",temp],{windowsHide:true});
      let output="";
      child.stdout.on("data",chunk=>output+=chunk);
      child.stderr.on("data",chunk=>output+=chunk);
      child.on("error",reject);
      child.on("close",code=>done({code,output}));
    });
    assert.notEqual(failed.code,0);
    assert.match(failed.output,/exit 17/);
  }finally{rmSync(temp,{recursive:true,force:true});}
}
if(process.platform==="win32"){
  const start=text.indexOf("function Restore-Previous(");
  const end=text.indexOf("\ntry{",start);
  const probe=text.slice(start,end)+[
    '$ErrorActionPreference="Stop"',
    '$MaxBuildAttempts=1; $RestartFromPid=0; $RuntimeReadOnly=$false; $RuntimeDataRoot=""; $bindUrl="http://127.0.0.1:8875"; $script:running="previous"; $script:stops=0; $script:rollbackAvailable=$true',
    'function Confirm-Checkout {}',
    'function Published-Sha {return "candidate"}',
    'function Git-Text {return "previous"}',
    'function Get-LiveSha {return $script:running}',
    'function Get-LivePid {if($script:running){return 41}; return 0}',
    'function Wait-For-Idle {}',
    'function Update-Checkout {return "candidate"}',
    'function Get-Rollback($pidBefore) {if($pidBefore -ne 41){throw "wrong rollback PID"}; if(-not $script:rollbackAvailable){throw "rollback unavailable"}; return @{binary="previous.exe";sha="previous";readOnly=$true;dataRoot=$null}}',
    'function Stop-When-Idle {$script:stops++; $script:running=""}',
    'function Invoke-Launcher($command) {if($command -eq "/daemon"){if($env:VOLLEY_STUDIO_ROLLBACK_BINARY -eq "previous.exe" -and $env:VOLLEY_STUDIO_RESTART_READONLY -eq "1"){$script:running="previous"}else{throw "candidate startup failure"}}}',
    '$failed=$false; try{Invoke-Deployment}catch{if($_ -notmatch "candidate startup failure"){throw}; $failed=$true}',
    'if(-not $failed -or $script:running -ne "previous" -or $script:stops -ne 1 -or $env:VOLLEY_STUDIO_ROLLBACK_BINARY){throw "Failed deployment did not restore previous Studio"}',
    '$script:rollbackAvailable=$false; $rejected=$false; try{Invoke-Deployment}catch{if($_ -notmatch "rollback unavailable"){throw}; $rejected=$true}',
    'if(-not $rejected -or $script:running -ne "previous" -or $script:stops -ne 1){throw "Unverified rollback allowed shutdown"}'
  ].join("\n");
  const result=spawnSync("powershell.exe",["-NoProfile","-NonInteractive","-EncodedCommand",Buffer.from(probe,"utf16le").toString("base64")],{encoding:"utf8",windowsHide:true});
  assert.equal(result.status,0,result.stdout+result.stderr);
}
console.log("PASS: deployment queue serializes builds and coalesces duplicate requests");