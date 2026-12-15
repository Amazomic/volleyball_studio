// Dependency-free real browser controller behavior contract (mocked DOM and
// HTTP only). Rust tests separately prove path, source and MP4 authenticity.
import {readFileSync} from "node:fs";
import {join} from "node:path";
import {fileURLToPath} from "node:url";
import vm from "node:vm";
import assert from "node:assert/strict";
const root=join(fileURLToPath(new URL("../..",import.meta.url)));
const source=readFileSync(join(root,"rust/volley-app/static/studio_quick_reel.js"),"utf8");
assert.doesNotMatch(readFileSync(join(root,"rust/volley-app/static/studio.html"),"utf8"),/id="studio-quick-refresh"/);
assert.doesNotMatch(readFileSync(join(root,"rust/volley-app/static/studio.html"),"utf8"),/id="studio-quick-stages"/);
assert.doesNotMatch(readFileSync(join(root,"rust/volley-app/static/studio.html"),"utf8"),/id="studio-quick-selection-count"/);
assert.doesNotMatch(readFileSync(join(root,"rust/volley-app/static/studio.html"),"utf8"),/id="studio-quick-(browser|clear|layout)"/);
class Element {
  constructor(tag="div"){
    this.tagName=tag;this.listeners=new Map();this.children=[];
    this.textContent="";this.disabled=false;this.value="";this.files=[];this.dataset={};
    this.attributes=new Map();this.src="";this.paused=true;
    this.classList={members:new Set(),
      add:key=>this.classList.members.add(key),
      remove:key=>this.classList.members.delete(key),
      toggle:(key,on)=>on?this.classList.members.add(key):this.classList.members.delete(key),
      contains:key=>this.classList.members.has(key)};
  }
  addEventListener(event,fn){this.listeners.set(event,fn);}
  dispatch(event,detail={}){
    return this.listeners.get(event)?.({
      key:detail.key, dataTransfer:detail.dataTransfer,preventDefault(){},
    });
  }
  querySelectorAll(selector){
    return this.children.flatMap(child=>[
      ...(selector==="."+child.className?[child]:[]),...child.querySelectorAll(selector)
    ]);
  }
  replaceChildren(...nodes){this.children=[...nodes];}
  append(...nodes){this.children.push(...nodes);}
  setAttribute(name,value){this.attributes.set(name,value);}
  removeAttribute(name){this.attributes.delete(name);if(name==="src")this.src="";}
  pause(){this.paused=true;}
  load(){this.loadCount=(this.loadCount||0)+1;}
  click(){this.clickCount=(this.clickCount||0)+1;return this.dispatch("click");}
}
const ids=[
  "drop","files","sources","music","music-drop","music-name",
  "start","cancel","progress","percent","status",
  "videos","download","error","elapsed","preview","result"
];
const job="c".repeat(32), linked="a".repeat(32), copied="b".repeat(32);
const body=(data,status=200)=>({ok:status<400,status,json:async()=>data});
const tick=async()=>{for(let i=0;i<5;i++)await new Promise(r=>setImmediate(r));};
async function scene(initial="idle",invalidOutput=false,failStatus=0,failRelease=false){
  const nodes=new Map(ids.map(k=>["studio-quick-"+k,new Element()]));
  nodes.set("studio-quick-open",new Element("button"));
  const $=key=>nodes.get("studio-quick-"+key);

  const requestLog=[];let state=initial;

  const fetch=async(url,opts={})=>{
    requestLog.push({url,opts});
    if(url.startsWith("/api/quick-reel/native/status")){
      if(failStatus>0){failStatus--;return body({error:"temporary unavailable"},503);}
      if(state==="idle")return body({status:"idle",stage_total:4});
      if(state==="running")return body({id:job,status:"running",stage_index:2,
        stage:"GPU VballNetV4c: 1",elapsed_sec:65,progress:33,videos:[{video:"rally.mp4",state:"gpu",gpu_percent:40}]});
      if(state==="complete")return body({
        id:job,status:"complete",stage_index:4,elapsed_sec:125,progress:100,
        output:invalidOutput?{file:"quick_reel.mp4",mp4_quality:{has_audio:false}}:{
          file:"quick_reel.mp4",native_original_clips_verified:true,
          mp4_quality:{has_audio:true},shortage_sec:3.2
        }
      });
      return body({id:job,status:"cancelled",stage_index:2,elapsed_sec:70,progress:34});
    }
    if(url==="/api/quick-reel/native/pick"){
      return body({videos:[{id:linked,name:"match.mp4",size_gb:0.01,copied:false}]});
    }
    if(url==="/api/quick-reel/native/upload"){
      assert.equal(opts.method,"POST");
      assert.equal(opts.body.items.length,1);
      const file=opts.body.items[0][1];
      return body({videos:[{id:copied,name:file.name,size_gb:0.01,copied:true}]});
    }
    if(url==="/api/quick-reel/native/release"){
      const payload=JSON.parse(opts.body);
      assert.equal(payload.selection_ids.length,1);
      assert.ok([linked,copied].includes(payload.selection_ids[0]));
      if(failRelease)return body({error:"release failed"},409);
      return body({released:1});
    }
    if(url==="/api/montage/native/audio"){
      assert.equal(opts.method,"POST");
      return body({audio_file:"track_"+"d".repeat(32)+".wav"});
    }
    if(url==="/api/quick-reel/native/start"){
      const payload=JSON.parse(opts.body);
      assert.deepEqual(payload.selection_ids,[linked]);
      assert.equal(payload.audio_file,"track_"+"d".repeat(32)+".wav");
      assert.equal(payload.project_id,undefined);
      assert.equal(payload.layout,undefined);
      state="running";
      return body({id:job,status:"queued",stage_total:4});
    }
    if(url==="/api/quick-reel/native/cancel"){
      assert.equal(JSON.parse(opts.body).id,job);
      state="cancelled";
      return body({id:job,cancel_requested:true});
    }
    throw Error("Unknown route "+url);
  };
  const form=class {constructor(){this.items=[];}append(...args){this.items.push(args);}};
  const timers=new Map();let timerId=0;
  const events=[];
  const context={CustomEvent:class {constructor(type){this.type=type;}},document:{getElementById:id=>nodes.get(id),
      createElement:tag=>new Element(tag)},fetch,
    window:{dispatchEvent:event=>events.push(event.type),VolleyballStudioActivity:{fetch:(...args)=>fetch(...args)}},
    FormData:form,URLSearchParams,
    setInterval:fn=>{const id=++timerId;timers.set(id,fn);return id;},
    clearInterval:id=>timers.delete(id),console};
  context.XMLHttpRequest=class {
    constructor(){this.events={};this.upload={addEventListener:(_k,f)=>this.progress=f};}
    open(method,url){this.method=method;this.url=url;}
    setRequestHeader(){}
    addEventListener(k,f){this.events[k]=f;}
    send(body){this.progress?.({lengthComputable:true,loaded:1,total:1});fetch(this.url,{method:this.method,body}).then(async response=>{this.status=response.status;this.responseText=JSON.stringify(await response.json());this.events.load();});}
    abort(){this.events.abort();}
  };
  vm.runInNewContext(readFileSync(join(root,"rust/volley-app/static/studio_upload.js"),"utf8"),context);
  vm.runInNewContext(source,context,{filename:"studio_quick_reel.js"});
  await tick();
  return {$,launch:nodes.get("studio-quick-open"),requestLog,timers,events,setState:value=>state=value,
    pulse:async()=>{for(const fn of [...timers.values()])await fn();await tick();}};
}
{
  const a=await scene();
  const {$}=a;
  assert.equal($("start").disabled,true);
  assert.equal($("sources").children.length,0);
  assert.equal($("music-name").children.length,0);
  await $("drop").dispatch("click");
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/pick").length,1);
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/upload").length,0);
  assert.match($("sources").children[0].children[0].children[0].textContent,/match.mp4/);
  assert.equal($("sources").children[0].children[0].children[0].textContent,"match.mp4 · 0.01 ГБ");
  assert.equal($("start").disabled,true,"Quick Reel requires soundtrack");
  $("music-drop").dispatch("click");
  assert.equal($("music").clickCount,1);
  $("music-drop").dispatch("keydown",{key:"Enter"});
  assert.equal($("music").clickCount,2);
  $("music").files=[{name:"music.wav",size:1500}];
  $("music").dispatch("change");
  assert.equal($("music-name").children[0].children[0].children[0].textContent,"music.wav · 1.50 КБ");
  const removeMusic=$("music-name").querySelectorAll(".quick-source-remove")[0];
  assert.equal(removeMusic.textContent,"×");
  await removeMusic.click();
  assert.equal($("music-name").children.length,0);
  assert.equal($("start").disabled,true);
  await $("start").dispatch("click");
  assert.equal(a.requestLog.filter(r=>r.url==="/api/montage/native/audio").length,0);
  $("music").dispatch("change");
  assert.equal($("start").disabled,false);
  const dropped={name:"replacement.mp3",size:2500};
  const invalidDrag={items:[{kind:"file",type:"video/mp4"}]};
  $("music-drop").dispatch("dragover",{dataTransfer:invalidDrag});
  assert.equal(invalidDrag.dropEffect,"none");
  assert.equal($("music-drop").classList.contains("drag-over"),false);
  const validDrag={items:[{kind:"file",type:"audio/mpeg"}]};
  $("music-drop").dispatch("dragover",{dataTransfer:validDrag});
  assert.equal(validDrag.dropEffect,"copy");
  assert.equal($("music-drop").classList.contains("drag-over"),true);
  $("music-drop").dispatch("drop",{dataTransfer:{files:[dropped]}});
  assert.equal($("music-drop").classList.contains("drag-over"),false);
  assert.equal($("music-name").children.length,1);
  assert.equal($("music-name").children[0].children[0].children[0].textContent,dropped.name+" · 2.50 КБ");
  assert.equal($("start").disabled,false);
  $("music-drop").dispatch("drop",{dataTransfer:{files:[{name:"wrong.mp4",size:2500,type:"video/mp4"}]}});
  assert.match($("error").textContent,/аудио/);
  $("music-drop").dispatch("drop",{dataTransfer:{files:[{name:"wrong.ogg",size:2500,type:"video/ogg"}]}});
  assert.match($("error").textContent,/аудио/);
  assert.equal($("music-name").children[0].children[0].children[0].textContent,dropped.name+" · 2.50 КБ");
  $("music-drop").dispatch("drop",{dataTransfer:{files:[dropped,dropped]}});
  assert.equal($("music-name").children[0].children[0].children[0].textContent,dropped.name+" · 2.50 КБ");
  $("music-drop").dispatch("drop",{dataTransfer:{files:[{name:"big.wav",size:90*1024**2+1}]}});
  assert.equal($("music-name").children[0].children[0].children[0].textContent,dropped.name+" · 2.50 КБ");
  assert.equal(a.requestLog.filter(r=>r.url==="/api/montage/native/audio").length,0);
  await $("start").dispatch("click");
  await $("start").dispatch("click");
  $("drop").dispatch("click");
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/start").length,1);
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/pick").length,1);
  assert.equal($("cancel").classList.contains("hidden"),false);
  assert.equal($("music-drop").attributes.get("aria-disabled"),"true");
  $("music-drop").dispatch("click");
  assert.equal($("music").clickCount,2);
  $("music-drop").dispatch("drop",{dataTransfer:{files:[{name:"blocked.wav",size:20}]}});
  assert.equal($("music-name").children[0].children[0].children[0].textContent,"replacement.mp3 · 2.50 КБ");
  const blockedMusic=$("music-name").querySelectorAll(".quick-source-remove")[0];
  assert.equal(blockedMusic.disabled,true);
  await blockedMusic.click();
  assert.equal($("music-name").children.length,1);
  const audio=a.requestLog.find(r=>r.url==="/api/montage/native/audio");
  assert.deepEqual(audio.opts.body.items[0].slice(0,3),["file",dropped,dropped.name]);
  const remove=$("sources").querySelectorAll(".quick-source-remove")[0];
  assert.equal(remove.disabled,true);
  await remove.click();
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/release").length,0);
  assert.equal($("progress").value,33);
  assert.equal($("elapsed").textContent,"00:01:05");
  assert.equal($("result").classList.contains("hidden"),true);
  assert.match(a.launch.attributes.get("aria-label"),/GPU/);
  assert.equal(a.launch.dataset.reelState,"running");
  assert.equal($("percent").textContent,"33.0%");
  assert.equal($("status").textContent,"GPU VballNetV4c: 1");
  assert.equal(a.timers.size,1);
  await $("cancel").dispatch("click");
  await $("cancel").dispatch("click");
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/cancel").length,1);
  assert.equal($("cancel").classList.contains("hidden"),true);
  assert.equal($("download").classList.contains("hidden"),true);
  assert.equal(a.timers.size,0,"Cancellation stops status interval");
}
{
  const a=await scene();
  const {$}=a;
  $("drop").dispatch("drop",{dataTransfer:{files:[{name:"huge.mp4",size:32*1024**3+1}]}});
  await tick();
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/upload").length,0);
  await $("drop").dispatch("click");
  for(const file of [{name:"song.mp3",size:1000,type:"audio/mpeg"},{name:"sound.mp4",size:1000,type:"audio/mp4"},{name:"notes.txt",size:1000,type:"text/plain"}]){
    $("drop").dispatch("drop",{dataTransfer:{files:[file]}});
    await tick();
    assert.match($("error").textContent,/видео/i);
  }
  $("files").files=[{name:"song.wav",size:1000,type:"audio/wav"}];
  $("files").dispatch("change");
  await tick();
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/upload").length,0);
  $("drop").dispatch("drop",{dataTransfer:{files:[{name:"valid.mp4",size:1000,type:"video/mp4"},{name:"song.mp3",size:1000,type:"audio/mpeg"}]}});
  await tick();
  assert.equal(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/upload").length,0);
  assert.equal($("sources").children.length,1);
  const file={name:"dragged.mp4",size:1000,type:"video/mp4"};
  $("drop").dispatch("drop",{dataTransfer:{files:[file]}});
  await tick();
  assert.equal($("sources").children[1].children[0].children[0].textContent,"dragged.mp4 · 0.01 ГБ");
  assert.equal($("sources").children.length,2);
  $("music").files=[{name:"music.wav",size:1500}];
  $("music").dispatch("change");
  const buttons=$("sources").querySelectorAll(".quick-source-remove");
  assert.equal(buttons.length,2);
  assert.equal(buttons[1].textContent,"×");
  await buttons[1].click();
  assert.equal($("sources").children.length,1);
  assert.match($("sources").children[0].children[0].children[0].textContent,/match.mp4/);
  assert.equal($("start").disabled,false);
  await $("sources").querySelectorAll(".quick-source-remove")[0].click();
  assert.equal($("sources").children.length,0);
  assert.equal($("start").disabled,true);
  assert.deepEqual(a.requestLog.filter(r=>r.url==="/api/quick-reel/native/release").map(r=>JSON.parse(r.opts.body).selection_ids),[[copied],[linked]]);
}
{
  const a=await scene("idle",false,0,true);
  await a.$("drop").dispatch("click");
  await a.$("sources").querySelectorAll(".quick-source-remove")[0].click();
  assert.equal(a.$("sources").children.length,1);
  assert.equal(a.$("sources").querySelectorAll(".quick-source-remove")[0].disabled,false);
  assert.match(a.$("error").textContent,/release failed/);
}
{
  const a=await scene("running");
  const {$}=a;
  assert.equal($("cancel").classList.contains("hidden"),false,
    "Reopening a page resumes the previously running job");
  assert.equal($("progress").value,33);
  assert.equal($("elapsed").textContent,"00:01:05");
  assert.equal($("result").classList.contains("hidden"),true);
  assert.match(a.launch.attributes.get("aria-label"),/GPU/);
  assert.equal(a.launch.dataset.reelState,"running");
  a.setState("complete");
  await a.pulse();
  assert.equal($("download").classList.contains("hidden"),false);
  assert.equal($("result").classList.contains("hidden"),false);
  assert.equal($("preview").src,"/api/quick-reel/native/media?id="+job);
  assert.equal($("elapsed").textContent,"00:02:05");
  assert.equal($("download").href,
    "/api/quick-reel/native/media?id="+job);
  assert.equal(a.timers.size,0);
  assert.deepEqual(a.events,["volley:quick-reel-complete"]);
  assert.match($("status").textContent,/Розыгрышей не хватило.*3.2/);
  const loads=$("preview").loadCount||0;
  await a.launch.dispatch("click");await tick();
  assert.equal($("preview").loadCount||0,loads);
  assert.equal($("preview").src,"/api/quick-reel/native/media?id="+job);
  a.setState("cancelled");await a.launch.dispatch("click");await tick();
  assert.equal($("result").classList.contains("hidden"),true);
  assert.equal($("preview").src,"");
  assert.equal($("elapsed").textContent,"00:01:10");
  const invalid=await scene("complete",true);
  assert.equal(invalid.$("result").classList.contains("hidden"),true);
  assert.equal(invalid.$("download").classList.contains("hidden"),true,
    "No completed audio/source verification means no download");
}
{
  const a=await scene("running",false,1);
  assert.equal(a.timers.size,1,"Initial status failure retries automatically");
  await a.pulse();
  assert.equal(a.$("progress").value,33);
  a.setState("complete");
  await a.pulse();
  assert.equal(a.$("download").classList.contains("hidden"),false);
  assert.equal(a.timers.size,0);
}
{
  const a=await scene();
  await a.$("drop").dispatch("click");
  a.$("music-drop").dispatch("drop",{dataTransfer:{files:[{name:"track.wav",size:20}]}});
  assert.equal(a.$("start").disabled,false);
  await a.$("start").dispatch("click");
  assert.deepEqual(Object.keys(JSON.parse(a.requestLog.find(r=>r.url==="/api/quick-reel/native/start").opts.body)).sort(),["audio_file","selection_ids"]);
}
console.log("Quick Reel UI: original linking, upload/drop/release, GPU progress, cancel, reconnect and MP4 passed");
const pipeline=readFileSync(join(root,"rust/volley-app/src/quick_reel_pipeline.rs"),"utf8");
assert.doesNotMatch(pipeline,/ModelKind::Players|inference_fusion::do_fusion|cpu_retrack::process|cpu_touches::process_discovery|cpu_rallies::process/);
assert.match(pipeline,/target_duration_sec: Some\(run\.audio_duration\)/);