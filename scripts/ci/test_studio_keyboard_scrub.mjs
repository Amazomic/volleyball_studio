import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const js=readFileSync(new URL("../../rust/volley-app/static/studio.js",import.meta.url),"utf8");
const start=js.indexOf("  // Left/right arrows scrub the one source-wide timeline");
const end=js.indexOf("  // Only text editing owns Space.",start);
assert.ok(start>=0&&end>start,"Global accelerated timeline scrub handler must exist");
assert.match(js,/const steps=\{PageDown:-30,PageUp:30\}/,
  "Focused timeline slider must not also apply an independent arrow seek");

let now=0,visible=true,nextFrame=1,duration=6000;
const queued=new Map(),documentHandlers=new Map(),windowHandlers=new Map(),seeks=[];
const s={project:"p",video:"match.mp4",videoKey:"p:match.mp4",seekAt:100,current:"a",generation:1};
const video={currentTime:100,readyState:2,src:"",getAttribute(){return this.src;},paused:false,pause(){this.paused=true;}};
const visited=[],aligned=[];
let mountedIds=["a","c","b"];
const list={querySelectorAll:()=>mountedIds.map(id=>({
  getAttribute:()=>id,click(){visited.push(id);s.current=id;}
}))};
const document={
  hidden:false,
  addEventListener:(name,handler,capture)=>documentHandlers.set(name+":"+!!capture,handler)
};
// Exercise the real compiled Rust WASM policy, not a JavaScript reimplementation.
const wasmBytes=readFileSync(new URL("../../rust/volley-app/static/volley_web.wasm",import.meta.url));
const engine=new WebAssembly.Instance(new WebAssembly.Module(wasmBytes),{}).exports;

const near=(actual,expected,message)=>assert.ok(Math.abs(actual-expected)<1e-8,message??(actual+" != "+expected));
for(const rate of [24,25,29.97,30,59.94,60,120]){
  const position=Math.round(100.25/rate*1e6)/1e6;
  near(engine.volley_preview_seek_step(position,1,60,1),position+0.1);
  near(engine.volley_preview_seek_step(position,-1,60,1),position-0.1);
  let time=position;
  for(let i=0;i<10;i++)time=engine.volley_preview_seek_step(time,1,60,1);
  near(time,position+1,"Ten steps must advance exactly one second");
  for(let i=0;i<10;i++)time=engine.volley_preview_seek_step(time,-1,60,1);
  near(time,position);
  assert.equal(engine.volley_preview_seek_step(0,-1,60,1),0);
  assert.ok(engine.volley_preview_seek_step(60,1,60,1)<60);
}
assert.equal(engine.volley_preview_seek_hold_delta(1,179,100),0);
assert.equal(engine.volley_preview_seek_hold_delta(1,180,100),0.1);
const window={VolleyballUi:{engine},
  addEventListener:(name,handler)=>windowHandlers.set(name,handler)};
