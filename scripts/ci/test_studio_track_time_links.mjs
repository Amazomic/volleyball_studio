import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";
const read=name=>readFileSync(new URL("../../rust/volley-app/static/"+name,import.meta.url),"utf8");
const js=read("studio.js"),tracks=read("studio_tracks.js");
const start=js.indexOf("  const timeLabel=");
const end=js.indexOf("  const timelineDuration=",start);
const context={};
runInNewContext(js.slice(start,end)+"\nthis.format=preciseTimeLabel;",context);
assert.equal(context.format(5413.1),"1:30:13.1");
assert.equal(context.format(59.999),"00:59.9");
assert.equal(context.format(0),"00:00.0");
const markStart=tracks.indexOf("  const trackTimeMark=");
const markEnd=tracks.indexOf("  const renderRows=",markStart);
assert.ok(markStart>=0&&markEnd>markStart);
let opened;
const cardContext={node:(tag,klass,text)=>({tag,klass,text,addEventListener(_,fn){this.click=fn;}}),
  state:{project:"p",video:"v",rallyRun:"r"},
  window:{VolleyballStudioTimeLabel:context.format,VolleyballStudioOpenTrackTime:target=>{opened=target;}}};
runInNewContext(tracks.slice(markStart,markEnd)+"\nthis.mark=trackTimeMark;",cardContext);
for(const row of [{best_time_sec:5413.1},{best_time_sec:5413.1,assigned_player_id:"a",identity_conflict:true}]){
  const button=cardContext.mark(row);
  assert.equal(button.tag,"button");
  assert.equal(button.text,"1:30:13.1");
  button.click();
  assert.equal(JSON.stringify(opened),JSON.stringify({project_id:"p",video:"v",rally_run_id:"r",seconds:5413.1}));
}
assert.equal(cardContext.mark({best_time_sec:null}),null);
console.log("Track ID time links: OK");

const openStart=js.indexOf("  const openTrackTime=");
const openEnd=js.indexOf("  window.VolleyballStudioOpenTrackTime=",openStart);
const calls=[];
const s={project:"p",video:"other",run:"old",chain:{runToAnalysis:new Map([["r","a"]])}};
const timeline={data:null};
const navContext={s,timeline,ui:{analysis:{},video:{pause:()=>calls.push("pause")}},
  refreshPicker:()=>{},setAnalysis:async(run,exact,video)=>{calls.push(["source",run,exact,video]);s.run=run;s.video=video;},
  loadTimeline:async()=>{calls.push("timeline");timeline.data={};},previewLoad:{autoplay:true},
  $:()=>({click:()=>calls.push("preview")}),seekTimeline:(...args)=>calls.push(args)};
runInNewContext(js.slice(openStart,openEnd)+"\nthis.open=openTrackTime;",navContext);
await navContext.open({project_id:"p",video:"v",rally_run_id:"r",seconds:5413.1});
assert.deepEqual(calls,[["source","r",true,"v"],"timeline","preview","pause",[5413.1,false,true]]);
assert.equal(navContext.previewLoad.autoplay,false);
await assert.rejects(navContext.open({project_id:"other",video:"v",rally_run_id:"r",seconds:0}));
