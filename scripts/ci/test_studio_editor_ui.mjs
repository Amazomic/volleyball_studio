import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import vm from "node:vm";
import {fileURLToPath} from "node:url";
import {join} from "node:path";

const root=fileURLToPath(new URL("../..",import.meta.url));
const html=readFileSync(join(root,"rust/volley-app/static/studio.html"),"utf8");
const js=readFileSync(join(root,"rust/volley-app/static/studio_editor.js"),"utf8");
const css=readFileSync(join(root,"rust/volley-app/static/studio.css"),"utf8");

assert.match(html,/id="studio-analysis-player"[\s\S]*id="studio-analysis-court"[\s\S]*class="analysis-editor-timeline"/);
assert.match(html,/id="studio-analysis-selected-range"/);
assert.match(html,/id="studio-analysis-zoom-out"/);
assert.match(html,/id="studio-analysis-zoom-in"/);
assert.match(css,/\.analysis-editor-stage\{[^}]*aspect-ratio:var\(--frame-ratio/);
assert.match(css,/\.analysis-editor-stage\.marking/);

const nodes=new Map();
const ids=[...html.matchAll(/id="([^"]+)"/g)].map(m=>m[1]);
function el(id){
  if(nodes.has(id))return nodes.get(id);
  const listeners=new Map(),classes=new Set();
  const node={
    id,value:"0",textContent:"",disabled:false,controls:true,paused:true,children:[],
    appendChild(child){this.children.push(child);},insertBefore(child){this.children.push(child);},
    style:{setProperty(key,value){this[key]=value;}},
    classList:{
      toggle(name,on){if(on)classes.add(name);else classes.delete(name);},
      contains(name){return classes.has(name);}
    },
    addEventListener(name,handler){listeners.set(name,[...(listeners.get(name)||[]),handler]);},
    async fire(name,event={}){for(const fn of listeners.get(name)||[])await fn(event);},
    setAttribute(){},removeAttribute(){},setPointerCapture(){},
    getBoundingClientRect(){
      if(id==="studio-analysis-frame"){
        const zoom=Number(el("studio-analysis-stage").style["--editor-zoom"]||1);
        return {left:(1000-1000*zoom)/2,top:(562.5-562.5*zoom)/2,
          width:1000*zoom,height:562.5*zoom};
      }
      return {left:0,top:0,width:1000,height:562.5};
    },
    querySelectorAll(){return [...nodes.values()];}
  };
  nodes.set(id,node);
  return node;
}
ids.forEach(el);
const ctx=new Proxy({}, {get(_target,key){return key==="measureText"?()=>({width:20}):()=>{};},set(){return true;}});
el("studio-analysis-court").getContext=()=>ctx;
el("studio-analysis-stage").parentElement=el("analysis-viewport-fixture");
el("analysis-viewport-fixture").parentElement=el("studio-analysis-media-fixture");
const video=el("studio-analysis-player");
video.currentTime=0;
video.duration=3600;
video.videoWidth=1920;
video.videoHeight=1080;
video.pause=function(){this.paused=true;void this.fire("pause");};
video.play=function(){this.paused=false;void this.fire("play");return Promise.resolve();};
video.load=function(){};
let saved=null,posts=0,failSave=false,training=0;
const windowMock={
  devicePixelRatio:1,
  ResizeObserver:class{observe(){}},
  addEventListener(){},dispatchEvent(){},
  VolleyballStudioActivity:{
    async fetch(path,options={}){
      if(path==="/api/training/examples"){training++;return {ok:true,json:async()=>({ok:true})};}
      if(path==="/api/video-edit"&&options.method==="POST"&&failSave)return {ok:false,json:async()=>({message:"Revision conflict"})};
      const data=options.method==="POST"?(posts++,saved=JSON.parse(options.body),saved):
        saved||{trim_start_sec:0,trim_end_sec:null,court:[]};
      return {ok:true,json:async()=>data};
    }
  }
};
const drafts=new Map();
vm.runInNewContext(js,{
  localStorage:{getItem:k=>drafts.get(k)||null,setItem:(k,v)=>drafts.set(k,v),removeItem:k=>drafts.delete(k)},
  setTimeout,clearTimeout,
  document:{getElementById:el,createElement:tag=>el("created-"+tag+"-"+nodes.size),addEventListener(){}},
  window:windowMock,
  URLSearchParams,CustomEvent:class {constructor(type,options){this.type=type;this.detail=options.detail;}},
  ResizeObserver:windowMock.ResizeObserver,
  console
},{filename:"studio_editor.js"});

await windowMock.VolleyballEditor.load("project-1","match.mp4");
await video.fire("loadedmetadata");
assert.equal(el("studio-analysis-seek").max,"3600000");
assert.match(el("studio-analysis-range-label").textContent,/1:00:00\.00$/);
const editTools=["studio-analysis-court-undo","studio-analysis-court-clear"];
const visibleTools=()=>editTools.map(id=>el(id).hidden);
assert.equal(el("studio-analysis-toggle-play").hidden,true,"Native playback controls already exist");
assert.deepEqual(visibleTools(),[true,true],"Destructive editing tools are hidden outside marking");

el("studio-analysis-seek").value="150000";
await el("studio-analysis-seek").fire("input");
await el("studio-analysis-set-start").fire("click");
assert.match(el("studio-analysis-range-label").textContent,/02:30\.00/);
assert.ok(Math.abs(parseFloat(el("studio-analysis-start-marker").style.left)-150/3600*100)<0.001);

el("studio-analysis-seek").value="300000";
await el("studio-analysis-seek").fire("input");
await el("studio-analysis-set-end").fire("click");
assert.match(el("studio-analysis-range-label").textContent,/05:00\.00$/);
assert.ok(el("studio-analysis-range-label").textContent.includes("05:00.00"));
const rangeBand=el("studio-analysis-selected-range");
assert.ok(Math.abs(parseFloat(rangeBand.style.left)-150/3600*100)<0.001);
assert.ok(Math.abs(parseFloat(rangeBand.style.width)-150/3600*100)<0.001);
el("studio-analysis-seek").value="450000";
await el("studio-analysis-seek").fire("input");
await el("studio-analysis-set-end").fire("click");
assert.ok(Math.abs(parseFloat(rangeBand.style.width)-300/3600*100)<0.001);
el("studio-analysis-seek").value="300000";
await el("studio-analysis-seek").fire("input");
await el("studio-analysis-set-end").fire("click");

await el("studio-analysis-court-mode").fire("click");
assert.equal(el("studio-analysis-stage").style["--editor-zoom"],"0.84");
assert.equal(video.controls,false);
assert.equal(el("studio-analysis-toggle-play").hidden,false,"Playback remains available while native controls are hidden");
assert.deepEqual(visibleTools(),[false,false],"Editing tools remain available during marking");
await el("studio-analysis-zoom-out").fire("click");
assert.equal(el("studio-analysis-zoom-label").textContent,"76%");
await el("studio-analysis-zoom-in").fire("click");
assert.equal(el("studio-analysis-zoom-label").textContent,"84%");

// At 84%, the actual image begins at x=80. The x=30 mark is off-frame.
const canvas=el("studio-analysis-court");
for(const [x,y] of [[30,160],[330,160],[770,350],[170,430]]){
  await canvas.fire("pointerdown",{clientX:x,clientY:y,pointerId:1});
  await canvas.fire("pointerup",{pointerId:1});
}
await el("studio-analysis-edit-save").fire("click");
assert.equal(posts,1);
assert.equal(saved.court.length,4);
assert.equal(training,0,"Court save must never record a training example");
assert.ok(saved.court[0][0]<0,"left off-frame point must remain negative");
assert.ok(saved.court[0][0]>=-0.5);
assert.equal(saved.trim_start_sec,150);
assert.equal(saved.trim_end_sec,300);
assert.ok(saved.court.every(([x,y])=>x>=-0.5&&x<=1.5&&y>=-0.5&&y<=1.5));

await el("studio-analysis-court-mode").fire("click");
assert.equal(video.controls,true);
assert.equal(el("studio-analysis-toggle-play").hidden,true);
assert.deepEqual(visibleTools(),[true,true]);
assert.equal(el("studio-analysis-stage").style["--editor-zoom"],"1");
assert.equal(el("studio-analysis-zoom-in").disabled,true);
assert.equal(el("studio-analysis-zoom-label").textContent,"100%");
await windowMock.VolleyballEditor.load("project-1","match.mp4");
await video.fire("loadedmetadata");
assert.match(el("studio-analysis-range-label").textContent,/02:30\.00/);
assert.match(el("studio-analysis-range-label").textContent,/05:00\.00$/);
await el("studio-analysis-edit-save").fire("click");
assert.equal(posts,2);
assert.equal(saved.court.length,4);
assert.equal(training,0,"Court save must never record a training example");

console.log("PASS: video timeline, cursor trim markers, adjustable marking zoom, off-frame normalized points and source-specific persistence");

el("studio-analysis-seek").value="160000";
await el("studio-analysis-seek").fire("input");
await el("studio-analysis-set-start").fire("click");
await windowMock.VolleyballEditor.load("project-2","other.mp4");
await windowMock.VolleyballEditor.load("project-1","match.mp4");
await video.fire("loadedmetadata");
assert.match(el("studio-analysis-range-label").textContent,/02:40\.00/,"Unsaved trim survives source switch and reload");
assert.equal(posts,2,"Draft must not save server edits automatically");
saved={...saved,trim_start_sec:170};
await windowMock.VolleyballEditor.load("project-1","match.mp4");
await video.fire("loadedmetadata");
assert.match(el("studio-analysis-range-label").textContent,/02:50\.00/,"Changed server revision invalidates old draft");
console.log("PASS: editor drafts persist only metadata and reject stale server revisions");

assert.deepEqual(visibleTools(),[true,true],"Reloaded court starts in the simplified toolbar");
await el("studio-analysis-net-mode").fire("click");
assert.deepEqual(visibleTools(),[false,false],"Net marking retains recovery controls");
await el("studio-analysis-court-clear").fire("click");
await el("studio-analysis-edit-save").fire("click");
assert.equal(saved.court.length,0,"Reset still removes court geometry");
assert.equal(saved.net,null);
console.log("PASS: context-sensitive toolbar preserves editing, playback and reset");

const finish=()=>windowMock.VolleyballEditor.finish();
const beforeFinish=posts;
assert.equal(await finish(),true,"Unchanged editor can close without saving again");
assert.equal(posts,beforeFinish);
el("studio-analysis-seek").value="0";
await el("studio-analysis-seek").fire("input");
await el("studio-analysis-set-end").fire("click");
assert.equal(await finish(),false,"Invalid trim keeps dialog open");
assert.equal(posts,beforeFinish);
el("studio-analysis-seek").value="320000";
await el("studio-analysis-seek").fire("input");
await el("studio-analysis-set-end").fire("click");
failSave=true;
assert.equal(await finish(),false,"Save conflict keeps dialog open");
assert.equal(windowMock.VolleyballEditor.hasUnsavedChanges("project-1","match.mp4"),true);
assert.equal(el("studio-analysis-edit-status").textContent,"Revision conflict");
failSave=false;
assert.equal(await finish(),true,"Successful save permits closing");
assert.equal(saved.trim_end_sec,320);
assert.equal(windowMock.VolleyballEditor.hasUnsavedChanges("project-1","match.mp4"),false);
assert.equal(posts,beforeFinish+1);
console.log("PASS: Done commits only dirty edits and refuses closing on validation or API errors");

const tabs=readFileSync(join(root,"rust/volley-app/static/studio_tabs.js"),"utf8");
assert.match(css,/\.analysis-flow-dialog-panel\.is-editor #studio-analysis-edit-save\{display:none\}/);
assert.match(tabs,/\$\("analysis-flow-dialog-ok"\)\.addEventListener\("click",finishGraphSettings\)/);
const controls=new Map();
let isEditor=true,closed=0,calls=0,resolveSave;
const panel={classList:{contains:()=>isEditor}};
const getControl=id=>{
  if(!controls.has(id))controls.set(id,{disabled:false,querySelector:()=>panel});
  return controls.get(id);
};
const dialogContext=vm.createContext({
  $:getControl,graphSaving:false,
  closeGraphSettings(){closed++;},
  window:{VolleyballEditor:{finish(){calls++;return new Promise(resolve=>{resolveSave=resolve;});}}}
});
vm.runInContext(tabs.slice(tabs.indexOf("const finishGraphSettings="),tabs.indexOf('  $("analysis-flow-dialog-ok").addEventListener("click",finishGraphSettings)'))+"this.finish=finishGraphSettings;",dialogContext);
let pending=dialogContext.finish();
assert.equal(getControl("analysis-flow-dialog-ok").disabled,true);
assert.equal(getControl("analysis-flow-dialog-close").disabled,true);
await dialogContext.finish();
assert.equal(calls,1,"Double click cannot send a second save");
resolveSave(false);
await pending;
assert.equal(closed,0,"Failed save leaves the modal open");
assert.equal(getControl("analysis-flow-dialog-ok").disabled,false);
pending=dialogContext.finish();
resolveSave(true);
await pending;
assert.equal(closed,1,"Close only after successful save");
isEditor=false;
await dialogContext.finish();
assert.equal(closed,2,"Other stages still close normally");
assert.equal(calls,2);
console.log("PASS: modal Done awaits save, blocks duplicate submission, and preserves other stage dialogs");


assert.match(tabs,/if\(id==="video"\)void refreshPreparationCount\(\)/);
assert.match(tabs,/window\.addEventListener\("volley:court-calibration-updated",/);
const countStart=tabs.indexOf("  let preparationCountEpoch=0;");
const countEnd=tabs.indexOf("  const closeGraphSettings=",countStart);
assert.ok(countStart>=0&&countEnd>countStart,"Preparation count owner");
let countProject="p1",countOpen=true,countEditor=true,countFail=false;
const countState={formProject:"p1"};
const countUi={video:{options:[{value:""},{value:"first.mp4"},{value:"second.mp4"}]}};
const countLabel={textContent:""};
const countDocument={documentElement:{lang:"ru"}};
const savedEdits=new Map([["p1/first.mp4",{court:[]}],["p1/second.mp4",{court:[]}]]);
let countRequests=[];
let delayedCount=null;
const countScope=vm.createContext({
  state:countState,ui:countUi,projectId:()=>countProject,document:countDocument,
  graphDialog:{classList:{contains:()=>!countOpen},querySelector:()=>({classList:{contains:()=>countEditor}})},
  $:id=>id==="analysis-flow-dialog-description"?countLabel:{
    classList:{contains:()=>!countOpen},querySelector:()=>({classList:{contains:()=>countEditor}})
  },
  get:async(path,{project_id,video})=>{
    assert.equal(path,"/api/video-edit");countRequests.push([project_id,video]);
    if(countFail)throw Error("Unavailable");
    const result=savedEdits.get(project_id+"/"+video)||{court:[]};
    if(delayedCount)await delayedCount;
    return result;
  }
});
vm.runInContext(tabs.slice(countStart,countEnd)+"this.refresh=refreshPreparationCount;",countScope);
await countScope.refresh();
assert.equal(countLabel.textContent,"Размечено видео 0/2");
assert.equal(countRequests.length,2,"Only actual source videos are queried");
savedEdits.set("p1/first.mp4",{court:[[0,0],[1,0],[1,1],[0,1]]});
await countScope.refresh();
assert.equal(countLabel.textContent,"Размечено видео 1/2");
savedEdits.set("p1/second.mp4",{court:[[0,0],[1,0],[1,1],[0,1]]});
await countScope.refresh();
assert.equal(countLabel.textContent,"Размечено видео 2/2");
savedEdits.set("p1/first.mp4",{court:[]});
await countScope.refresh();
assert.equal(countLabel.textContent,"Размечено видео 1/2","Clearing a saved court reduces the count");
countFail=true;
await countScope.refresh();
assert.equal(countLabel.textContent,"Размечено видео —/2","Failed reads must not falsely show zero");
countFail=false;
let releaseCount;
delayedCount=new Promise(resolve=>{releaseCount=resolve;});
const obsolete=countScope.refresh();
delayedCount=null;
countProject="p2";countState.formProject="p2";
countUi.video.options=[{value:"other.mp4"}];
await countScope.refresh();
assert.equal(countLabel.textContent,"Размечено видео 0/1");
releaseCount();await obsolete;
assert.equal(countLabel.textContent,"Размечено видео 0/1","Late old-project results are ignored");
countDocument.documentElement.lang="en";
await countScope.refresh();
assert.equal(countLabel.textContent,"Marked videos 0/1");
countOpen=false;
countRequests=[];
await countScope.refresh();
assert.equal(countRequests.length,0);
countOpen=true;countEditor=false;
countLabel.textContent="Other stage";
await countScope.refresh();
assert.equal(countLabel.textContent,"Other stage");
assert.equal(countRequests.length,0);
console.log("PASS: saved video preparation count, project isolation, errors, locale and modal scope");