const context={overlay:{presentedTime:null},
  timeline:{data:null},training:{active:false},
  rallyAtTimelineTime:(position,direction=0)=>direction<0?{candidate_id:"past"}:direction>0?{candidate_id:"future"}:null,
  view:row=>{visited.push(row.candidate_id);s.current=row.candidate_id;},
  followSequenceRally:async()=>{},
  document,window,s,ui:{video,list},alignActiveRally:()=>aligned.push(s.current),performance:{now:()=>now},
  previewIsVisible:()=>visible&&!document.hidden,
  timelineDuration:()=>duration,previewLoad:{sourceFps:60},fps:()=>30,
  loadMore:async()=>{mountedIds.push("d");s.canLoadMore=false;},

  seekTimeline:(position,keyboard)=>{
    assert.equal(keyboard,true,"Keyboard must use source-wide paused seek");
    s.seekAt=Math.min(duration,Math.max(0,position));
    video.currentTime=s.seekAt;
    seeks.push({time:now,position:s.seekAt});
  },
  requestAnimationFrame:callback=>{
    const id=nextFrame++;
    queued.set(id,callback);
    return id;
  },
  cancelAnimationFrame:id=>queued.delete(id)
};
let playbackToggles=0;
context.toggleVideoPlayback=()=>{playbackToggles++;};
const spaceEnd=js.indexOf('  ui.video.addEventListener("keydown"',end);
const handlers=[];
document.addEventListener=(name,handler,capture)=>{
  const key=name+":"+!!capture;
  if(key==="keydown:true")handlers.push(handler);
  else documentHandlers.set(key,handler);
};
runInNewContext(js.slice(start,spaceEnd)+"\nthis.arrowScrub=arrowScrub;",context);
documentHandlers.set("keydown:true",event=>{for(const handler of handlers)handler(event);});
const down=documentHandlers.get("keydown:true");
const up=documentHandlers.get("keyup:true");
assert.equal(typeof down,"function");
assert.equal(typeof up,"function");
const key=(value,options={})=>{
  const event={
    key:value,target:{tagName:"DIV",isContentEditable:false},
    shiftKey:false,altKey:false,ctrlKey:false,metaKey:false,
    isComposing:false,repeat:false,prevented:0,stopped:0,
    preventDefault(){this.prevented++;},
    stopPropagation(){this.stopped++;},
    ...options
  };
  down(event);
  return event;
};
const release=value=>up({key:value});
const advanceTo=endTime=>{
  while(now<endTime){
    now=Math.min(now+16,endTime);
    const frames=[...queued.values()];
    queued.clear();
    for(const frame of frames)frame(now);
  }
};

let event=key("ArrowRight");
assert.ok(Math.abs(s.seekAt-100.1)<1e-8,"A quick right-arrow press advances exactly 100 ms");
const firstPosition=s.seekAt;
assert.equal(event.prevented,1);
assert.equal(event.stopped,1);
assert.equal(video.paused,true,"Arrow seek pauses playback immediately");
key("ArrowRight",{repeat:true});
assert.equal(seeks.length,1,"OS key-repeat must not cause repeated base seeks");
advanceTo(120);
assert.equal(s.seekAt,firstPosition,"A tap should not start a continuous seek");
release("ArrowRight");
advanceTo(600);
assert.equal(s.seekAt,firstPosition,"Seeking must stop on keyup");
assert.equal(queued.size,0);

now=700;
key("ArrowRight");
const secondPosition=s.seekAt;
advanceTo(1900);
const afterEarly=s.seekAt;
advanceTo(3400);
const afterLate=s.seekAt;
const earlyPerSecond=(afterEarly-secondPosition)/(1.2);
const latePerSecond=(afterLate-afterEarly)/1.5;
assert.ok(afterEarly-secondPosition>2,"Holding for 1.2 seconds must already move over two video seconds");
assert.ok(latePerSecond>earlyPerSecond*2,
  "Holding a direction must accelerate exponentially over time");
release("ArrowRight");
const settled=s.seekAt;
advanceTo(3500);
assert.equal(s.seekAt,settled);

key("ArrowLeft",{shiftKey:true});
near(s.seekAt,settled-0.1,
  "Shift+Left also moves exactly 100 ms");
