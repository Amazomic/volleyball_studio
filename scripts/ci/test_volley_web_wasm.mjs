// End-to-end execution of the actual Rust-compiled client binary.
// No fake WASM stubs, no browser runtime or npm dependencies required.
import { readFile, readdir } from "node:fs/promises";
import assert from "node:assert/strict";
const path = new URL("../../rust/volley-app/static/volley_web.wasm",import.meta.url);
const bytes = await readFile(path);
assert.equal(bytes.subarray(0,4).toString("hex"),"0061736d");
assert.ok(bytes.length>1000&&bytes.length<1048576);
const {instance} = await WebAssembly.instantiate(bytes,{});
const e=instance.exports;
assert.equal(e.volley_web_api_version(),1);
assert.equal(e.volley_selection_limit(),80);
const encoder=new TextEncoder(),decoder=new TextDecoder();
function buffer(){
  const ptr=e.volley_id_buffer_ptr();
  return new Uint8Array(e.memory.buffer,ptr,24);
}
function write(id){
  assert.equal(id.length,24);
  buffer().set(encoder.encode(id));
}
function read(index){
  assert.equal(e.volley_selection_at(index),1);
  return decoder.decode(buffer());
}
e.volley_selection_clear();
assert.equal(e.volley_selection_count(),0);
const a="0123456789abcdef01234567";
const b="abcdef0123456789abcdef01";
write(a);assert.equal(e.volley_selection_add(),1);
write(b);assert.equal(e.volley_selection_add(),1);
write(a);assert.equal(e.volley_selection_add(),1); // no duplicate
assert.equal(e.volley_selection_count(),2);
assert.equal(read(0),a);
assert.equal(read(1),b);
assert.equal(e.volley_selection_at(2),0);
write(a);assert.equal(e.volley_selection_contains(),1);
assert.equal(e.volley_selection_remove(),1);
assert.equal(e.volley_selection_count(),1);
assert.equal(read(0),b);
write(a.toUpperCase());
assert.equal(e.volley_selection_add(),0);
e.volley_selection_clear();
for(let i=0;i<80;i++){
  write(i.toString(16).padStart(24,"0"));
  assert.equal(e.volley_selection_add(),1);
}
write("f".repeat(24));
assert.equal(e.volley_selection_add(),-1);
assert.equal(e.volley_selection_count(),80);
assert.equal(read(0),"0".repeat(24));
assert.equal(read(79),(79).toString(16).padStart(24,"0"));
e.volley_selection_clear();
assert.equal(e.volley_selection_count(),0);
// The compiled WASM validates the current routing, browser-only
// visual settings, stale async response epochs and every RU/EN text entry.
assert.equal(e.volley_ui_api_version(),1);
assert.equal(e.volley_ui_tab_count(),6);
e.volley_ui_reset();
assert.equal(e.volley_ui_get(0),0);
assert.equal(e.volley_ui_set(0,4),1);
assert.equal(e.volley_ui_get(0),4);
assert.equal(e.volley_ui_set(0,5),1);
assert.equal(e.volley_ui_get(0),5);
assert.equal(e.volley_ui_set(0,6),0);
for(let key=1;key<=4;key++){
  assert.equal(e.volley_ui_set(key,1),1);
  assert.equal(e.volley_ui_get(key),1);
  assert.equal(e.volley_ui_set(key,2),0);
}
assert.equal(e.volley_ui_get(6),-1);
const epoch1=e.volley_ui_begin_load(2);
const epoch2=e.volley_ui_begin_load(2);
assert.ok(epoch1>0&&epoch2>epoch1);
assert.equal(e.volley_ui_current_load(2,epoch1),0);
assert.equal(e.volley_ui_current_load(2,epoch2),1);
assert.equal(e.volley_ui_begin_load(6),0);
const words=e.volley_ui_text_count();
assert.ok(words>160&&words<2048,"Expected substantial Rust-owned bilingual UI strings");
const sourceKeys=new Set(),allWords=[];
function encodedText(index){
  assert.equal(e.volley_ui_text_copy(index),1);
  const ptr=e.volley_ui_text_ptr(),len=e.volley_ui_text_len();
  assert.ok(len>0&&len<=512);
  return decoder.decode(new Uint8Array(e.memory.buffer,ptr,len));
}
for(let i=0;i<words;i++){
  assert.equal(e.volley_ui_set(1,0),1);
  const ru=encodedText(i);
  assert.equal(e.volley_ui_set(1,1),1);
  const en=encodedText(i);
  assert.ok(!sourceKeys.has(ru),"Duplicate Russian source translation: "+ru);
  assert.ok(ru.length&&en.length);
  sourceKeys.add(ru);allWords.push([ru,en]);
}
assert.equal(new Set(allWords.map(([,english])=>english)).size,allWords.length,
  "Every English UI phrase must have one unambiguous Russian reverse translation");
assert.ok(allWords.some(pair=>pair[0]==="Быстрый рилс"&&pair[1]==="Quick Reel"));
assert.ok(allWords.some(pair=>pair[0].includes("ID предварительные")
  &&pair[1].includes("IDs are provisional")));
assert.equal(e.volley_ui_text_copy(words),0);
assert.equal(e.volley_ui_text_len(),0);
e.volley_ui_reset();
assert.equal(e.volley_ui_get(1),0);
assert.equal(e.volley_ui_current_load(2,epoch2),0);
// Inventory the real static DOM: all concise visible Russian controls
// should be in the Rust/WASM-owned translation catalogue, not JS literals.
const html=await readFile(new URL("../../rust/volley-app/static/studio.html",import.meta.url),"utf8");
const visible=[...html.matchAll(/>([^<>]+)</gu)]
  .map(m=>m[1].replaceAll("&nbsp;"," ").trim())
  .filter(t=>/[А-Яа-яЁё]/u.test(t));
