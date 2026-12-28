import {runInNewContext} from "node:vm";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {createRequire} from "node:module";
import {join} from "node:path";
import {fileURLToPath} from "node:url";

const root=join(fileURLToPath(new URL("../..",import.meta.url)));
const require=createRequire(import.meta.url);
const chain=require(join(root,"rust/volley-app/static/studio_chain.js"));
chain.setRuntime((await WebAssembly.instantiate(readFileSync(join(root,"rust/volley-app/static/volley_web.wasm")),{})).instance.exports);
const i=n=>String(n).padStart(32,"0");
const videoA="match-A.mp4",videoB="match-B.mp4";
const overview=(video,fusion,replay,gpu)=>({
  schema:"volley-native-analysis-overview/1",video,metadata_only:true,
  stages:[
    {key:"gpu",items:gpu||[]},
    {key:"fusion",items:fusion.map(id=>({id,created_at:1700000000,
      person_job_id:id===i(1)?i(7):null,
      vball_job_id:id===i(1)?i(8):null}))},
    {key:"tracking",items:replay.map(([id,source_fusion_id])=>({id,source_fusion_id}))},
  ]
});
const overviews=new Map([
  [videoA,overview(videoA,[i(1),i(2)],[[i(3),i(1)],[i(4),i(2)]],
    [{id:i(7),model:"players"},{id:i(8),model:"ball"}])],
  [videoB,overview(videoB,[i(5)],[[i(6),i(5)]])]
]);
const runs=[
  {video:videoA,rally_run_id:i(9),source_replay_id:i(3),candidate_count:6},
  {video:videoA,rally_run_id:i(10),source_replay_id:i(4),candidate_count:8},
  {video:videoB,rally_run_id:i(11),source_replay_id:i(6),candidate_count:5},
  {video:videoA,rally_run_id:i(12),source_replay_id:i(99),candidate_count:2}
];
const result=chain.build([videoA,videoB],overviews,runs);
const a1=chain.key(videoA,"fusion",i(1));
const a2=chain.key(videoA,"fusion",i(2));
const b1=chain.key(videoB,"fusion",i(5));
const named=result.choices.find(item=>item.value===a1);
assert.match(named.label,/^\d{2}\.\d{2}\.\d{2},? \d{2}:\d{2} · 6 розыгрышей$/u);
assert.equal(named.id,i(1));
assert.equal(chain.build([videoA,videoB],overviews,runs).choices.find(item=>item.value===a1).label,named.label);
assert.deepEqual(result.byAnalysis.get(a1).map(r=>r.rally_run_id),[i(9)]);
assert.deepEqual(result.byAnalysis.get(a2).map(r=>r.rally_run_id),[i(10)]);
assert.deepEqual(result.byAnalysis.get(b1).map(r=>r.rally_run_id),[i(11)]);
assert.equal(result.runToAnalysis.get(i(10)),a2);
assert.equal(result.runToAnalysis.get(i(11)),b1);
assert.equal(result.byAnalysis.has(chain.key(videoA,"gpu",i(7))),false,
  "GPU sources already used in fusion must not appear as unmerged");
const orphan=result.runToAnalysis.get(i(12));
assert.equal(JSON.parse(orphan)[1],"unlinked");
assert.match(result.choices.find(item=>item.value===orphan).label,/2 розыгрыша$/);
assert.equal(result.byAnalysis.get(orphan).length,1);
const launchId=i(101),secondLaunch=i(102);
const grouped=chain.build([videoA,videoB],overviews,runs,[
  {id:launchId,created_at:1700000000,members:[
    {video:videoA,analysis_id:i(1),postprocessing_id:i(9)},
    {video:videoB,analysis_id:i(5),postprocessing_id:i(11)}]},
  {id:secondLaunch,created_at:1700000060,members:[
    {video:videoA,analysis_id:i(2),postprocessing_id:i(10)},
    {video:videoB,analysis_id:i(5),postprocessing_id:i(11)}]}
]);
const groupKey=JSON.stringify(["","launch",launchId]),nextGroupKey=JSON.stringify(["","launch",secondLaunch]);
assert.equal(grouped.choices.filter(row=>row.kind==="launch").length,2,"Two launches, not one row per video");
assert.equal(grouped.choices.filter(row=>row.kind==="fusion").length,0,"Claimed physical sources are not analyses");
assert.deepEqual(grouped.byAnalysis.get(groupKey).map(row=>row.rally_run_id),[i(9),i(11)]);
assert.deepEqual(grouped.byAnalysis.get(nextGroupKey).map(row=>row.rally_run_id),[i(10),i(11)]);
assert.equal(grouped.choices.find(row=>row.value===groupKey).members.length,2);
assert.equal(grouped.runToAnalysis.get(i(11)),nextGroupKey,"Reused CPU evidence does not merge separate launches");
assert.deepEqual(grouped.analyses.filter(row=>row.baseline.launch).map(row=>[row.baseline.launch,row.count]),[[secondLaunch,13],[launchId,11]]);
assert.match(grouped.analyses.find(row=>row.baseline.launch===launchId).label,/ · 11 розыгрышей$/);
assert.deepEqual(result.analyses.find(row=>row.analysis===a1).baseline,{run:i(9)});
const none=chain.build([videoA],new Map(),[]);
assert.equal(none.choices.length,0);
const app=readFileSync(join(root,"rust/volley-app/static/studio.js"),"utf8");
const selection={value:"",addEventListener(type,fn){assert.equal(type,"change");this.change=fn;}};
const ui={analysis:{value:""},run:{value:""}},state={chain:none,video:videoB};
const context={s:state,ui,window:{},$:()=>selection,failed:assert.fail,
  setAnalysis:async id=>{ui.run.value=id;}};
