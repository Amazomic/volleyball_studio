import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const js=readFileSync(new URL("../../rust/volley-app/static/studio_tabs.js",import.meta.url),"utf8");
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
  closeGraphSettings(){},graphFocus:null,document:{activeElement:null,createComment:()=>({})},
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
console.log("Independent ball stage settings: OK");
