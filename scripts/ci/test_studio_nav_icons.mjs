import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
const html=readFileSync(new URL("../../rust/volley-app/static/studio.html",import.meta.url),"utf8");
const css=readFileSync(new URL("../../rust/volley-app/static/studio.css",import.meta.url),"utf8");
const tabs=readFileSync(new URL("../../rust/volley-app/static/studio_tabs.js",import.meta.url),"utf8");
for(const name of ["analysis","players","preview","report","montage"]){
  const row=html.match(new RegExp('<a id="studio-nav-'+name+'"[^>]*>(.*?)</a>'))?.[1]??"";
  assert.match(row,/<svg class="studio-nav-icon" viewBox="0 0 24 24"[^>]*aria-hidden="true"[^>]*focusable="false"/,name);
  assert.match(row,/stroke="currentColor"/,name);
}
assert.match(css,/\.menu a \.studio-nav-icon\{[^}]*width:19px;[^}]*height:19px/);
for(const part of ["base","detail","accent"]){
  assert.match(css,new RegExp("\\.menu a\\.active \\.studio-nav-icon \\.nav-"+part+"\\{color:#[0-9a-f]{6}\\}"));
}
assert.doesNotMatch(css,/\.menu a\.active \.studio-nav-icon\{color:/);
assert.match(tabs,/nav\.classList\.toggle\("active",active\)/);
console.log("PASS: five SVG navigation icons, fixed size and active color");

import {writeFileSync,mkdtempSync,rmSync,existsSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {pathToFileURL} from "node:url";
import {spawn} from "node:child_process";
import {setTimeout as delay} from "node:timers/promises";
const browser=process.env.VOLLEY_TEST_BROWSER||[
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
  "/usr/bin/chromium","/usr/bin/google-chrome"
].find(existsSync);
assert.ok(browser,"Chromium browser is required");
const dir=mkdtempSync(join(tmpdir(),"volley-nav-icons-"));
const file=join(dir,"fixture.html");
writeFileSync(file,html.replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi,"")
  .replace(/<link\b[^>]*rel="stylesheet"[^>]*>/i,()=>"<style>"+css+"</style>"));
const proc=spawn(browser,["--headless=new","--disable-gpu","--no-first-run","--no-default-browser-check",
  "--remote-debugging-port=0","--user-data-dir="+dir,pathToFileURL(file).href],{stdio:"ignore"});
let ws;
try{
  const portFile=join(dir,"DevToolsActivePort");
  for(let i=0;i<100&&!existsSync(portFile);i++)await delay(100);
  assert.ok(existsSync(portFile),"Browser did not start");
  const port=readFileSync(portFile,"utf8").split(/\r?\n/)[0];
  const pages=await (await fetch("http://127.0.0.1:"+port+"/json/list")).json();
  ws=new WebSocket(pages.find(p=>p.type==="page").webSocketDebuggerUrl);
  await new Promise((resolve,reject)=>{ws.addEventListener("open",resolve,{once:true});ws.addEventListener("error",reject,{once:true});});
  let id=0;
  const pending=new Map();
  ws.addEventListener("message",e=>{const m=JSON.parse(e.data);if(m.id&&pending.has(m.id)){const {resolve,reject}=pending.get(m.id);pending.delete(m.id);m.error?reject(Error(m.error.message)):resolve(m.result);}});
  const call=(method,params={})=>new Promise((resolve,reject)=>{const key=++id;pending.set(key,{resolve,reject});ws.send(JSON.stringify({id:key,method,params}));});
  const evaluate=async(expression)=>{const r=await call("Runtime.evaluate",{expression,returnByValue:true,awaitPromise:true});if(r.exceptionDetails)throw Error(JSON.stringify(r.exceptionDetails));return r.result.value;};
  await call("Page.navigate",{url:pathToFileURL(file).href});
  for(let i=0;i<50;i++){
    try{if(await evaluate('document.readyState==="complete"&&!!document.querySelector(".menu .studio-nav-icon")'))break;}catch{}
    await delay(100);
  }
  for(const theme of ["dark","light"]){
    await evaluate("document.body.dataset.uiTheme="+JSON.stringify(theme));
    for(const [width,height] of [[1440,900],[1920,1080],[800,900],[480,812]]){
      await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
      const states=await evaluate("("+(()=>{
        const links=[...document.querySelectorAll(".menu a")];
        return links.map(selected=>{
          for(const link of links)link.classList.toggle("active",link===selected);
          return links.map(link=>{
            const icon=link.querySelector("svg"),r=icon.getBoundingClientRect();
            const colors=[...new Set([...icon.querySelectorAll("path,rect,circle")].flatMap(part=>{
              const style=getComputedStyle(part);
              return [style.stroke,style.fill].filter(color=>color!=="none");
            }))];
            return {active:link===selected,colors,parent:getComputedStyle(link).color,width:r.width,height:r.height};
          });
        });
      })+")()");
      for(const state of states){
        assert.equal(state.filter(row=>row.colors.length===3).length,1);
        for(const row of state){
          assert.equal(row.width,19);assert.equal(row.height,19);
          if(row.active)assert.equal(row.colors.length,3);
          else assert.deepEqual(row.colors,[row.parent]);
        }
      }
    }
  }
  console.log("PASS: each active icon uses three colors; inactive icons stay monochrome in both themes at four viewports");
  if(process.env.VOLLEY_NAV_SCREENSHOT){
    await evaluate('document.body.dataset.uiTheme="dark"');
    await call("Emulation.setDeviceMetricsOverride",{width:1440,height:900,deviceScaleFactor:1,mobile:false});
    const shot=await call("Page.captureScreenshot",{format:"png",clip:{x:0,y:0,width:250,height:460,scale:1}});
    writeFileSync(process.env.VOLLEY_NAV_SCREENSHOT,Buffer.from(shot.data,"base64"));
  }
}finally{
  ws?.close();proc.kill();
  await delay(500);
  rmSync(dir,{recursive:true,force:true,maxRetries:5,retryDelay:200});
}
