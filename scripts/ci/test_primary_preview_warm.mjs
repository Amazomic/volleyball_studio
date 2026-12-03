import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const js=readFileSync(new URL("../../rust/volley-app/static/studio_playback.js",import.meta.url),"utf8");
const created=[];
const window={addEventListener(){}};
const document={addEventListener(){},createElement(){
  const handlers=new Map();
  const video={currentTime:0,src:"",readyState:0,addEventListener(name,fn){handlers.set(name,fn);},pause(){},load(){},removeAttribute(){this.src="";},emit(name){handlers.get(name)?.();}};
  created.push(video);return video;
}};
runInNewContext(js,{window,document,URL,URLSearchParams,location:{href:"http://localhost/studio",origin:"http://localhost"},console});
const sha="a".repeat(64);
const source="/api/video-primary-preview?project_id=p&video=v&media=1&preview_id=id&media_sha="+sha;
const owner={getAttribute:()=>source,buffered:{length:0}};
const {warm,releaseWarm}=window.VolleyballPlayback;
warm(owner,37);
assert.equal(created.length,1);
assert.equal(created[0].src,source);
created[0].emit("loadedmetadata");
assert.equal(created[0].currentTime,37);
warm(owner,37);
assert.equal(created.length,1,"Do not restart the same preload");
warm(owner,91);
assert.equal(created[0].src,"","Obsolete preload must release its source");
assert.equal(created.length,2);
releaseWarm(owner);
assert.equal(created[1].src,"");
const original={getAttribute:()=>"/api/video-media?project_id=p&video=v",buffered:{length:0}};
warm(original,10);
assert.equal(created.length,2,"Mutable media must not be warmed through the cache");
console.log("Prepared media preloads exactly one versioned target and releases obsolete loads");

const requests=[];
window.VolleyballStudioActivity={fetch:path=>new Promise(resolve=>requests.push({path,resolve}))};
const ready=(name)=>({ok:true,json:async()=>({project_id:"p",video:name,state:"ready",
  media_url:"/api/video-primary-preview?project_id=p&video="+name+"&media=1&preview_id=id&media_sha="+sha})});
const {warmSource}=window.VolleyballPlayback;
warmSource(owner,"p","b",90);
warmSource(owner,"p","b",90);
assert.equal(requests.length,1,"Do not repeat a pending alternate-source warm");
warmSource(owner,"p","c",100);
requests[0].resolve(ready("b"));
await new Promise(setImmediate);
assert.equal(created.length,2,"A stale alternate-source lookup cannot preload a video");
requests[1].resolve(ready("c"));
await new Promise(setImmediate);
assert.equal(created.length,3);
assert.match(created[2].src,/video=c/);
created[2].emit("loadedmetadata");
assert.equal(created[2].currentTime,100,"Alternate-source prewarm uses its own rally time");
releaseWarm(owner);
assert.equal(created[2].src,"");
warmSource(owner,"p","b",90);
releaseWarm(owner);
requests[2].resolve(ready("b"));
await new Promise(setImmediate);
assert.equal(created.length,3,"Cancelled warm cannot resurrect the previous source");
console.log("Alternate-source prewarming respects latest selection and cancellation");

const handoffEvents=new Map(),layers=[],draws=[];
const node=tag=>({tag,children:[],append(child){this.children.push(child);},
  setAttribute(){},remove(){this.removed=true;},getContext(){return {drawImage:source=>draws.push(source)};}});
const handoffWindow={addEventListener(){}};
const handoffDocument={addEventListener(){},createElement:node};
runInNewContext(js,{window:handoffWindow,document:handoffDocument,URL,URLSearchParams,
  location:{href:"http://localhost/studio",origin:"http://localhost"},console,setTimeout,clearTimeout});
const player={src:source,currentSrc:source,readyState:4,seeking:false,videoWidth:1280,videoHeight:720,
  getAttribute(){return this.src;},parentElement:{append(layer){layers.push(layer);}},
  addEventListener(name,fn){handoffEvents.set(name,fn);},removeEventListener(name){handoffEvents.delete(name);}};
const {holdFrame,releaseHold}=handoffWindow.VolleyballPlayback;
assert.equal(holdFrame(player,"p","other",20),true);
assert.equal(draws[0],player,"Hold the previous decoded frame rather than clearing to black");
handoffEvents.get("loadeddata")();
assert.ok(!layers[0].removed,"An old-source event must not release the handoff");
player.src=source.replace("video=v","video=other");player.currentSrc=player.src;player.readyState=1;
handoffEvents.get("loadeddata")();
assert.ok(!layers[0].removed,"Metadata alone is not a decoded frame");
player.readyState=2;player.seeking=true;
handoffEvents.get("loadeddata")();
assert.ok(!layers[0].removed,"Do not expose an intermediate seek frame");
player.seeking=false;
handoffEvents.get("seeked")();
assert.equal(layers[0].removed,true);
assert.equal(handoffEvents.size,0);
holdFrame(player,"p","third",30);
releaseHold(player);
assert.equal(layers[1].removed,true,"Project reset cancels any held frame");
console.log("Cross-source handoff keeps the decoded frame until the replacement is ready");