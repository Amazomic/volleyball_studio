import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const js=readFileSync(new URL("../../rust/volley-app/static/studio_tabs.js",import.meta.url),"utf8");
const html=readFileSync(new URL("../../rust/volley-app/static/studio.html",import.meta.url),"utf8");
assert.match(html,/id="studio-post-ball-stabilizer-gap"[^>]*min="1" max="27" step="1" value="10" data-default="10"/);
assert.match(js,/ball_stabilizer:\s*\{\s*max_gap_frames:inputValue\("studio-post-ball-stabilizer-gap"\)/);
const start=js.indexOf("  const openGraphSettings=id=>{");
const end=js.indexOf("  graphDialog.addEventListener",start);
assert.ok(start>=0&&end>start);
const settingsStart=js.indexOf("  const graphSettings=");
assert.ok(settingsStart>=0);
const settingsEnd=js.indexOf("\n  };",settingsStart);
assert.ok(settingsEnd>settingsStart);
const body={children:[],append(item){this.children.push(item);}};
const panel={classList:{toggle(){}}};
const dialog={querySelector:()=>panel,classList:{remove(){}}};
const nodes={
  "analysis-flow-dialog-body":body,
  "analysis-flow-dialog":dialog,
  "analysis-flow-dialog-title":{},
  "analysis-flow-dialog-description":{},
  "analysis-flow-dialog-close":{focus(){}}
};
const controls=new Map();
const context={
  showStageFiles(){},closeGraphSettings(){},graphFocus:null,document:{activeElement:null,createComment:()=>({})},
  $:id=>nodes[id],graphLabel:id=>id,mainGraph:null,graphDescriptions:{},graphMoved:[],
  clear:node=>{node.children=[];},
  ui:{analysis:{querySelector(selector){
    if(!controls.has(selector))controls.set(selector,{matches:()=>false,before(){},selector,tagName:"DIV"});
    return controls.get(selector);
  }}},
  make:(tag,cls,label)=>({tag,cls,label,append(){},addEventListener(){}})
};
runInNewContext(js.slice(settingsStart,settingsEnd+5)+"\n"+js.slice(start,end)+"\nthis.open=openGraphSettings;",context);
context.open("ball");
assert.deepEqual(body.children.map(node=>node.selector),[
  "#studio-gpu-stride","#studio-gpu-memory","#studio-gpu-threads"
],"VballNetV4c settings must contain only its own three controls");
context.open("ball_stabilizer");
assert.deepEqual(body.children.map(node=>node.selector),[
  "#studio-post-ball-stabilizer-gap","#studio-post-ball-stabilizer-step"
],"Ball Stabilizer must retain its independent settings");
const field={id:"studio-post-ball-stabilizer-gap",type:"number",dataset:{default:"10"},value:"10",checkValidity(){return Number(this.value)>=1&&Number(this.value)<=27;}};
let saved={};
const profile={
  ui:{analysis:{querySelectorAll:()=>[field]},video:{value:"clip"}},
  analysisFormCache:{read:()=>saved,write:(_,video,fields)=>{saved={video,fields};}},
  projectId:()=>"project"
};
runInNewContext(js.slice(js.indexOf("  const allProfileFields="),js.indexOf("  const selectedGpuSource="))+"this.save=saveAnalysisSettings;this.restore=restoreAnalysisSettings;",profile);
profile.restore("project","clip");
assert.equal(field.value,"10");
field.value="12";
profile.save();
field.value="10";
profile.restore("project","clip");
assert.equal(field.value,"12");
saved.fields[field.id]=["15","9"];
profile.restore("project","clip");
assert.equal(field.value,"9");
console.log("Independent ball stage settings: OK");
