import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
const read = path => readFileSync(new URL("../../" + path, import.meta.url), "utf8");
const pipeline = read("rust/volley-app/src/studio_pipeline/execution.rs");
const preview = read("rust/volley-app/src/native_rally_preview.rs");
const tabs = read("rust/volley-app/static/studio_tabs.js");
assert.match(pipeline, /progress\(path, status, "Rally Score",/);
assert.match(tabs, /\["touches","rally_score"\]/);
assert.match(tabs, /\["rally_score","publish"\]/);
assert.doesNotMatch(preview, /fill_legacy_metadata|fill_legacy_track_counts|fill_saved_initial_serves|score_landing\(|refresh_floor_winner/);
import vm from "node:vm";
const format=vm.runInNewContext(tabs.slice(tabs.indexOf("const stageResultText="),tabs.indexOf("const pipelineEdges="))+"stageResultText;");
assert.equal(format("rally_score",null,{rally_score_count:37},0,true,false),"37 очков");
assert.equal(format("rally_score",null,{rally_score_count:0},0,true,false),"0 очков");
assert.equal(format("rally_score",null,{rally_score_count:1},0,true,false),"1 очко");
assert.equal(format("rally_score",null,{rally_score_count:2,project_queue:{rally_score_count:4}},0,true,false),"4 очка");
assert.equal(format("rally_score",null,{},0,true,false),"—");
const element=(tag,text)=>({tag,text,children:[],append(...children){this.children.push(...children);},
  classList:{toggle(){},remove(){}},querySelector(){return this;},focus(){}});
const elements=new Map();
const get=id=>{if(!elements.has(id))elements.set(id,element("div"));return elements.get(id);};
const dialog=vm.createContext({
  showStageFiles(id){assert.equal(id,"rally_score");},closeGraphSettings(){},graphFocus:null,document:{activeElement:null},mainGraph:null,
  graphLabel:id=>id,graphDescriptions:{},graphSettings:{},$:get,clear:node=>{node.children=[];},
  make:(tag,klass,text)=>element(tag,text)
});
vm.runInContext(tabs.slice(tabs.indexOf("const openGraphSettings="),tabs.indexOf('  graphDialog.addEventListener("pointerover"'))+'openGraphSettings("rally_score");',dialog);
const rules=get("analysis-flow-dialog-body").children[0];
assert.equal(rules.tag,"ol");
assert.equal(rules.children.length,5);
assert.ok(rules.children.every(rule=>rule.tag==="li"&&rule.text.length>0));
assert.match(rules.children[1].text,/последнего атрибутированного касания/);
assert.match(rules.children[2].text,/неудачный перелёт/);
