import {readFile} from "node:fs/promises";
import {join} from "node:path";
import {fileURLToPath} from "node:url";
import {runInNewContext} from "node:vm";
import assert from "node:assert/strict";

const root=fileURLToPath(new URL("../..",import.meta.url));
const wasmFile=await readFile(join(root,"rust/volley-app/static/volley_web.wasm"));
const wasmBytes=wasmFile.buffer.slice(wasmFile.byteOffset,wasmFile.byteOffset+wasmFile.byteLength);
const source=await readFile(join(root,"rust/volley-app/static/studio_ui.js"),"utf8");
const marker="// Minimal browser adapters for the canonical Rust-compiled WASM UI state.";
const start=source.indexOf(marker);
assert.ok(start>=0,"Studio UI state-store IIFE must be present");
const runtimeCode=source.slice(start);
const tick=async()=>{for(let i=0;i<8;i++)await new Promise(resolve=>setImmediate(resolve));};

class FakeTextNode{
  constructor(value){this.nodeType=3;this.nodeValue=value;this.parentElement=null;}
}
class FakeElement{
  constructor(tag="div",attributes={}){
    this.nodeType=1;this.tagName=tag.toUpperCase();this.children=[];
    this.attributes=new Map(Object.entries(attributes).map(([key,value])=>[key,String(value)]));
    this.dataset={};this.listeners=new Map();this.parentElement=null;
    this.type=this.attributes.get("type")||"";this.value=this.attributes.get("value")||"";
    this.disabled=false;
  }
  append(...nodes){
    for(const node of nodes){node.parentElement=this;this.children.push(node);}
    return nodes.at(-1);
  }
  addEventListener(name,handler){
    const handlers=this.listeners.get(name)||[];
    handlers.push(handler);this.listeners.set(name,handlers);
  }
  dispatch(name){
    for(const handler of this.listeners.get(name)||[])
      handler({preventDefault(){},target:this});
  }
  setAttribute(name,value){
    const text=String(value);this.attributes.set(name,text);
    if(name==="type")this.type=text;
    if(name==="value")this.value=text;
  }
  getAttribute(name){return this.attributes.get(name)??null;}
  hasAttribute(name){return this.attributes.has(name);}
  removeAttribute(name){this.attributes.delete(name);}
  querySelectorAll(){
    const result=[];
    const visit=node=>{
      for(const child of node.children||[]){
        if(child.nodeType===1){result.push(child);visit(child);}
      }
    };
    visit(this);
    return result;
  }
  get textContent(){
    const collect=node=>node.nodeType===3?node.nodeValue:(node.children||[]).map(collect).join("");
    return collect(this);
  }
  set textContent(value){
    this.children=[];
    this.append(new FakeTextNode(String(value)));
  }
}
let activeObserver=null;
class FakeMutationObserver{
  constructor(callback){this.callback=callback;this.options=null;activeObserver=this;}
  observe(_target,options){this.options=options;}
  disconnect(){}
  trigger(records){this.callback(records);}
}
const NodeFilter={SHOW_TEXT:4,FILTER_ACCEPT:1,FILTER_REJECT:2};
const body=new FakeElement("body");
const documentElement=new FakeElement("html");
const title=new FakeElement("title");
title.append(new FakeTextNode("Volley Studio"));
const languageToggle=body.append(new FakeElement("button",{"aria-pressed":"false"}));
const labeledButton=body.append(new FakeElement("button",{
  "aria-label":"Выбрать касание и перейти к нему",
  title:"Открыть кадр в предпросмотре"
}));
const buttonInput=body.append(new FakeElement("input",{type:"button",value:"Удалить розыгрыш"}));
const textarea=body.append(new FakeElement("textarea",{placeholder:"Новое название проекта"}));
const image=body.append(new FakeElement("img",{alt:"Увеличенная фотография Track ID"}));
const progress=body.append(new FakeElement("div",{
  "aria-valuetext":"00:12.3 с на видео",
  "aria-description":"Предполагаемый контакт с поверхностью по траектории мяча. Не решение судьи.",
  "aria-roledescription":"Шкала розыгрыша. Ожидание касаний CPU"
}));
const status=body.append(new FakeElement("p"));
const statusText=status.append(new FakeTextNode("Загрузка розыгрыша 2 из 5…"));
const counter=body.append(new FakeElement("p"));
const counterText=counter.append(new FakeTextNode("Найдено: 12 · касания: 3"));
const document={
  body,documentElement,
  getElementById(id){return id==="studio-language-toggle"?languageToggle:null;},
  querySelector(selector){return selector==="title"?title:null;},
  querySelectorAll(){return [];},
  createTreeWalker(rootNode,_whatToShow,filter){
    const nodes=[];
    const visit=node=>{
      if(node.nodeType===3){
        if(!filter||filter.acceptNode(node)!==NodeFilter.FILTER_REJECT)nodes.push(node);
        return;
      }
      for(const child of node.children||[])visit(child);
    };
    visit(rootNode);
    let index=-1;
    return {
      currentNode:null,
      nextNode(){
        index++;
        if(index>=nodes.length)return false;
        this.currentNode=nodes[index];return true;
      }
    };
  }
};
const windowListeners=new Map();
const window={
  VolleyballStudioActivity:{
    fetch:async()=>({ok:true,arrayBuffer:async()=>wasmBytes})
  },
  addEventListener(name,handler){
    const handlers=windowListeners.get(name)||[];
    handlers.push(handler);windowListeners.set(name,handlers);
  },
  dispatchEvent(event){
    for(const handler of windowListeners.get(event.type)||[])handler(event);
    return true;
  }
};
class FakeCustomEvent{
  constructor(type,options={}){this.type=type;this.detail=options.detail;}
}
const storage=new Map();
const localStorage={
  getItem(key){return storage.get(key)??null;},
  setItem(key,value){storage.set(key,String(value));},
  removeItem(key){storage.delete(key);}
};
const context={
  window,document,localStorage,NodeFilter,MutationObserver:FakeMutationObserver,
  CustomEvent:FakeCustomEvent,WebAssembly,TextDecoder,Uint8Array,ArrayBuffer,
  queueMicrotask,console
};
runInNewContext(runtimeCode,context,{filename:"studio_ui.js"});
const ui=window.VolleyballUi;
assert.ok(ui,"Studio UI runtime must publish its API");
await ui.ready;
assert.equal(ui.isReady(),true);
assert.equal(ui.get("locale"),0);
assert.equal(languageToggle.disabled,false);
assert.equal(languageToggle.getAttribute("aria-pressed"),"false");
assert.ok(activeObserver?.options,"The DOM translation observer must be installed");
assert.equal(activeObserver.options.attributes,true,
  "The observer must react to dynamic accessibility attribute updates");