release("ArrowLeft");
const beforeIgnored=s.seekAt;
for(const target of [
  {tagName:"INPUT",type:"text"}, {tagName:"TEXTAREA"}, {tagName:"SELECT"},
  {tagName:"DIV",isContentEditable:true}
]){
  const ignored=key("ArrowRight",{target});
  assert.equal(ignored.prevented,0,"Editable fields keep native arrow behavior");
}
assert.equal(s.seekAt,beforeIgnored);
for(const mode of ["processed","raw","spatial"]){
  const target={tagName:"BUTTON",id:"studio-overlay-"+mode,ariaSelected:"true",
    closest:selector=>selector==="#studio-preview-view"?{}:null};
  const before=s.seekAt;
  const toggles=playbackToggles;
  assert.equal(key(" ",{code:"Space",target}).prevented,1,"Space must play/pause after choosing "+mode);
  assert.equal(key(" ",{code:"Space",target,repeat:true}).prevented,1);
  assert.equal(playbackToggles,toggles+1);
  assert.equal(key("ArrowRight",{target}).prevented,1);
  near(s.seekAt,before+0.1);
  release("ArrowRight");
  assert.equal(key("ArrowLeft",{target}).prevented,1);
  release("ArrowLeft");
  near(s.seekAt,before);
  assert.equal(key("ArrowDown",{target}).prevented,1);
  assert.equal(visited.at(-1),"c");
  assert.equal(key("ArrowUp",{target}).prevented,1);
  assert.equal(visited.at(-1),"a");
  assert.equal(target.ariaSelected,"true","Keyboard never switches the overlay tab");
}
visited.length=0;aligned.length=0;

for(const target of [
  {tagName:"INPUT",type:"range"},
  {tagName:"DIV",closest:selector=>selector===".rally-card-progress"?{}:null},
  {tagName:"BUTTON"}
]){
  const before=s.seekAt;
  const consumed=key("ArrowRight",{target});
  assert.equal(consumed.prevented,1);
  near(s.seekAt,before+0.1);
  release("ArrowRight");
}
video.src="blob:fragment";
const beforeFragment=video.currentTime;
key("ArrowRight");
near(s.seekAt,beforeFragment+0.1,"Fragments use the same time step");
release("ArrowRight");
video.src="/api/video-media?playback=compatible";
const beforeCompatible=video.currentTime;
key("ArrowRight");
near(s.seekAt,beforeCompatible+0.1,"Compatibility copies use the same time step");
release("ArrowRight");
video.src="";
const beforeArrows=s.seekAt;
for(let i=0;i<10;i++){key("ArrowRight");release("ArrowRight");}
near(s.seekAt,beforeArrows+1,"Ten right-arrow presses must advance one second");
for(let i=0;i<10;i++){key("ArrowLeft");release("ArrowLeft");}
near(s.seekAt,beforeArrows,"Ten left-arrow presses must restore the position");
video.seeking=true;
video.currentTime=0;
{key("ArrowRight");release("ArrowRight");}
near(s.seekAt,beforeArrows+0.1,"A pending seek must advance from its requested target");
video.seeking=false;
video.currentTime=s.seekAt;
video.paused=false;
context.overlay.presentedTime=s.seekAt-0.02;
const displayed=context.overlay.presentedTime;
{key("ArrowRight");release("ArrowRight");}
near(s.seekAt,displayed+0.1,"Playing step starts at the displayed video frame");
assert.equal(video.paused,true);
context.overlay.presentedTime=null;
const afterControls=s.seekAt;
key("ArrowLeft",{ctrlKey:true});
assert.equal(s.seekAt,afterControls,"OS modifier combinations remain available");
visible=false;
key("ArrowRight");
assert.equal(s.seekAt,afterControls,"A hidden preview must ignore arrow seeks");
visible=true;

key("ArrowRight");
advanceTo(4000);
windowHandlers.get("blur")();
const onBlur=s.seekAt;
advanceTo(5000);
assert.equal(s.seekAt,onBlur,"Window blur must cancel an active scrub");
key("ArrowLeft");
document.hidden=true;
documentHandlers.get("visibilitychange:false")();
const onHide=s.seekAt;
advanceTo(5600);
assert.equal(s.seekAt,onHide,"Background tabs must cancel an active scrub");

