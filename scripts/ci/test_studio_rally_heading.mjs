import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const html=readFileSync(new URL("../../rust/volley-app/static/studio.html",import.meta.url),"utf8");
const js=readFileSync(new URL("../../rust/volley-app/static/studio.js",import.meta.url),"utf8");
assert.match(html,/<aside class="rallies-panel" aria-label="Розыгрыши">/);
assert.match(html,/<div class="rallies-panel-titles"><strong>Розыгрыши<\/strong><span hidden><\/span><\/div>/);
const update=js.match(/const titles=document.querySelector\("#studio-preview-view \.rallies-panel-titles"\);\s*if\(titles\)\{[^}]+\}/)?.[0];
assert.ok(update);
const strong={},span={};
const reference={active:false};
const document={querySelector:()=>({querySelector:tag=>tag==="strong"?strong:span})};
for(const active of [false,true,false]){
  reference.active=active;
  runInNewContext(update,{document,reference});
  assert.equal(strong.textContent,active?"Эталонные розыгрыши":"Розыгрыши");
  assert.equal(span.hidden,!active);
  assert.equal(span.textContent,active?"Проверенные розыгрыши и касания":"");
}
console.log("PASS: preview rally heading and reference mode round trip");
