import assert from "node:assert/strict";
import {readFileSync,writeFileSync,mkdtempSync,rmSync,existsSync} from "node:fs";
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
assert.ok(browser,"Set VOLLEY_TEST_BROWSER to a Chromium browser executable");
const root=new URL("../../rust/volley-app/static/",import.meta.url);
const css=readFileSync(new URL("studio.css",root),"utf8");
const html=readFileSync(new URL("studio.html",root),"utf8")
  .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi,"")
  .replace(/<link\b[^>]*rel="stylesheet"[^>]*>/i,()=>"<style>"+css+"</style>");
const dir=mkdtempSync(join(tmpdir(),"volley-player-transfer-"));
const file=join(dir,"fixture.html");
writeFileSync(file,html);
const processHandle=spawn(browser,["--headless=new","--disable-gpu","--no-first-run","--no-default-browser-check",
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
    try{if(await evaluate('document.readyState==="complete"&&!!document.querySelector("#studio-preview-view")'))break;}catch{}
    await delay(100);
  }
  await evaluate("document.fonts.ready.then(()=>true)");

  const source=readFileSync(new URL("studio_tracks.js",root),"utf8");
  const block=source.slice(source.indexOf("    const transferTools=node"),source.indexOf("    const refreshReferences=node"));
  assert.ok(block.includes("heading.append(title,transferTools,picker)"));
  await evaluate(`(()=>{const view=document.querySelector("#studio-players-view");for(const child of view.parentElement.children)if(child!==view)child.classList.add("hidden");view.classList.remove("hidden");const node=(tag,klass,text)=>{const n=document.createElement(tag);if(klass)n.className=klass;if(text!==undefined)n.textContent=text;return n};
  const layout=node("div","players-workspace-layout"),main=node("div","players-gallery-column"),sidebar=node("aside","players-sidebar-column"),heading=node("div","players-sidebar-heading"),title=node("h3","","Игроки проекта"),add=node("button","players-sidebar-add","+"),picker=node("div","players-sidebar-picker");picker.hidden=true;view.replaceChildren(layout);layout.append(main,sidebar);sidebar.append(heading);window.events=[];const uiText=String,note=s=>window.events.push(s),loadLibraryRoster=async()=>window.events.push("reload");window.alert=s=>window.events.push(s);window.VolleyballStudioActivity={fetch:async(url,opts)=>{window.events.push([url,opts.method||"GET",opts.body?.name||""]);return {ok:true,blob:async()=>new Blob(["zip"]),json:async()=>({added:1,imported:1})}}};HTMLAnchorElement.prototype.click=function(){window.events.push(this.download)};HTMLInputElement.prototype.click=function(){window.events.push("picker")};`+block+`window.testTransfer=async()=>{exportPlayers.click();await new Promise(r=>setTimeout(r,20));importPlayers.click();const dt=new DataTransfer();dt.items.add(new File(["zip"],"fixture.zip",{type:"application/zip"}));importFile.files=dt.files;importFile.dispatchEvent(new Event("change"));await new Promise(r=>setTimeout(r,20));return window.events;};})()`);
  for(const [width,height] of [[1920,1080],[1440,900],[800,900],[480,812]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
    const result=await evaluate(`(()=>{const head=document.querySelector(".players-sidebar-heading"),buttons=[...head.querySelectorAll("button")],r=head.getBoundingClientRect(),b=buttons.map(n=>n.getBoundingClientRect());return {count:b.length,icons:head.querySelectorAll("svg").length,hidden:getComputedStyle(head.querySelector("input")).display==="none",inside:b.every(x=>x.left>=r.left-1&&x.right<=r.right+1&&x.width===30&&x.height===30),adjacent:b.slice(1).every((x,i)=>Math.abs(x.left-b[i].right-4)<1),center:b.every(x=>Math.abs(x.top-b[0].top)<1)}})()`);
    assert.deepEqual(result,{count:3,icons:2,hidden:true,inside:true,adjacent:true,center:true},String(width)+JSON.stringify(result));console.log(width,height,"PASS");
  }
  const hoverBefore=await evaluate(`(()=>{const head=document.querySelector(".players-sidebar-heading"),refresh=document.createElement("button");refresh.className="players-sidebar-refresh";refresh.textContent="Обновить признаки";head.after(refresh);const buttons=[...head.querySelectorAll("button")];return {gap:refresh.getBoundingClientRect().top-head.getBoundingClientRect().bottom,buttons:buttons.map(b=>{const r=b.getBoundingClientRect(),s=getComputedStyle(b);return {x:r.x+r.width/2,y:r.y+r.height/2,background:s.backgroundColor,border:s.borderColor,duration:s.transitionDuration}})}})()`);
  assert.equal(hoverBefore.gap,8,"Only an 8px bottom gap below the heading");
  for(const b of hoverBefore.buttons){
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:b.x,y:b.y});
    await delay(230);
    const hover=await evaluate(`(()=>{const b=document.querySelector(".players-sidebar-add:hover"),s=b&&getComputedStyle(b);return s&&{background:s.backgroundColor,border:s.borderColor,duration:s.transitionDuration}})()`);
    assert.ok(hover,"Pointer is over the button");
    assert.notEqual(hover.background,b.background);
    assert.notEqual(hover.border,b.border);
    assert.match(hover.duration,/0\.18s/);
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:1,y:1});
    await delay(200);
  }
  const events=await evaluate("window.testTransfer()");
  assert.deepEqual(events,[["/api/players/library/export","GET",""],"volley-players.zip","picker",["/api/players/library/import","POST","fixture.zip"],"reload","Импортировано игроков: 1. Новых: 1."]);
  console.log("Player library export/download and import/file picker/refresh: PASS");
}finally{
  ws?.close();
  processHandle.kill();
  await delay(300);
  try{rmSync(dir,{recursive:true,force:true,maxRetries:3,retryDelay:100});}catch{}
}