const translated=sourceKeys;
const normal=s=>s.replace(/^(?:[↻↗‹›]\s*|\d+[.]\s+)+/gu,"").trim();
const untranslated=[...new Set(visible.map(normal))].filter(t=>t&&!translated.has(t));
console.log("Rust/WASM static HTML coverage:",
  [...new Set(visible.map(normal))].length-untranslated.length,
  "/",[...new Set(visible.map(normal))].length,"texts");
if(untranslated.length)console.log("Untranslated static phrases:",untranslated.join(" || "));
assert.ok(untranslated.length<=12,"Untranslated top-level static UI text exceeds translation budget");
const attrs=[...html.matchAll(/(?:aria-label|aria-description|aria-valuetext|aria-roledescription|title|placeholder|alt|value)="([^"]+)"/gu)]
  .map(m=>m[1]).filter(t=>/[А-Яа-яЁё]/u.test(t));
const missingAccessibility=[...new Set(attrs)].filter(t=>!translated.has(t));
assert.deepEqual(missingAccessibility,[],
  "Every Russian accessible label, description, value, title, placeholder and alt text must have an English translation");
assert.deepEqual(untranslated,[],
  "Every static visible Russian HTML label must be translated by the Rust/WASM catalogue");

const hintTags=[...html.matchAll(/<[^>]*data-analysis-hint="[^"]*"[^>]*>/gs)].map(match=>match[0]);
const missingHintPairs=hintTags.filter(tag=>!/\bdata-analysis-hint-en="/u.test(tag));
assert.deepEqual(missingHintPairs,[],
  "Every Russian analysis hint must provide its English data-analysis-hint-en counterpart");

const translations=new Map(allWords);
const escapeRegex=value=>value.replace(/[.*+?^$()|[\]\\{}]/gu,"\\$&");
const wordCharacter=/[\p{L}\p{N}_]/u;
const phraseKeys=[...translations.keys()].filter(key=>key.length>=3||key==="из").sort((a,b)=>b.length-a.length);
const phrasePattern=new RegExp(phraseKeys.map(key=>{
  const left=wordCharacter.test(key[0])?"(?<![\\p{L}\\p{N}_])":"";
  const last=key[key.length-1];
  const right=wordCharacter.test(last)?"(?![\\p{L}\\p{N}_])":"";
  return left+escapeRegex(key)+right;
}).join("|"),"gu");
function translateFragment(value){
  const trimmed=value.trim();
  if(!trimmed)return value;
  const exact=translations.get(trimmed);
  if(exact!==undefined){
    const leading=value.match(/^\s*/u)?.[0]||"";
    const trailing=value.match(/\s*$/u)?.[0]||"";
    return leading+exact+trailing;
  }
  phrasePattern.lastIndex=0;
  return value.replace(phrasePattern,match=>translations.get(match)??match);
}
const staticRoot=new URL("../../rust/volley-app/static/",import.meta.url);
const jsNames=(await readdir(staticRoot)).filter(name=>name.endsWith(".js"));
const uiSink=/\.textContent|\.innerHTML|\.title\s*=|setAttribute\(\s*["'](?:aria-label|aria-description|aria-valuetext|aria-roledescription|title|placeholder|alt)|\b(?:message|setStatus|setBanner|showStatus|showMessage|show|notify|toast)\s*\(|statusLabel|statuses\s*=|const labels\s*=|VolleyballUi\.translate|const (?:note|message|label|title)\s*=|fillText\(|overlayMessage\(|cpuTouchStyle|floorContactLabel|groundContactAppearance|trainingNames|manualTouchKinds|fillZone\(/u;
const literalPattern=/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/gu;
const dynamicUiLiterals=new Set();
for(const name of jsNames){
  const source=await readFile(new URL(name,staticRoot),"utf8");
  for(const line of source.split(/\r?\n/u)){
    if(!uiSink.test(line)||line.includes("document.documentElement.lang"))continue;
    for(const match of line.matchAll(literalPattern)){
      const value=match[0].slice(1,-1).trim();
      if(value.length>1&&/[А-Яа-яЁё]/u.test(value))dynamicUiLiterals.add(value);
    }
  }
}
const untranslatedDynamic=[...dynamicUiLiterals]
  .filter(value=>/[А-Яа-яЁё]/u.test(translateFragment(value)));
if(untranslatedDynamic.length)
  console.log("Untranslated dynamic UI phrases:",untranslatedDynamic.join(" || "));
assert.deepEqual(untranslatedDynamic,[],
  "Every Russian dynamic UI sink, status message, accessible label and canvas label must be translatable");
const uiRuntime=await readFile(new URL("../../rust/volley-app/static/studio_ui.js",import.meta.url),"utf8");
assert.match(uiRuntime,/attributes:\s*true/u,"Dynamic accessibility attributes must be observed");
assert.match(uiRuntime,/attributeFilter:\s*\[\.\.\.localizedAttributes,\s*"value"\]/u,
  "The observer must track localized accessibility attributes and button values");
console.log("Dynamic UI translation coverage: "+dynamicUiLiterals.size+"/"+dynamicUiLiterals.size+" source phrases");
console.log("WASM UI accessibility translation coverage: "+
  [...new Set(attrs)].length+"/"+[...new Set(attrs)].length+" labels");
console.log("Actual Rust/WASM UI: six tabs, validated preferences, load epochs, "+
  words+" full RU/EN text pairs and out-of-bounds checks passed");
console.log("Actual Rust/WebAssembly browser selection engine: 80-ID order, cap, dedup, revision-independent mutations and memory exports passed ("+bytes.length+" bytes)");
