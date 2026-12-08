import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";
import assert from "node:assert/strict";

const root=new URL("../../rust/volley-app/static/",import.meta.url);
const tracks=readFileSync(new URL("studio_tracks.js",root),"utf8");
const tabs=readFileSync(new URL("studio_tabs.js",root),"utf8");
const html=readFileSync(new URL("studio.html",root),"utf8");
const handlers=new Map();
let loads=0,ready=true;
const state={project:"",tracksLoaded:false,loadingKey:null};
const ui={project:{value:"project"}};
const run={value:"run"};
const window={addEventListener:(name,fn)=>handlers.set(name,fn),
  VolleyballUi:{isReady:()=>ready,ready:new Promise(()=>{})}};
const start=tracks.indexOf("  const prepareTracks=");
assert.ok(start>=0);
const end=tracks.indexOf("})();",start);
runInNewContext(tracks.slice(start,end),{
  window,ui,state,get:()=>run,active:()=>false,loadVideos:()=>{loads++;},
  loadLibraryRoster:()=>{},loadPage:()=>{},note:()=>{}
});
handlers.get("volley:project-ready")();
assert.equal(loads,1,"Project selection must prepare tracks with Players hidden");
state.project="project";state.rallyRun="run";state.tracksLoaded=true;
handlers.get("volley:postprocessing-change")();
assert.equal(loads,1,"Same prepared CPU source must not trigger another background load");
run.value="new-run";
handlers.get("volley:postprocessing-change")();
assert.equal(loads,2,"A new CPU source must be prepared while hidden");
assert.match(tracks,/image\.loading="eager";image\.decoding="async"/);
assert.match(tabs,/img\.loading="eager";img\.decoding="async"/);
assert.match(html,/<video id="studio-video"[^>]*preload="auto"/);
console.log("Hidden player workspace and initial preview preloading: OK");

{
  const start=tabs.indexOf("  const loadPlayers=");
  const end=tabs.indexOf("  ui.playerForm.addEventListener",start);
  assert.ok(start>=0&&end>start);
  const state={playerGeneration:0,playersLoaded:false,playersLoading:null};
  const pending=[];
  let renders=0;
  const context={state,ui:{playerList:{replaceChildren(){}}},make:()=>({}),
    post:()=>new Promise(resolve=>pending.push(resolve)),renderPlayers:()=>renders++};
  runInNewContext(tabs.slice(start,end)+"\nthis.loadPlayers=loadPlayers;",context);
  const hidden=context.loadPlayers();
  assert.equal(context.loadPlayers(),hidden,"Entering Players joins the pending background read");
  assert.equal(pending.length,1);
  const refreshed=context.loadPlayers(true);
  pending[1]({players:[{id:"current"}],revision:"new"});
  await refreshed;
  pending[0]({players:[{id:"old"}],revision:"old"});
  await hidden;
  assert.equal(state.players[0].id,"current","An obsolete preload cannot replace newer library data");
  assert.equal(state.revision,"new");
  assert.equal(renders,1);
  assert.equal(state.playersLoading,null);
}
console.log("Player library preloading coalesces and rejects stale results: OK");
