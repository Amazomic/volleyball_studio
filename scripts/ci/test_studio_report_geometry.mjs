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
const dir=mkdtempSync(join(tmpdir(),"volley-report-geometry-"));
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
    try{if(await evaluate('document.readyState==="complete"&&!!document.querySelector("#studio-report-view")'))break;}catch{}
    await delay(100);
  }
  await evaluate("document.fonts.ready.then(()=>true)");
  const setup=()=>{
    const report=document.querySelector("#studio-report-view");
    for(const child of report.parentElement.children)if(child!==report&& !child.matches(".footer"))child.classList.add("hidden");
    report.classList.remove("hidden");
    const summary=document.querySelector("#studio-stats-summary");
    summary.classList.remove("hidden");
    ["66","322","10:40","23.2 с","9.7 с","16","5.5"].forEach((value,i)=>summary.children[i].querySelector("strong").textContent=value);
    document.querySelector("#studio-stats-status").textContent="";
    const card='<article class="report-player-card"><div class="report-player-header"><div class="report-player-identity"><h4 class="report-player-name">Александр</h4></div><button class="report-player-avatar">А</button><div class="report-player-touch-count"><strong>53</strong><span>Всего касаний</span></div></div><div class="report-player-metrics">'+["Атаки","Подачи","Блоки","Приёмов снизу","Верхних передач","Не определён"].map((s,i)=>'<div class="report-player-metric report-action-'+["attack","serve","block","dig","overhead_pass","unknown"][i]+'"><span>'+s+'</span><strong>12</strong></div>').join("")+'</div><div class="report-player-footer"><div class="report-player-wins"><span>Побед команды в розыгрышах</span><div class="report-win-counts"><strong>22</strong><span class="report-win-contribution" title="Победные касания"><span>из них</span><b>3</b><span>от касания игрока</span></span></div></div><div class="report-player-distance"><span>Дистанция</span><strong>≈ 1 234 м</strong></div></div></article>';
    window.fixtureCard=card;
    document.querySelector("#studio-stats-players").innerHTML=card.repeat(6);
  };
  await evaluate("("+setup+")()");
  for(const [width,height,columns] of [[1920,1080,3],[1440,900,3],[1280,720,3],[800,900,1],[480,812,1]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
    const result=await evaluate(`(()=>{const cards=[...document.querySelectorAll(".report-player-card")].map(e=>e.getBoundingClientRect());const summary=[...document.querySelectorAll(".report-summary>div")].map(e=>e.getBoundingClientRect());const content=document.querySelector(".content");const total=getComputedStyle(document.querySelector(".report-win-counts>strong"));const contribution=getComputedStyle(document.querySelector(".report-win-contribution b"));return {equalWinTypography:total.fontSize===contribution.fontSize&&total.fontWeight===contribution.fontWeight,columns:cards.filter(c=>Math.abs(c.y-cards[0].y)<1).length,summaryRows:new Set(summary.map(c=>c.y)).size,scroll:content.scrollHeight-content.clientHeight,overflow:[...document.querySelectorAll(".report-player-card,.report-player-footer,.report-player-metric,.report-player-wins,.report-win-counts,.report-summary>div")].some(e=>e.scrollWidth>e.clientWidth+1),height:document.querySelector(".report-summary").offsetHeight,avatar:document.querySelector(".report-player-avatar").offsetWidth,statusHeight:document.querySelector("#studio-stats-status").offsetHeight,overlap:[...document.querySelectorAll(".report-player-card")].every(e=>{const c=e.getBoundingClientRect();const a=e.querySelector(".report-player-avatar");const r=a.getBoundingClientRect();const hitY=r.y+r.height/4;const viewport=content.getBoundingClientRect();const hit=hitY>=viewport.top&&hitY<viewport.bottom?document.elementFromPoint(r.x+r.width/2,hitY):a;const heading=document.querySelector(".report-roster-heading").getBoundingClientRect();return Math.abs(r.y+r.height/2-c.top)<1.1&&a.contains(hit)&&r.top>=heading.bottom&&cards.every(other=>other.top>=c.top||other.bottom<=r.top+1)}),centered:[...document.querySelectorAll(".report-player-card")].every(e=>{const c=e.getBoundingClientRect();return [".report-player-avatar"].every(sel=>{const r=e.querySelector(sel).getBoundingClientRect();const w=e.querySelector(".report-player-wins").getBoundingClientRect();const d=e.querySelector(".report-player-distance").getBoundingClientRect();return Math.abs(r.x+r.width/2-c.x-c.width/2)<1&&Math.abs(w.width-2*d.width)<2&&w.right<=d.left})})}})()`);
    console.log(width,height,result);
    assert.equal(result.columns,columns,width+" player columns");
    assert.ok(result.equalWinTypography,width+" win count and contribution have equal font size and weight");
    assert.equal(result.overflow,false,width+" card overflow");
    assert.ok(result.centered,width+" centered avatar");
    assert.ok(result.overlap,width+" upper half visible and clickable, no preceding row overlap");
    assert.equal(result.statusHeight,0,width+" empty status occupies no space");
    assert.equal(result.avatar,height>=1050?120:height>=900&&width>=1100?88:height>=800&&width>=1100?72:48,width+" portrait size");
    if(width>=1280){assert.equal(result.summaryRows,1,width+" summary rows");assert.ok(result.height<=100,width+" summary height");assert.ok(result.scroll<=1,width+" report scroll "+result.scroll);}
  }
  await call("Emulation.setDeviceMetricsOverride",{width:1440,height:900,deviceScaleFactor:1,mobile:false});
  const symmetric=await evaluate(`(()=>{const grid=document.querySelector("#studio-stats-players");grid.innerHTML=window.fixtureCard.repeat(5);const cards=[...grid.children].map(c=>c.getBoundingClientRect());return Math.abs((cards[3].left+cards[4].right)/2-(cards[0].left+cards[2].right)/2)<1})()`);
  assert.ok(symmetric,"Incomplete last row centered");
  console.log("Report geometry: PASS");
}finally{
  ws?.close();
  processHandle.kill();
  await delay(300);
  try{rmSync(dir,{recursive:true,force:true,maxRetries:3,retryDelay:100});}catch{}
}