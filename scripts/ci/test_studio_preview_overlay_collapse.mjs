import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const read=name=>readFileSync(new URL("../../rust/volley-app/static/"+name,import.meta.url),"utf8");
const html=read("studio.html"),css=read("studio.css"),js=read("studio.js");
const ids=["studio-overlay-filters-collapse","studio-overlay-actions-collapse"];
for(const [i,panel] of ["video-overlay-filters","video-overlay-actions"].entries()){
  const markup=html.match(new RegExp('<(?:div|fieldset)[^>]*class="'+panel+'(?: [^"]*)?"[^>]*>\\s*<button[^>]*id="'+ids[i]+'"[^>]*aria-expanded="true"'))?.[0];
  assert.ok(markup,panel+" starts expanded with its own first-child button");
  assert.ok(css.includes("."+panel+':has(>.video-overlay-collapse[aria-expanded="false"])>'),panel+" hides its contents when collapsed");
}
const buttons=Object.fromEntries(ids.map(id=>[id,{
  expanded:"true",checked:true,
  getAttribute(){return this.expanded;},
  setAttribute(name,value){if(name==="aria-expanded")this.expanded=value;},
  addEventListener(type,handler){assert.equal(type,"click");this.click=handler;}
}]));
const start=js.indexOf('  for(const id of ["studio-overlay-filters-collapse","studio-overlay-actions-collapse"])');
const end=js.indexOf("\n  }",start);
assert.ok(start>=0&&end>start,"Collapse event wiring exists");
runInNewContext(js.slice(start,end+4),{$:id=>buttons[id]});
const [filters,actions]=ids.map(id=>buttons[id]);
filters.click();assert.equal(filters.expanded,"false");assert.equal(actions.expanded,"true");
actions.click();assert.equal(actions.expanded,"false");
filters.click();assert.equal(filters.expanded,"true");assert.equal(actions.expanded,"false");
actions.click();assert.equal(actions.expanded,"true");
assert.equal(filters.checked,true);assert.equal(actions.checked,true);
console.log("PASS: independent preview controls collapse and expand");
