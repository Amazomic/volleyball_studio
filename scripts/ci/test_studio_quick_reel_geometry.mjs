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
const dir=mkdtempSync(join(tmpdir(),"volley-quick-reel-geometry-"));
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
    try{if(await evaluate('document.readyState==="complete"&&!!document.querySelector("#studio-quick-view")'))break;}catch{}
    await delay(100);
  }
  await evaluate("document.fonts.ready.then(()=>true)");
  const setup=()=>{
    const quick=document.querySelector("#studio-quick-view");
    for(const child of quick.parentElement.children)if(child!==quick&&!child.matches(".footer"))child.classList.add("hidden");
    quick.classList.remove("hidden");
  };
  await evaluate("("+setup+")()");
  const scenario=(state,count)=>{
    const $=id=>document.getElementById("studio-quick-"+id);
    $("music-name").replaceChildren();
    $("sources").innerHTML=Array.from({length:count},(_,i)=>'<li><div class="quick-source-row"><span>match_'+i+'.mp4 · 2.0 GB</span><button class="quick-source-remove" type="button">×</button></div></li>').join("");
    $("videos").innerHTML=state==="idle"?"":Array.from({length:count},(_,i)=>"<li>match_"+i+".mp4: cpu_complete · 100%</li>").join("");
    $("status").textContent=state==="complete"?"Quick Reel готов. Розыгрышей не хватило на всю музыку (3.2 с). Скачайте MP4.":state==="running"?"GPU VballNetV4c: 1":"Выберите видео и музыку.";
    $("cancel").classList.toggle("hidden",state!=="running");
    $("result").classList.toggle("hidden",state!=="complete");
    $("download").classList.toggle("hidden",state!=="complete");
    const videoDrop=$("drop").getBoundingClientRect(),musicDrop=$("music-drop").getBoundingClientRect();
    if(Math.abs(videoDrop.width/(videoDrop.width+musicDrop.width)-0.7)>0.005||videoDrop.right>musicDrop.left||Math.abs(videoDrop.top-musicDrop.top)>1||Math.abs(videoDrop.height-musicDrop.height)>1)throw Error("Invalid side-by-side drop zones");
    if($("drop").querySelector("strong").textContent.trim()!=="Добавить видео для рилса")throw Error("Unexpected video drop text");
    for(const zone of [$("drop"),$("music-drop")]){
      const hint=zone.querySelector(".quick-drop-hint"),title=zone.querySelector("strong");
      if(!hint||hint.textContent!=="Перетащи или нажми"||parseFloat(getComputedStyle(hint).fontSize)>=parseFloat(getComputedStyle(title).fontSize)||hint.getBoundingClientRect().bottom>zone.getBoundingClientRect().bottom)throw Error("Missing or clipped drop hint");
    }
    const musicList=$("music-name"),videoList=$("sources");
    if($("music-drop").contains(musicList)||$("drop").contains(videoList))throw Error("Files must be outside drop zones");
    if($("music-drop").querySelector("strong br")===null)throw Error("Music drop label must have two lines");
    if($("music-label").textContent!=="Добавленная музыка"||$("sources-label").textContent!=="Добавленные видео")throw Error("Missing file list labels");
    if(state==="idle"&&(videoList.children.length||musicList.children.length))throw Error("Initial lists must be empty");
    if($("selection-count"))throw Error("Selection counter must not be shown");
    const videoSection=videoList.parentElement.getBoundingClientRect(),musicSection=musicList.parentElement.getBoundingClientRect();
    for(const [list,heading] of [[videoList,$("sources-label")],[musicList,$("music-label")]]){
      const section=list.parentElement.getBoundingClientRect(),label=heading.getBoundingClientRect();
      if(Math.abs(section.left-videoDrop.left)>1||Math.abs(section.right-musicDrop.right)>1||section.top<videoDrop.bottom||getComputedStyle(heading).borderBottomWidth==="0px"||list.getBoundingClientRect().top<label.bottom)throw Error("Full-width list with separator below heading required");
    }
    if(musicSection.top<videoSection.bottom)throw Error("File lists must stack vertically");
    musicList.replaceChildren();
    if(state!=="idle")musicList.innerHTML='<li><div class="quick-source-row"><span>'+"a_very_long_music_filename_".repeat(12)+'.mp3 · 4.20 МБ</span><button class="quick-source-remove" type="button">×</button></div></li>';
    const musicAfter=$("music-drop").getBoundingClientRect();
    if(Math.abs(musicDrop.width-musicAfter.width)>1||Math.abs(musicDrop.height-musicAfter.height)>1)throw Error("Music name changes layout");
    for(const list of [videoList,musicList]){
    const button=list.querySelector(".quick-source-remove");
    const text=button?.previousElementSibling;
    if(button&&text){
      const b=button.getBoundingClientRect(),t=text.getBoundingClientRect();
      if(b.width<27||b.height<27||b.left<t.right||getComputedStyle(button).color!=="rgb(255, 115, 115)")throw Error("Invalid remove button geometry or color");
    }
    }
    const content=document.querySelector(".content");
    const rect=e=>{const r=e.getBoundingClientRect();return [r.x,r.y,r.width,r.height].map(Math.round);};
    return {scroll:content.scrollHeight-content.clientHeight,overflow:content.scrollWidth>content.clientWidth+1,
      shell:rect(document.querySelector(".shell")),sidebar:rect(document.querySelector(".sidebar")),sources:rect(document.querySelector(".studio-source-chain")),
      start:rect($("start")),preview:rect($("preview")),download:rect($("download")),
      fit:getComputedStyle($("preview")).objectFit};
  };
  for(const [width,height] of [[1920,1080],[1440,900],[1440,805],[1280,720],[800,900],[480,812]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
    const result=[];
    for(const [state,count] of [["idle",0],["running",30],["complete",30]]){
      const metrics=await evaluate("("+scenario+")("+JSON.stringify(state)+","+count+")");
      result.push({state,...metrics});
      assert.equal(metrics.overflow,false,width+" horizontal overflow");
      if(state==="complete"){
        assert.equal(metrics.fit,"contain");
        assert.ok(metrics.preview[3]>0&&metrics.download[1]>=metrics.preview[1]+metrics.preview[3],"Download below preview");
      }else assert.equal(metrics.preview[3],0,"No preview before completion");
    }
    console.log(width,height,result.map(({state,scroll})=>({state,scroll})));
    for(const metrics of result){
      assert.deepEqual(metrics.shell,result[0].shell);
      assert.deepEqual(metrics.sidebar,result[0].sidebar);
      assert.deepEqual(metrics.sources,result[0].sources);
      if(width>=1280)assert.ok(metrics.scroll<=1,width+" "+height+" "+metrics.state+" workspace scroll "+metrics.scroll);
    }
  }
  console.log("Quick Reel geometry: PASS");
}finally{
  ws?.close();
  processHandle.kill();
  await delay(300);
  try{rmSync(dir,{recursive:true,force:true,maxRetries:3,retryDelay:100});}catch{}
}