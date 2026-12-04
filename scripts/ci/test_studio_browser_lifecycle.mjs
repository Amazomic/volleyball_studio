import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const source=readFileSync(new URL("../../rust/volley-app/static/studio_lifecycle.js",import.meta.url),"utf8");
const events=new Map(),documentEvents=new Map(),messages=[];
let serial=0,busy=false,active=false,tabs=1,tick;
const window={
  crypto:{randomUUID:()=>String(++serial)},
  navigator:{sendBeacon:(url,body)=>{messages.push({url,body:JSON.parse(body.parts[0])});return true;}},
  VolleyballStudioActivity:{hasActiveTasks:()=>active},
  addEventListener:(name,fn)=>events.set(name,fn),
  fetch:async(url,options)=>{
    messages.push({url,body:JSON.parse(options.body)});
    return {ok:true,json:async()=>({active_jobs:busy?["studio_analysis"]:[],tabs})};
  }
};
const document={hidden:false,addEventListener:(name,fn)=>documentEvents.set(name,fn)};
class Blob{constructor(parts){this.parts=parts;}}
runInNewContext(source,{window,document,Blob,setInterval:fn=>{tick=fn;return 1;}});
await new Promise(setImmediate);
assert.equal(messages[0].body.event,"open");
const first=messages[0].body.id;
function unload(){
  const event={prevented:false,preventDefault(){this.prevented=true;},returnValue:null};
  events.get("beforeunload")(event);return event;
}
assert.equal(unload().prevented,false);
busy=true;await tick();assert.equal(unload().prevented,true);
tabs=2;await tick();assert.equal(unload().prevented,false);
tabs=1;busy=false;await tick();active=true;assert.equal(unload().prevented,true);
assert.equal(messages.filter(x=>x.body.event==="close").length,0,"cancelled beforeunload must not close");
active=false;
document.hidden=true;documentEvents.get("visibilitychange")();
assert.equal(messages.filter(x=>x.body.event==="close").length,0);
events.get("pagehide")({persisted:true});
assert.equal(messages.at(-1).body.event,"close");
assert.equal(messages.at(-1).body.id,first);
const count=messages.length;await tick();assert.equal(messages.length,count,"closed page cannot revive by heartbeat");
events.get("pageshow")({persisted:true});await new Promise(setImmediate);
assert.equal(messages.at(-1).body.event,"open");
assert.notEqual(messages.at(-1).body.id,first);
console.log("Browser lifecycle: warning, last-tab tracking, committed close, hidden and restored pages PASS");