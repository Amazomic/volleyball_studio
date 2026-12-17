import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {previewWasmWindow} from "./helpers/preview_wasm.mjs";
import {runInNewContext} from "node:vm";

const js=readFileSync(new URL("../../rust/volley-app/static/studio.js",import.meta.url),"utf8");
const start=js.indexOf("  const cpuTouchStyle={");
const end=js.indexOf("  const courtPreview=",start);
const timeline={data:{schema:"volley-native-rally-timeline/1",project_id:"p",rally_run_id:"r",video:"v",source_replay_sha256:"sha",touch_annotations:[],serve_proposals:[{kind:"serve",trajectory_start_frame:100,rally_start_frame:98,provisional_track_id:7,identity_verified:false}]}};
const overlay={flags:{touches:true},actionFlags:{serve:true,unknown_touch:true}};
const overlayLabels={loaded:true,key:"key",names:new Map([["7","Player"]])};
const context={uiText:value=>String(value),timeline,overlay,overlayLabels,window:previewWasmWindow(),playerLabelKey:()=>"key",training:{active:false}};
runInNewContext(js.slice(start,end)+"\nthis.draw=drawCpuTouches;this.projectTimeline=previewTouchTimeline;",context);
const labels=[],arcs=[];
const ctx={beginPath(){},arc(...args){arcs.push(args)},stroke(){},fillRect(){},measureText:t=>({width:t.length*6}),fillText:t=>labels.push(t)};
const record={width:1000,height:500,replay_sha256:"sha",frames:[{frame:100,ball:[0.3,0.4],players:[]}]};
const draw=(frame=100,rec=record,video="v")=>{labels.length=0;arcs.length=0;context.draw(ctx,rec,"p","r",video,frame,0,0,500,250);return [...labels]};
assert.deepEqual(draw(),["≈ Подача · Player"]);
assert.equal(arcs[0][0],150);
assert.equal(arcs[0][1],100);
assert.deepEqual(draw(109),[]);
assert.deepEqual(draw(100,record,"other"),[]);
assert.deepEqual(draw(100,{...record,replay_sha256:"other"}),[]);
overlay.actionFlags.serve=false;
assert.deepEqual(draw(),[]);
overlay.actionFlags.serve=true;
overlay.flags.touches=false;
assert.deepEqual(draw(),[]);
overlay.flags.touches=true;
context.training.active=true;
assert.deepEqual(draw(),[]);
context.training.active=false;
assert.deepEqual(draw(100,{...record,frames:[]}),["≈ Подача · Player"]);
assert.equal(arcs.length,0);
timeline.data.touch_annotations=[{kind:"serve",frame_index:100,ball_position_px:[300,200],provisional_track_id:7}];
assert.deepEqual(draw(),["≈ Подача · Player"]);
timeline.data.touch_annotations=[];
timeline.data.serve_proposals[0].provisional_track_id=null;
timeline.data.touch_annotations=[{kind:"unknown_touch",frame_index:100,ball_position_px:[300,200],provisional_track_id:null}];
timeline.data=context.projectTimeline(timeline.data);
assert.deepEqual(draw(),["≈ Подача · не определён"],"Unbound serve remains visible, unbound ordinary motion stays hidden");
console.log("Serve proposals are rendered on video with source, time and filter checks: OK");

timeline.data.touch_annotations=[{kind:"serve",frame_index:92,ball_position_px:[300,200],provisional_track_id:7},
  {kind:"serve",frame_index:108,ball_position_px:[300,200],provisional_track_id:7}];
timeline.data.serve_proposals=[];
assert.equal(draw(100).length,2,"Both inclusive range boundaries remain visible");
timeline.data.touch_annotations=[{kind:"serve",frame_index:200,ball_position_px:[300,200],provisional_track_id:7}];
assert.deepEqual(draw(100),[],"Replacing the saved event array invalidates the old index");
assert.equal(draw(200).length,1);
assert.deepEqual(draw(200,record,"other"),[]);
timeline.data.touch_annotations=[];
timeline.data.surface_contact_candidates=[
  {frame_index:100,surface:"net",outcome:"possible_deflection",position:[0.3,0.4]},
  {frame_index:109,surface:"floor",outcome:"near_half",position:[0.32,0.5]}
];
assert.deepEqual(draw(100),["≈ Касание сетки"]);
assert.deepEqual(draw(109),["Касание пола · Ближняя половина"]);
assert.deepEqual(draw(105),["≈ Касание сетки","Касание пола · Ближняя половина"]);
