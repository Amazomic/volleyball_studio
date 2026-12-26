import assert from "node:assert/strict";
import {spawnSync} from "node:child_process";
import {join,resolve} from "node:path";
import {mkdtempSync,rmSync,writeFileSync,mkdirSync} from "node:fs";
import {tmpdir} from "node:os";
import {execFileSync} from "node:child_process";

const root=resolve(import.meta.dirname,"../..");
const result=spawnSync("powershell.exe",["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-Command",`
$ErrorActionPreference='Stop'
. ./scripts/release/preflight.ps1
$script:starts=0
$script:engine='linux'
function docker {
    $global:LASTEXITCODE=0
    if($args[0] -eq 'desktop'){
        $script:starts++
        if($script:engine -eq 'offline'){$script:engine='linux'}
        return
    }
    if($script:engine -in 'offline','failed'){$global:LASTEXITCODE=1;return}
    $script:engine
}
function nvidia-smi {$global:LASTEXITCODE=0;$script:gpu}
function Assert-Rejected([scriptblock]$Action,[string]$Expected) {
    try{& $Action}catch{if($_.Exception.Message -match $Expected){return};throw}
    throw "Accepted invalid input: $Expected"
}
$script:gpu='GPU-123'
Assert-ReleaseEnvironment
if($script:starts -ne 0){throw 'Running Docker was restarted'}
$script:engine='offline'
Assert-ReleaseEnvironment
if($script:starts -ne 1){throw 'Docker did not start'}
$script:engine='windows'
Assert-Rejected {Assert-ReleaseEnvironment} 'Linux'
$script:engine='failed'
Assert-Rejected {Assert-ReleaseEnvironment} 'Docker'
$script:engine='linux'
$script:gpu=''
Assert-Rejected {Assert-ReleaseEnvironment} 'NVIDIA'
$notes="## What's new"+[char]10+"- Improved ball tracking."+[char]10+"## Compatibility"+[char]10+"Recalculate."
Assert-ReleaseChanges $notes
Assert-Rejected {Assert-ReleaseChanges ($notes.Replace('Improved ball tracking.','abcdef01 fix'))} 'commit'
Assert-Rejected {Assert-ReleaseChanges ($notes.Replace('Improved ball tracking.',''))} 'changes'
Assert-Rejected {Assert-ReleaseChanges ($notes.Replace('## Compatibility','## Other'))} 'Compatibility'
`],{cwd:root,encoding:"utf8",timeout:20000});
assert.equal(result.status,0,result.stderr+result.stdout);
assert.match(result.stdout,/Docker Desktop/);
const fixture=mkdtempSync(join(tmpdir(),"volley-release-notes-"));
try {
  const git=(...args)=>execFileSync("git",args,{cwd:fixture,encoding:"utf8"}).trim();
  const file=join(fixture,"docs/en/releases/v1.04.md");
  mkdirSync(join(fixture,"docs/en/releases"),{recursive:true});
  const body="## What's new\n- Improved ball tracking.\n## Compatibility\nRecalculate.";
  writeFileSync(file,body);
  git("init","-q");
  git("add","docs");
  git("-c","user.name=Fixture","-c","user.email=test@example.invalid","commit","-qm","Changes");
  const sha=git("rev-parse","HEAD");
  const prepare=()=>spawnSync("powershell.exe",["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-Command",
    "$ErrorActionPreference='Stop'; . ./scripts/release/preflight.ps1; Get-ReleaseChanges $env:TEST_NOTES_ROOT v1.04 ''"],
    {cwd:root,env:{...process.env,TEST_NOTES_ROOT:fixture},encoding:"utf8"});
  const reviewed=prepare();
  assert.equal(reviewed.status,0,reviewed.stderr);
  assert.equal(reviewed.stdout.trim().replaceAll("\r\n","\n"),"Reviewed develop: "+sha+"\n\n"+body);
  writeFileSync(file,body.replace("tracking","placement"));
  assert.match(prepare().stderr,/differ from the committed file/);
} finally {
  rmSync(fixture,{recursive:true,force:true});
}
console.log("Release environment checks and functional notes: PASS");