document.hidden=false;
key("ArrowRight");
const beforeSourceSwitch=s.seekAt;
s.generation++;
advanceTo(6100);
assert.equal(s.seekAt,beforeSourceSwitch,"A held key must not seek a different video or analysis");
assert.equal(queued.size,0);
assert.equal(key("ArrowDown").prevented,1);
assert.deepEqual(visited,["c"],"Down follows mounted order, not time or ID sorting");
key("ArrowDown",{repeat:true});
assert.deepEqual(visited,["c"]);
key("ArrowDown");
assert.deepEqual(visited,["c","b"]);
s.canLoadMore=true;
key("ArrowDown");
await new Promise(setImmediate);
assert.deepEqual(visited,["c","b","d"],"Down loads the next page at the list boundary");
key("ArrowUp");
assert.deepEqual(visited,["c","b","d","b"]);
assert.deepEqual(aligned,visited,"Only keyboard navigation aligns the active card");
key("ArrowLeft");
release("ArrowLeft");
s.current="";
key("ArrowUp");
assert.equal(visited.at(-1),"c","Navigation retains its anchor after leaving a rally");

context.timeline.data={rallies:[{candidate_id:"past"},{candidate_id:"future"}]};
s.items=[];
s.current="";
s.keyboardRallyAnchor=null;
video.currentTime=150;
key("ArrowUp");
assert.equal(visited.at(-1),"past","Up in a timeline gap selects the preceding rally");
s.current="b";
video.currentTime=150;
key("ArrowDown");
assert.equal(visited.at(-1),"future","Down in a timeline gap ignores stale card selection");
video.seeking=true;
s.seekAt=151;
video.currentTime=5;
context.rallyAtTimelineTime=(position,direction=0)=>{
  assert.equal(position,151,"Pending seek uses the requested timeline position");
  return direction<0?{candidate_id:"past"}:null;
};
key("ArrowUp");
assert.equal(visited.at(-1),"past");
const visitedCount=visited.length;
key("ArrowDown");
assert.equal(visited.length,visitedCount,"No following rally means no jump");
video.seeking=false;
context.timeline.data=null;

const seekStart=js.indexOf("  const seekTimeline=");
const seekEnd=js.indexOf("  const timelinePosition=",seekStart);
const state={project:"p",video:"match.mp4",videoKey:"p:match.mp4",run:"r",
  current:"a",clipStart:5,clipEnd:10,stopAt:10,playbackMode:"once",seekAt:9.999};
const media={readyState:2,currentTime:9.999,paused:true};
const seekContext={s:state,ui:{video:media,viewTitle:{},viewDescription:{},videoTime:{},
  events:{},emptyVideo:{classList:{add(){}}}},overlay:{raw:false,source:{}},
  timeline:{data:{},playhead:{style:{}}},timelineDuration:()=>20,
  cards(){},drawTimeline(){},rallyAtTimelineTime:()=>null,wipe(){},fps:()=>30,
  prefetchOverlayAtFrame(){},timeLabel:String};
runInNewContext(js.slice(seekStart,seekEnd)+"\nthis.seekTimeline=seekTimeline;",seekContext);
seekContext.seekTimeline(9.998,true);
assert.equal(state.current,"a","Within the selected rally, preserve selection");
assert.equal(state.stopAt,10);
seekContext.seekTimeline(10.001,true);
assert.equal(media.currentTime,10.001,"Keyboard can leave a rally in once mode");
assert.equal(state.stopAt,null);
assert.equal(state.current,"");
seekContext.seekTimeline(20,true);
assert.equal(media.currentTime,20,"No artificial 50 ms gap at the video end");
seekContext.seekTimeline(-1,true);
assert.equal(media.currentTime,0);
seekContext.timeline.data=null;state.run="";
seekContext.seekTimeline(0.001,true);
assert.equal(media.currentTime,0.001,"Keyboard works without CPU results");

state.run="r";seekContext.timeline.data={};state.analysisOffset=2;
let follows=0,redraws=0;
seekContext.cards=()=>{redraws++;};
seekContext.rallyClipFrames=row=>({start:row.start_frame,end:row.end_frame});
seekContext.renderRallyTouches=()=>{};
seekContext.followSequenceRally=async manual=>{assert.equal(manual,true);follows++;};
seekContext.rallyAtTimelineTime=position=>position>=12&&position<14?
  {candidate_id:"b",start_frame:300,end_frame:359}:null;
