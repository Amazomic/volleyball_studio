import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import vm from "node:vm";

const js=readFileSync(new URL("../../rust/volley-app/static/studio_tabs.js",import.meta.url),"utf8");
const document={createElementNS(namespace,tag){
  assert.equal(namespace,"http://www.w3.org/2000/svg");
  return {tag,attrs:{},children:[],setAttribute(key,value){this.attrs[key]=String(value);},append(child){this.children.push(child);}};
}};
const context=vm.createContext({document});
vm.runInContext(js.slice(js.indexOf("const pipelineGlyphs="),js.indexOf("const pipelineId="))+"this.icon=pipelineIcon;",context);
const publish=context.icon("publish");
assert.equal(publish.attrs.viewBox,"0 0 24 24");
assert.equal(publish.attrs.stroke,"currentColor");
assert.equal(publish.attrs["aria-hidden"],"true");
assert.equal(publish.children[0].attrs.d,"M10 4H5a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-5");
assert.equal(publish.children[1].attrs.d,"m10 11 5 3-5 3z");
assert.equal(publish.children[2].attrs.d,"M14 9l7-7m-6 0h6v6");
console.log("Publish rallies video and outgoing arrow icon: PASS");
