import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import vm from "node:vm";

const js=readFileSync(new URL("../../rust/volley-app/static/studio_tabs.js",import.meta.url),"utf8");
const body=js.slice(js.indexOf("const stageResultText="),js.indexOf("const stageProgressPercent="));
const context=vm.createContext({});
vm.runInContext(body+"this.format=stageResultText;",context);
const result=(stage,completed,total)=>context.format("identity",{reid_progress:{stage,completed,total}}, {}, 0, false, true);
assert.match(result("compare_tracks",12,48),/12\s*\/\s*48/);
assert.match(result("sample_crops",32,160),/32\s*\/\s*160/);
assert.match(result("sample_features",64,160),/64\s*\/\s*160/);
assert.doesNotMatch(result("save_matches",null,null),/0%|100%|0\/0/);
assert.doesNotMatch(context.format("identity",{reid_progress:{stage:"sample_features",completed:64,total:160},reid_remaining_ms:12500},{},0,false,true),/≈|13 с/);
assert.doesNotMatch(result("sample_features",64,160),/≈/);
console.log("ReID analysis progress: OK");
