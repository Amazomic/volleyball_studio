import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const source=readFileSync(new URL("../../rust/volley-app/static/studio_ui.js",import.meta.url),"utf8")
  .split("// Minimal browser adapters")[0];
const favicon={href:"/studio/volleyball-photo.png"};
const ball={src:"/studio/volleyball-photo.png",style:{}};
const turns=[],frames=[];
let hidden=false;
const canvas={
  getContext:()=>({
    clearRect(){},save(){},translate(){},restore(){},
    rotate(value){turns.push(value);},drawImage(){}
  }),
  toDataURL:()=>"data:image/png;base64,test"
};
class MockImage{
  set src(value){this.value=value;this.onload?.();}
}
const document={
  body:{dataset:{uiMotion:"normal"}},
  querySelector:selector=>selector===".brand .volleyball-ball"?ball:
    selector==='link[rel="icon"]'?favicon:null,
  createElement:name=>name==="canvas"?canvas:null,
  addEventListener(){},
  get hidden(){return hidden;}
};
const window={
  matchMedia:()=>({matches:false}),
  fetch:async()=>({ok:true})
};
runInNewContext(source,{
  window,document,Image:MockImage,performance:{now:()=>100},
  setTimeout,clearTimeout,setInterval,clearInterval,
  requestAnimationFrame:fn=>{frames.push(fn);return frames.length;}
});
assert.ok(favicon.href.startsWith("data:image/png"),"idle favicon uses the initial prerendered ball frame");
assert.equal(frames.length,0,"idle should not animate");
window.VolleyballStudioActivity.setTaskActive("studio-job",true);
let time=100;
for(let i=0;i<25;i++){
  const cb=frames.shift();
  assert.ok(cb,"an active job must keep animation alive");
  cb(time+=16);
}
assert.ok(ball.style.transform.startsWith("rotate("),"ball rotates");
assert.ok(turns.some(value=>value>0),"the favicon must rotate");
assert.ok(favicon.href.startsWith("data:image/png"),"the tab icon is updated");
const lastAngle=parseFloat(ball.style.transform.slice(7));
assert.ok(Math.abs(turns.at(-1)*180/Math.PI-lastAngle)<25,"both icons share the same phase");
window.VolleyballStudioActivity.setTaskActive("studio-job",false);
for(let i=0;i<140&&frames.length;i++)frames.shift()(time+=16);
assert.equal(frames.length,0,"rotation must finish once work completes");
assert.equal(favicon.href.startsWith("data:image/png"),true,"last favicon frame is kept");
console.log("studio activity icon: OK");

const activity=window.VolleyballStudioActivity;
const endpoint="/api/montage/native/status";
const pending=[];
let requests=0;
window.fetch=(path,opts)=>{
  if(opts?.method==="POST")return Promise.resolve({ok:true});
  requests++;
  return new Promise(resolve=>pending.push(resolve));
};
const oldA=activity.statusJson(endpoint);
const oldB=activity.statusJson(endpoint);
assert.equal(requests,1,"Concurrent subscribers share one HTTP request");
await activity.fetch("/api/montage/native/cancel",{method:"POST"});
const newA=activity.statusJson(endpoint);
assert.equal(requests,1,"A stale request must finish before the next request starts");
pending.shift()({ok:true,json:async()=>({state:"running"})});
await new Promise(resolve=>setImmediate(resolve));
assert.equal(requests,2,"Invalidated responses must be refreshed exactly once");
pending.shift()({ok:true,json:async()=>({state:"cancelled"})});
const results=await Promise.all([oldA,oldB,newA]);
assert.ok(results.every(data=>data.state==="cancelled"),"No subscriber receives a pre-cancel response");
assert.equal((await activity.statusJson(endpoint)).state,"cancelled");
assert.equal(requests,2,"A shared fresh snapshot avoids an immediate redundant poll");
console.log("studio status single-flight and mutation invalidation: OK");
