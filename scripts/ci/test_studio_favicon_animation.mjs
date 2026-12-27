import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const asset=name=>readFileSync(new URL("../../rust/volley-app/static/"+name,import.meta.url),"utf8");
const icons=asset("studio.html").match(/<link rel="icon"[^>]*>/g);
assert.equal(icons?.length,1);
assert.match(icons[0],/type="image\/png" href="\/studio\/volleyball-photo\.png"/);
const favicon=Object.freeze({href:"/studio/volleyball-photo.png"});
const ball={style:{}};
const frames=[];
let visibility;
const document={
  hidden:false,body:{dataset:{}},
  querySelector:selector=>selector===".brand .volleyball-ball"?ball:
    selector==='link[rel="icon"]'?favicon:null,
  createElement:tag=>assert.fail("Unexpected "+tag+" for static icon"),
  addEventListener(name,fn){if(name==="visibilitychange")visibility=fn;}
};
const window={matchMedia:()=>({matches:false})};
runInNewContext(asset("studio_ui.js").split("// Minimal browser adapters")[0],{
  document,window,requestAnimationFrame:fn=>frames.push(fn),
  setInterval:()=>assert.fail("Hidden tab must not animate")
});
const activity=window.VolleyballStudioActivity;
activity.setTaskActive("job",true);
for(let i=1;i<=60;i++)frames.shift()(i*16);
document.hidden=true;
visibility();
frames.shift()?.(1000);
assert.equal(frames.length,0);
document.hidden=false;
visibility();
assert.equal(frames.length,1);
activity.setTaskActive("job",false);
for(let i=1;i<=140&&frames.length;i++)frames.shift()(1000+i*16);
assert.equal(frames.length,0);
assert.equal(favicon.href,"/studio/volleyball-photo.png");
console.log("PASS: tab icon stays static through activity and visibility changes");