runInNewContext(app.slice(app.indexOf("  const analysisChoice="),app.indexOf("  const makeAnalysisPicker="))+
  app.slice(app.indexOf('  analysisChoice.addEventListener("change"'),app.indexOf('  ui.analysis.addEventListener("change"')),context);
assert.equal(context.window.VolleyballAnalysisBaseline(),"fresh");
const reused=chain.build([videoA,videoB],overviews,runs,[launchId,secondLaunch].map((id,index)=>({
  id,source_launch_id:index?launchId:null,created_at:1700000000+index,members:[
    {video:videoA,analysis_id:i(1),postprocessing_id:i(9)},
    {video:videoB,analysis_id:i(5),postprocessing_id:i(11)}]
})));
state.chain=reused;
for(const launch of [launchId,secondLaunch]){
  const index=reused.analyses.findIndex(row=>row.baseline.launch===launch);
  assert.ok(index>=0);
  assert.deepEqual(reused.analyses[index].runs,[i(9),i(11)]);
  selection.value=String(index);
  selection.change();
  assert.deepEqual(context.window.VolleyballAnalysisBaseline(),{launch});
}
state.chain=grouped;
for(const launch of [launchId,secondLaunch]){
  selection.value=String(grouped.analyses.findIndex(row=>row.baseline.launch===launch));
  selection.change();
  assert.equal(ui.run.value,i(11));
  assert.deepEqual(context.window.VolleyballAnalysisBaseline(),{launch});
}
state.chain=result;
selection.value=String(result.analyses.findIndex(row=>row.analysis===a1));
selection.change();
assert.deepEqual(context.window.VolleyballAnalysisBaseline(),{run:i(9)});
const html=readFileSync(join(root,"rust/volley-app/static/studio.html"),"utf8");
const header=html.split('<header class="studio-source-chain"')[1]?.split("</header>")[0];
assert.ok(header,"Expected source chain in sidebar header");
for(const stale of [/class="breadcrumbs"/,/id="studio-ui-settings"/,/class="dev-chip"/,/id="studio-section-name"/]){
  assert.doesNotMatch(header,stale,"Removed header chrome must not reappear");
}
assert.equal((header.match(/<select (?![^>]*hidden)/g)||[]).length,2);
for(const id of ["studio-project","studio-analysis-choice","studio-inference","studio-run"]){
  assert.match(header,new RegExp('id="'+id+'"'),id);
  assert.equal((html.match(new RegExp('id="'+id+'"',"g"))||[]).length,1);
}
assert.ok(html.indexOf("/studio/chain.js")<html.indexOf("/studio/app.js"),
  "Chain model must load before the app");
const brand=html.split('<div class="brand">')[1]?.split('<header class="studio-source-chain"')[0]??"";
assert.match(brand,/<strong>VOLLEYBALL<\/strong><span>STUDIO<\/span><\/div>\s*<button id="studio-quick-open"[^>]*data-studio-tab="quick"/);
assert.match(brand,/studio-quick-reel-icon[\s\S]*?class="quick-reel-stopwatch"/);
assert.doesNotMatch(header,/id="studio-quick-open"/);
assert.equal((html.match(/id="studio-quick-open"/g)||[]).length,1);

assert.doesNotMatch(header,/id="studio-refresh"/);
assert.doesNotMatch(html,/id="studio-nav-quick"|id="studio-quick-summary"/);
const routes=readFileSync(join(root,"rust/volley-app/src/main.rs"),"utf8");
assert.match(routes,/route\("\/studio\/chain\.js"/);
console.log("PASS: header groups results by analysis, including isolation across videos.");
