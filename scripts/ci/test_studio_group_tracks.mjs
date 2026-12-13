import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";
import assert from "node:assert/strict";

const source=readFileSync(new URL("../../rust/volley-app/static/studio_tracks.js",import.meta.url),"utf8");
const start=source.indexOf('  groupButton.addEventListener("click",async()=>{');
const end=source.indexOf('  const reviewEdit=',start);
assert.ok(start>=0&&end>start);
let click;
const requests=[],notes=[],tasks=[],renders=[];
let finishFirst;
const first=new Promise(resolve=>{finishFirst=resolve;});
const state={busy:false,writable:true,token:1,unassignedIds:new Set([1,2])};
const context={state,groupButton:{addEventListener:(_,fn)=>{click=fn;}},reviewReady:()=>true,
  reviewThreshold:{value:"75"},unlock:()=>{},reidUnlock:()=>{},note:(...args)=>notes.push(args),
  window:{VolleyballTasks:{set:(...args)=>tasks.push(args),clear:key=>tasks.push([key,"clear"])}},
  renderGroupCards:()=>renders.push(state.grouping),
  post:async()=>{throw Error("Grouping must not extract embeddings");},
  refreshPhotoMatches:async()=>{throw Error("Grouping must not refresh photo matches");},
  reviewLoad:async options=>{requests.push(options.thresholdPercent);await first;return true;}};
runInNewContext(source.slice(start,end),context);
assert.doesNotMatch(source,/reviewThreshold\.addEventListener\("change"/,"Slider must not regroup before clicking");
assert.equal(requests.length,0);
const running=click();
assert.equal(state.grouping,true);
assert.equal(renders[0],true);
assert.equal(tasks[0][1].label,"Группировка ID");
assert.deepEqual(requests,[75]);
finishFirst();await running;
assert.match(notes.at(-1)[0],/75%/);
assert.equal(state.busy,false);
assert.equal(state.grouping,false);
assert.equal(renders.at(-1),false);
assert.equal(tasks.at(-1)[1],"clear");
context.reviewThreshold.value="82";
await click();
assert.deepEqual(requests,[75,82]);
const renderStart=source.indexOf("  const renderGroupCards=()=>{");
const renderEnd=source.indexOf('  galleryMore.addEventListener',renderStart);
const items={children:["photo"],append(item){this.children.push(item);}};
const galleryContext={state:{grouping:true,groups:[],groupLoaded:true,groupShown:24},galleryItems:items,galleryMore:{},
  reconcileTrackCards:(element,cards)=>{element.children=cards;},clear:element=>{element.children=[];},node:(tag,klass,text)=>({tag,klass,text}),
  visibleUnassigned:()=>true,sortBySimilarity:groups=>groups};
runInNewContext(source.slice(renderStart,renderEnd)+"\nthis.renderGroupCards=renderGroupCards;",galleryContext);
galleryContext.renderGroupCards();
assert.equal(items.children.length,2,"busy gallery retains its empty group status");
assert.match(items.children[0].text,/Обновление выполняется/);
assert.equal(galleryContext.galleryMore.hidden,true);
context.reviewLoad=async()=>{throw Error("сеть недоступна");};
await click();
assert.equal(state.grouping,false,"failed grouping restores the gallery");
assert.equal(tasks.at(-1)[1],"clear","failed grouping removes the sidebar task");
assert.equal(notes.at(-1)[1],true);
console.log("Grouping applies the selected threshold only on click using cached features: OK");