for(const name of ["aria-label","aria-description","aria-valuetext","aria-roledescription","title","placeholder","alt","value"])
  assert.ok(activeObserver.options.attributeFilter.includes(name),"Missing observer filter: "+name);


languageToggle.dispatch("click");
await tick();
assert.equal(ui.get("locale"),1);
assert.equal(ui.translate("Загрузка розыгрыша 2 из 5…"),"Loading rally 2 of 5…");
assert.equal(ui.translate("Найдено: 12 · касания: 3"),"Found: 12 · touches: 3");
assert.equal(languageToggle.getAttribute("aria-pressed"),"true");
assert.equal(statusText.nodeValue,"Loading rally 2 of 5…",
  "Mixed dynamic counters must translate inside one text node");
assert.equal(counterText.nodeValue,"Found: 12 · touches: 3");
assert.equal(labeledButton.getAttribute("aria-label"),"Select a touch and jump to it");
assert.equal(labeledButton.getAttribute("title"),"Open frame in Preview");
assert.equal(buttonInput.getAttribute("value"),"Delete rally");
assert.equal(textarea.getAttribute("placeholder"),"New project name",
  "Textarea placeholders must be translated even though textarea contents are excluded");
assert.equal(image.getAttribute("alt"),"Enlarged Track ID photo");
assert.equal(progress.getAttribute("aria-valuetext"),"00:12.3 s on video");
assert.equal(progress.getAttribute("aria-description"),
  "Probable surface contact inferred from the ball trajectory. Not a referee's decision.");
assert.equal(progress.getAttribute("aria-roledescription"),
  "Rally timeline. Waiting for CPU touches");

labeledButton.setAttribute("title","Показать привязанные Track ID игрока");
activeObserver.trigger([{type:"attributes",target:labeledButton,attributeName:"title"}]);
await tick();
assert.equal(labeledButton.getAttribute("title"),"Show the player's assigned Track IDs",
  "Existing title attributes must be translated when JS updates them");

progress.setAttribute("aria-valuetext","00:14.2 с на видео");
activeObserver.trigger([{type:"attributes",target:progress,attributeName:"aria-valuetext"}]);
await tick();
assert.equal(progress.getAttribute("aria-valuetext"),"00:14.2 s on video",
  "Dynamic aria-valuetext updates must be translated");

const dynamicStatus=body.append(new FakeElement("p"));
const dynamicStatusText=dynamicStatus.append(
  new FakeTextNode("Рассчитываем розыгрыши по сохранённой траектории мяча…")
);
activeObserver.trigger([{type:"childList",addedNodes:[dynamicStatus]}]);
await tick();
assert.equal(dynamicStatusText.nodeValue,
  "Calculating rallies from the saved ball trajectory…",
  "Newly inserted dynamic status nodes must be translated");

languageToggle.dispatch("click");
await tick();
assert.equal(ui.get("locale"),0);
assert.equal(languageToggle.getAttribute("aria-pressed"),"false");
assert.equal(statusText.nodeValue,"Загрузка розыгрыша 2 из 5…");
assert.equal(counterText.nodeValue,"Найдено: 12 · касания: 3");
assert.equal(labeledButton.getAttribute("title"),"Показать привязанные Track ID игрока");
assert.equal(progress.getAttribute("aria-valuetext"),"00:14.2 с на видео");
assert.equal(dynamicStatusText.nodeValue,
  "Рассчитываем розыгрыши по сохранённой траектории мяча…");

const englishNode=body.append(new FakeElement("p"));
const englishText=englishNode.append(new FakeTextNode("Project created. Opening…"));
activeObserver.trigger([{type:"childList",addedNodes:[englishNode]}]);
await tick();
assert.equal(englishText.nodeValue,"Проект создан. Открываем…",
  "English-origin dynamic text must also translate back to Russian");

labeledButton.setAttribute("aria-label","Delete rally");
activeObserver.trigger([{type:"attributes",target:labeledButton,attributeName:"aria-label"}]);
await tick();
assert.equal(labeledButton.getAttribute("aria-label"),"Удалить розыгрыш",
  "English-origin accessibility attributes must translate back to Russian");

languageToggle.dispatch("click");
await tick();
assert.equal(ui.get("locale"),1);
assert.equal(englishText.nodeValue,"Project created. Opening…",
  "Switching back to English must restore the original English source text");

console.log("Studio i18n runtime: bidirectional dynamic text, Canvas-facing strings, ARIA/title/alt/placeholder/value attributes and mutation updates passed.");