seekContext.seekTimeline(12.5);
assert.equal(state.current,"b","Pointer seek selects the rally containing the playhead");
assert.equal(state.clipStart,12,"Clip boundaries use analysis offset");
assert.equal(state.clipEnd,14);
assert.equal(state.stopAt,14);
assert.equal(media.currentTime,12.5,"Selection does not jump to the beginning");
assert.equal(media.paused,true,"Seeking does not start paused video");
assert.equal(follows,1);
seekContext.seekTimeline(13);
assert.equal(redraws,1,"Dragging within a rally must not rebuild the cards");
assert.equal(follows,1);
seekContext.seekTimeline(13.1,false,true);
assert.equal(redraws,1);
assert.equal(follows,2,"A fresh pointer press reveals even the already selected card");
seekContext.seekTimeline(14.1);
assert.equal(state.current,"","A gap clears the active rally");
assert.equal(state.stopAt,null);
state.playbackMode="free";
seekContext.seekTimeline(12.1,true);
assert.equal(state.current,"b","Keyboard crossing into a rally selects it");
assert.equal(state.stopAt,null,"Free playback remains unrestricted");
assert.equal(follows,3);

const lookupStart=js.indexOf("  const rallyAtTimelineTime=");
const lookupEnd=js.indexOf("  const schedulePreviewRecovery=",lookupStart);
const lookupContext={window:{VolleyballUi:{engine,isReady:()=>true}},s:{analysisOffset:2},training:{active:false},fps:()=>30,
  timeline:{data:{rallies:[{candidate_id:"b",start_frame:300,end_frame:359},
    {candidate_id:"c",start_frame:360,end_frame:419}]}}};
runInNewContext(js.slice(lookupStart,lookupEnd)+"\nthis.lookup=rallyAtTimelineTime;",lookupContext);
assert.equal(lookupContext.lookup(11.999),null);
assert.equal(lookupContext.lookup(12).candidate_id,"b");
assert.equal(lookupContext.lookup(13.999).candidate_id,"b","Last frame remains selected for its full duration");
assert.equal(lookupContext.lookup(14).candidate_id,"c","Adjacent rally starts at its exact boundary");
assert.equal(lookupContext.lookup(16),null);
assert.equal(lookupContext.lookup(16,-1).candidate_id,"c");
assert.equal(lookupContext.lookup(16,1),null);
assert.equal(lookupContext.lookup(11.9,-1),null);
assert.equal(lookupContext.lookup(11.9,1).candidate_id,"b");
lookupContext.timeline.data={rallies:[{candidate_id:"b",start_frame:300,end_frame:359},
  {candidate_id:"c",start_frame:600,end_frame:629}]};
assert.equal(lookupContext.lookup(15,-1).candidate_id,"b");
assert.equal(lookupContext.lookup(15,1).candidate_id,"c");
lookupContext.timeline.data={rallies:[{candidate_id:"d",start_frame:0,end_frame:29}]};
lookupContext.s.analysisOffset=80;
assert.equal(lookupContext.lookup(12),null,"Previous video index must be discarded");
assert.equal(lookupContext.lookup(80).candidate_id,"d");
assert.equal(lookupContext.lookup(81),null);
lookupContext.timeline.data=null;
assert.equal(lookupContext.lookup(80),null);

const alignStart=js.indexOf("  const alignActiveRally=");
const alignEnd=js.indexOf("  const view=",alignStart);
const rail={scrollTop:50,clientTop:1,getBoundingClientRect:()=>({top:100}),
  querySelector:()=>({getBoundingClientRect:()=>({top:350})})};
const railContext={ui:{list:rail}};
runInNewContext(js.slice(alignStart,alignEnd)+"\nthis.align=alignActiveRally;",railContext);
railContext.align();
assert.equal(rail.scrollTop,299,"Active card is aligned to the top of its own scrolling rail");
console.log("Studio preview keyboard: 100 ms steps, acceleration, pause, cross-rally seek, ordered navigation and active-card alignment: OK");
