import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const html=readFileSync(new URL("../../rust/volley-app/static/studio.html",import.meta.url),"utf8");
const js=readFileSync(new URL("../../rust/volley-app/static/studio.js",import.meta.url),"utf8");
const query=js.slice(js.indexOf("  const rallyListQuery="),js.indexOf("  const loadPage="));
const entries=js.slice(js.indexOf("  const projectRallyEntries="),js.indexOf("  const openProjectRally="));
const next=js.slice(js.indexOf("  const nextListedRally="),js.indexOf("  const advanceProjectRally="));
const ui={filter:{value:"all"}},s={rallySortReversed:false,run:"a",current:"",items:[],marksLoaded:true,gold:new Set(["a1","a3"])};
const api=runInNewContext(query+entries+next+"\n({rallyListQuery,projectRallyEntries,nextListedRally})",{
  s,ui,rallyClipFrames:row=>({start:row.start_frame,end:row.end_frame})
});
const row=(candidate_id,start_frame,end_frame,motion_event_count)=>({candidate_id,start_frame,end_frame,motion_event_count});
const a=[row("a1",0,10,2),row("a2",20,59,5),row("a3",70,80,2)],b=[row("b1",0,25,3),row("b2",30,39,1)];
const sources=[{run:"a",rows:a,fps:10},{run:"b",rows:b,fps:20,marked:new Set(["b1"])}];
s.projectRallies=new Map(sources.map(source=>[source.run,source]));
const cases=[
  ["all","time","time_desc",["a1","a2","a3","b1","b2"]],
  ["duration_desc","duration_desc","duration_asc",["a2","b1","a1","a3","b2"]],
  ["touches_desc","touches_desc","touches_asc",["a2","b1","a1","a3","b2"]],
  ["marked","time","time_desc",["a1","a3","b1"]]
];
for(const [filter,forward,backward,ids] of cases){
  ui.filter.value=filter;
  for(const reversed of [false,true]){
    s.rallySortReversed=reversed;
    const expected=reversed?[...ids].reverse():ids;
    assert.equal(api.rallyListQuery().sort_by,reversed?backward:forward);
    assert.equal(api.rallyListQuery().gold_filter,filter==="marked"?"marked":"all");
    const result=api.projectRallyEntries(sources,"a",[],s.gold,filter,reversed);
    assert.deepEqual(Array.from(result,entry=>entry.item.candidate_id),expected);
    s.current=expected.find(id=>id.startsWith("a"));
    assert.equal(api.nextListedRally()?.item.candidate_id,expected[expected.indexOf(s.current)+1]);
  }
}
assert.match(html,/<option value="duration_desc">Длительность<\/option>/);
assert.match(html,/<option value="touches_desc">Касания<\/option>/);
assert.match(html,/<button[^>]*id="studio-sort-direction"[^>]*aria-pressed="false"/);
assert.match(js,/sortDirection\.addEventListener\("click"/);
console.log("PASS: all four filters, global reverse order, ties and playback sequence");
