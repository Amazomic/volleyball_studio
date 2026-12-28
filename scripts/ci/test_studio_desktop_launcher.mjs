import assert from "node:assert/strict";
import {mkdtempSync,readFileSync,rmSync,writeFileSync,mkdirSync} from "node:fs";
import {tmpdir} from "node:os";
import {join,resolve} from "node:path";
import {spawnSync} from "node:child_process";

const root=resolve(import.meta.dirname,"../..");
const cmd=readFileSync(join(root,"start-volley-ui.cmd"),"utf8");
assert.match(cmd,/if "%~1"=="" goto open/);
assert.match(cmd,/:open\s+powershell\.exe[^\n]*open-volley-studio\.ps1/);
assert.ok(cmd.includes('/deploy'));
assert.match(cmd,/if not "%RESULT%"=="0" pause/);
if(process.platform==="win32"){
  const temp=mkdtempSync(join(tmpdir(),"volley-desktop-launch-"));
  try{
    const scripts=join(temp,"scripts");
    mkdirSync(scripts);
    const open=join(scripts,"open-volley-studio.ps1");
    const source=readFileSync(join(root,"scripts","open-volley-studio.ps1"),"utf8");
    const start=source.indexOf("function Invoke-Deployment {");
    const end=source.indexOf("function Invoke-Queue {",start);
    assert.ok(start>0&&end>start);
    const trace=join(temp,"trace.txt");
    writeFileSync(open,source.slice(0,start)+[
      'function Invoke-Deployment {',
      'Add-Content -LiteralPath $env:TEST_TRACE -Value ("queue:"+$root+"|"+$Bind)',
      'if($env:TEST_FAIL -eq "1"){throw "test deployment failure"}',
      '}',''
    ].join("\n")+source.slice(end));
    const wrapper=[
      '$ErrorActionPreference="Stop"',
      'function Start-Process {param([string]$FilePath) Add-Content -LiteralPath $env:TEST_TRACE -Value ("browser:"+$FilePath)}',
      '& $env:TEST_OPEN'
    ].join("\n");
    const run=fail=>spawnSync("powershell.exe",["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-EncodedCommand",Buffer.from(wrapper,"utf16le").toString("base64")],{
      encoding:"utf8",windowsHide:true,env:{...process.env,VOLLEY_STUDIO_DEPLOY_ROOT:join(temp,"obsolete"),TEST_TRACE:trace,TEST_OPEN:open,TEST_FAIL:fail?"1":"0"}
    });
    let result=run(false);
    assert.equal(result.status,0,result.stderr);
    assert.deepEqual(readFileSync(trace,"utf8").trim().split(/\r?\n/),["queue:"+join(temp,".studio","deploy")+"|127.0.0.1:8875","browser:http://127.0.0.1:8875/studio"]);
    writeFileSync(trace,"");
    result=run(true);
    assert.notEqual(result.status,0);
    assert.match(result.stderr,/test deployment failure/);
    assert.deepEqual(readFileSync(trace,"utf8").trim().split(/\r?\n/),["queue:"+join(temp,".studio","deploy")+"|127.0.0.1:8875"]);
  }finally{rmSync(temp,{recursive:true,force:true});}
}
console.log("PASS: desktop launcher opens browser only after successful queued deployment");