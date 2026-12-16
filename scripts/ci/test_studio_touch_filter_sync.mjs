import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const js=readFileSync(new URL("../../rust/volley-app/static/studio.js",import.meta.url),"utf8");
const css=readFileSync(new URL("../../rust/volley-app/static/studio.css",import.meta.url),"utf8");
const html=readFileSync(new URL("../../rust/volley-app/static/studio.html",import.meta.url),"utf8");
const part=(start,end)=>{
  const from=js.indexOf(start),to=js.indexOf(end,from);
  assert.ok(from>=0&&to>from,"Missing executable preview section "+start);
  return js.slice(from,to);
};

assert.doesNotMatch(html,/id="studio-overlay-torso"/);
assert.doesNotMatch(js,/overlay\.flags\.torso|current\.torso_points|studio-overlay-torso/);
const savedOverlayContext={
  $:()=>({setAttribute(){},classList:{toggle(){}}}),
  localStorage:{getItem:()=>JSON.stringify({rallies:false,torso:true,players:false,pose:true})}
};
runInNewContext(part("  const overlay = {","  const overlayMessage=")+
  "\nthis.flags=overlay.flags;",savedOverlayContext);
assert.doesNotMatch(html,/studio-overlay-rallies/);
assert.equal(savedOverlayContext.flags.rallies,undefined,"Ignore previously hidden rally bands");
assert.equal(savedOverlayContext.flags.torso,undefined,"Legacy saved torso toggle must be ignored");
assert.equal(savedOverlayContext.flags.players,false,"Existing box preference is preserved");
assert.equal(savedOverlayContext.flags.pose,true,"Existing pose preference is preserved");

const actionMarkup=html.match(/<fieldset id="studio-overlay-actions"[\s\S]*?<\/fieldset>/)?.[0]??"";
assert.equal((actionMarkup.match(/data-overlay-action=/g)||[]).length,6);
assert.match(css,/\.video-overlay-actions\{[^}]*justify-content:flex-start;[^}]*align-self:flex-start/);

const buttons=Object.fromEntries(["touches","trajectory","players","pose","court","teams"]
  .map(key=>[key,{setAttribute(){}}]));
let filterHidden=false;
const overlay={
  ...buttons,raw:false,
  flags:{touches:true,trajectory:true,players:true,pose:true,court:true,teams:false},
  actionControls:{classList:{toggle(_name,hidden){filterHidden=hidden;}}}
};
const toggleCtx={overlay};
runInNewContext(part("  const updateOverlayToggles=()=>{","  updateOverlayToggles();")+
  "\nthis.sync=updateOverlayToggles;",toggleCtx);
toggleCtx.sync();
assert.equal(filterHidden,false,"Filters appear for enabled processed touches");
overlay.flags.touches=false;toggleCtx.sync();
assert.equal(filterHidden,true,"Filters disappear when touches are disabled");
overlay.flags.touches=true;overlay.raw=true;toggleCtx.sync();
assert.equal(filterHidden,true,"Raw data never shows CPU touch filters");

const filterCtx={overlay};
runInNewContext(part("  const cpuTouchStyle={","  // The timeline belongs")+
  "\nthis.visible=kind=>overlay.actionFlags[cpuTouchKind(kind)]===true;this.cpuTouchStyle=cpuTouchStyle;this.cpuTouchKind=cpuTouchKind;this.floorContacts=floorContacts;this.floorContactColor=floorContactColor;this.surfaceContacts=surfaceContacts;this.surfaceContactColor=surfaceContactColor;",filterCtx);
overlay.raw=false;
overlay.actionFlags={unknown_touch:true,attack:true,block:true,serve:true,overhead_pass:true,dig:true};
assert.equal(filterCtx.visible("attack"),true);
assert.equal(filterCtx.visible(null),true,"Unclassified events appear with all types selected");
overlay.actionFlags.attack=false;
assert.equal(filterCtx.visible("attack"),false);
assert.equal(filterCtx.visible("serve"),true);
assert.equal(filterCtx.visible(null),true,"Unknown touches have an independent checkbox");
overlay.actionFlags.unknown_touch=false;
assert.equal(filterCtx.visible(null),false,"Disabling unknown hides only unclassified touches");

const paints=[];
const ctx={setTransform(){},clearRect(){},fillRect(x,y,w,h){paints.push(this.fillStyle);}};
const canvas={clientWidth:400,clientHeight:18,getContext:()=>ctx};
const events=[
  {frame_index:10,kind:"attack",contact_verified:true},
  {frame_index:20,kind:"serve",touch_attributed:true},
  {frame_index:30,kind:null,contact_verified:true}
];
const timeline={canvas,data:{rallies:[{start_frame:0,end_frame:49,candidate_id:"r"}],serve_proposals:[{trajectory_start_frame:5}],touch_annotations:events,surface_contact_candidates:[{frame_index:35,surface:"net",outcome:"possible_deflection"},{frame_index:40,surface:"floor",outcome:"line_uncertain"},{frame_index:47,surface:"floor",outcome:"out"}]}};
const dummy={hidden:false};
const timelineCtx={
  timeline,overlay,window:{devicePixelRatio:1},
  s:{analysisOffset:0,current:"r",gold:new Set()},training:{active:false},fps:()=>10,
  timelineDuration:()=>10,updateTimelineProgress(){},showBallCandidates:()=>false,
  cpuTouchStyle:filterCtx.cpuTouchStyle,cpuTouchKind:filterCtx.cpuTouchKind,
  surfaceContacts:filterCtx.surfaceContacts,surfaceContactColor:filterCtx.surfaceContactColor,
  $:()=>dummy
};
runInNewContext(part("  const drawTimeline=()=>{","  const clearTimeline=()=>{")+
  "\nthis.draw=drawTimeline;",timelineCtx);
overlay.flags.touches=true;
paints.length=0;timelineCtx.draw();
assert.deepEqual(paints,["#192e49","#57c9e099","#8ae4f6"],"Full video timeline paints only selected rally bands, even with enabled touches, serves, floor and net events");
overlay.actionFlags.attack=true;overlay.actionFlags.unknown_touch=true;
paints.length=0;timelineCtx.draw();
assert.deepEqual(paints,["#192e49","#57c9e099","#8ae4f6"],"Changing touch filters cannot alter the overview");
overlay.flags.touches=false;
paints.length=0;timelineCtx.draw();
assert.deepEqual(paints,["#192e49","#57c9e099","#8ae4f6"],"Disabling touches preserves rally bands");
timelineCtx.s.gold.add("r");
paints.length=0;timelineCtx.draw();
assert.deepEqual(paints,["#192e49","#cfaf6959","#eac77dc7"],"Favorite rally styling is preserved");
overlay.flags.rallies=false;
paints.length=0;timelineCtx.draw();
assert.deepEqual(paints,["#192e49","#cfaf6959","#eac77dc7"],"A legacy visibility flag cannot hide rally bands");
overlay.raw=true;
paints.length=0;timelineCtx.draw();
assert.deepEqual(paints,["#192e49"],"Raw mode keeps its GPU-only timeline");

assert.match(js,/overlay\.actionFlags\[input\.dataset\.overlayAction\]=input\.checked;\s*drawOverlay\(\);drawTimeline\(\);refreshRallyCardTouchTicks\(\);/);
assert.ok(js.includes('validTimeline&&(typeof training==="undefined"||!training.active)&&'),
  "CPU card ticks must be suppressed only in training, not in the standard preview");
console.log("Preview touch filter visibility and timeline/card redraw: OK");
