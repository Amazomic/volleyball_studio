import assert from "node:assert/strict";
import vm from "node:vm";
import {readFileSync} from "node:fs";

const css=readFileSync(new URL("../../rust/volley-app/static/studio.css",import.meta.url),"utf8");
const flow=readFileSync(new URL("../../rust/volley-app/static/studio_tabs.js",import.meta.url),"utf8");
const rule=selector=>{
  const escaped=selector.replace(/[.*+?^${}()|[\]\\]/g,"\\$&");
  const match=css.match(new RegExp(escaped+"\\{([^}]*)\\}"));
  assert.ok(match,"Missing CSS rule "+selector);
  return match[1];
};
for(const match of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)){
  if(match[1].includes(".analysis-flow-edge"))assert.doesNotMatch(match[2],/stroke-dasharray|stroke-dashoffset/,"Every arrow must remain solid");
}
assert.match(rule(".analysis-flow-edge.is-active"),/stroke:var\(--flow-active\);stroke-width:2\.2;opacity:1;animation:analysis-flow-pulse .8s ease-in-out infinite/);
assert.match(css,/@keyframes analysis-flow-pulse\{0%,100%\{opacity:1\}50%\{opacity:\.6\}\}/);
assert.match(css,/@media\(prefers-reduced-motion:reduce\)\{\.analysis-flow-edge\.is-active,[^{}]+\{animation:none\}/);
assert.match(rule(".analysis-flow-diagram"),/container-type:inline-size/);
assert.match(rule(".analysis-flow-node"),/min-height:76px/);
for(const selector of [".analysis-flow-node-title",".analysis-flow-node-stats"]){
  const style=rule(selector);
  assert.doesNotMatch(style,/white-space:nowrap|text-overflow:ellipsis|overflow:hidden/);
  assert.match(style,/overflow-wrap:anywhere/);
}
assert.match(css,/@container \(max-width:330px\)\{\.analysis-flow-cards\[data-phase\]\{grid-template-columns:minmax\(0,1fr\)/);
assert.doesNotMatch(css,/\.analysis-flow-diagram\{[^}]*min-width:950px/);
assert.match(flow,/rows\.get\(row\)\.append\(cell\)/);
assert.doesNotMatch(flow,/phaseStarts|analysis-flow-(?:gpu|cpu)-start/);
assert.match(flow,/grid\.append\(cards\)/);
assert.match(rule(".analysis-flow-actions button"),/padding:8px 12px/);
assert.match(rule('.analysis-flow-cards[data-phase="cpu"]'),/direction:rtl/);
assert.match(rule('.analysis-flow-cards[data-phase="cpu"] .analysis-flow-cell'),/direction:ltr/);

const start=flow.indexOf("const graphRoutes=");
const end=flow.indexOf("const drawGraphEdges=",start);
assert.ok(start>=0&&end>start,"The graph must route arrows between actual stage positions");
const route=vm.runInNewContext(flow.slice(start,end)+"graphRoutes;");
const definition=(begin,end)=>flow.slice(flow.indexOf(begin),flow.indexOf(end,flow.indexOf(begin)));
const stages=vm.runInNewContext(definition("const pipelineStages=","const pipelineNames=")+"pipelineStages;");
for(const [phase,row] of [["gpu",1],["cpu",2]]){
  const stageCount=stages.filter(stage=>stage[3]===row&&!stage[4]).length;
  assert.ok(rule('.analysis-flow-cards[data-phase="'+phase+'"]').includes("grid-template-columns:repeat("+stageCount+",minmax(0,1fr))"),phase+" fills available width");
  assert.match(css,new RegExp('@container \\(max-width:'+(phase==='gpu'?710:1070)+'px\\)\\{[^\\n]*data-phase="'+phase+'"[^{}]*\\{grid-template-columns:repeat\\('+3+',minmax\\(0,1fr\\)\\)'));
}
const links=vm.runInNewContext(definition("const pipelineEdges=","const graphLinkState=")+"pipelineEdges;");
assert.ok(links.some(([from,to,condition])=>from==="touch_detector"&&to==="touches"&&!condition),"Touch Attribution must directly consume Touch Detector candidates");
assert.ok(links.some(([from,to,condition])=>from==="ball_stabilizer"&&to==="touch_detector"&&!condition),"Touch Detector must consume stabilized trajectory");
const uneven=new Map([
  ["a",{l:20,r:120,t:30,b:106}],
  ["b",{l:140,r:240,t:30,b:130}],
  ["pose",{l:260,r:360,t:30,b:106}],
  ["tracking",{l:220,r:360,t:220,b:312}],
  ["touches",{l:60,r:200,t:220,b:312}]
]);
const checkRoute=(from,to,expected)=>{
  const points=route(uneven,[[from,to]],380)[0];
  assert.equal(JSON.stringify(points),JSON.stringify(expected));
};
checkRoute("a","b",[[120,68],[130,68],[130,80],[140,80]]);
checkRoute("tracking","touches",[[220,266],[200,266]]);
checkRoute("pose","tracking",[[360,68],[370,68],[370,266],[360,266]]);
for(const [columns,gpuColumns,cpuColumns] of [[11,11,6],[7,7,6],[8,8,6],[5,5,3],[4,4,3],[3,3,3],[2,2,2],[1,1,1]]){
  const width=columns*140+64;
  const boxes=new Map();
  let top=66;
  for(const phase of [1,2]){
    const cards=stages.filter(stage=>stage[3]===phase);
    const count=phase===1?gpuColumns:cpuColumns;
    const pitch=(width-64)/count;
    for(const [index,[id]] of cards.entries()){
      const column=phase===2?count-1-index%count:index%count;
      const l=32+column*pitch,t=top+Math.floor(index/count)*150;
      boxes.set(id,{l,r:l+pitch-19,t,b:t+78});
    }
    top+=Math.ceil(cards.length/count)*150+55;
  }
  for(const [index,points] of route(boxes,links,width).entries()){
    const [from,to]=links[index].map(id=>boxes.get(id));
    const first=points[0],last=points.at(-1);
    const onBorder=([x,y],box)=>x>=box.l&&x<=box.r&&y>=box.t&&y<=box.b&&
      (x===box.l||x===box.r||y===box.t||y===box.b);
    assert.ok(onBorder(first,from)&&onBorder(last,to));
    for(let i=1;i<points.length;i++){
      const [x,y]=points[i-1],[nx,ny]=points[i];
      assert.ok(x===nx||y===ny,"orthogonal arrows");
      assert.ok(x>0&&x<width&&nx>0&&nx<width,"arrows stay in the diagram");
      for(const box of boxes.values()){
        const crossing=x===nx?x>box.l&&x<box.r&&Math.min(y,ny)<box.b&&Math.max(y,ny)>box.t:
          y>box.t&&y<box.b&&Math.min(x,nx)<box.r&&Math.max(x,nx)>box.l;
        assert.ok(!crossing,"arrows must stay outside cards");
      }
    }
  }
}

console.log("PASS: arrows stay outside cards at wide, tablet and narrow layouts");
const visible=vm.runInNewContext(definition("const graphEdgeVisible=","const drawGraphEdges=")+"graphEdgeVisible;");
assert.equal(visible({local:true,state:"available",focus:"players",focused:false}),true);
assert.equal(visible({local:true,state:"disabled",focus:"players",focused:false}),false);
assert.equal(visible({local:false,state:"available",input:true}),false);
assert.equal(visible({local:true,state:"available"}),true);
assert.equal(visible({local:false,state:"available"}),false);
assert.equal(visible({local:false,state:"optional",focus:"pose",focused:true}),false);
assert.equal(visible({local:false,state:"available",focus:"ball",focused:false,active:true}),false);
assert.equal(visible({local:true,state:"disabled",focused:true,active:true}),false);

const draw=vm.runInNewContext(
  definition("const pipelineStages=","const pipelineNames=")+
  definition("const graphRoutes=","const graphSvg=")+"drawGraphEdges;");
const mockNodes=stages.map(([id,,,phase],index)=>{
  const child=id.endsWith("_detector");
  const col=phase===2?18-index:child?index-2.5:index>8?index-6:index;
  const left=20+col*120,top=phase===2?320:child?20:170;
  return {dataset:{stageId:id},getBoundingClientRect:()=>({left,right:left+100,top,bottom:top+76})};
});
const mockEdges=links.map(([edgeSource,edgeTarget,condition])=>({
  dataset:{edgeSource,edgeTarget,state:condition?"optional":"available"},
  classList:{contains:()=>true,toggle:()=>{}},
  setAttribute(name,value){this[name]=value;},
  removeAttribute(name){delete this[name];}
}));
const mockSvg={querySelectorAll:()=>mockEdges,setAttribute:()=>{}};
const mockTarget={dataset:{},clientWidth:1120,clientHeight:340,
  getBoundingClientRect:()=>({left:0,top:0}),
  querySelector:selector=>selector===".analysis-flow-rally"?{getBoundingClientRect:()=>({bottom:138})}:mockSvg,querySelectorAll:()=>mockNodes};
const phaseOf=id=>stages.find(stage=>stage[0]===id)[3];
const handoffs=()=>mockEdges.filter(edge=>edge.d&&phaseOf(edge.dataset.edgeSource)!==phaseOf(edge.dataset.edgeTarget));
draw(mockTarget);
assert.equal(mockEdges.find(e=>e.dataset.edgeSource==="ball_hold_detector"&&e.dataset.edgeTarget==="rallies").d,"M430 138 V170");
assert.equal(handoffs().length,1);
assert.equal(handoffs()[0].dataset.edgeSource,"pose");
mockEdges.find(edge=>edge.dataset.edgeSource==="pose"&&edge.dataset.edgeTarget==="tracking").dataset.state="disabled";
draw(mockTarget);
assert.equal(handoffs().length,1);
assert.equal(handoffs()[0].dataset.edgeSource,"boxes");
const consecutive=(from,to)=>from==="ball_stabilizer"?to==="rallies":stages.findIndex(stage=>stage[0]===to)===stages.findIndex(stage=>stage[0]===from)+1;
for(const edge of mockEdges)edge.classList={contains:()=>false,toggle(name,value){this[name]=value;}};
for(const poseEnabled of [true,false]){
  mockEdges.find(edge=>edge.dataset.edgeSource==="pose"&&edge.dataset.edgeTarget==="tracking").dataset.state=poseEnabled?"available":"disabled";
  mockEdges.find(edge=>edge.dataset.edgeSource==="boxes"&&edge.dataset.edgeTarget==="pose").dataset.state=poseEnabled?"available":"disabled";
  mockEdges.find(edge=>edge.dataset.edgeSource==="boxes"&&edge.dataset.edgeTarget==="tracking").dataset.state=poseEnabled?"disabled":"available";
  for(const running of [false,true]){
    for(const edge of mockEdges)edge.classList.contains=name=>running&&name==="is-active";
    for(const focus of [undefined,...stages.map(stage=>stage[0])]){
      if(focus)mockTarget.dataset.focusStage=focus;
      else delete mockTarget.dataset.focusStage;
      draw(mockTarget);
      for(const edge of mockEdges){
        const {edgeSource:from,edgeTarget:to,state}=edge.dataset;
        const local=consecutive(from,to)||!poseEnabled&&from==="boxes"&&to==="tracking";
        const enabled=state!=="disabled";

        assert.equal(Boolean(edge.d),enabled&&local,from+" -> "+to+" on focus "+focus);
        assert.equal(Boolean(edge.classList["is-highlighted"]),false,from+" -> "+to+" highlight");
        assert.equal(edge.classList.contains("is-active"),running);
      }
    }
  }
}
console.log("PASS: only sequential edges and the enabled phase handoff remain visible, independently of hover or focus");

const fileList={items:[],append(node){this.items.push(node);}};
let resolveCatalog;
const showFiles=vm.runInNewContext(flow.slice(flow.indexOf("let stageFilesEpoch="),flow.indexOf("const openGraphSettings="))+"\nshowStageFiles",{
  $:()=>fileList,clear:list=>{list.items=[];},make:(tag,cls,text)=>({tag,text}),document:{documentElement:{lang:"ru"}},
  gpuProfile:()=>({person_detector:"rfdetr-medium"}),get:()=>new Promise(resolve=>{resolveCatalog=resolve;})
});
const loading=showFiles("players",null);
await showFiles("ball",{stage_files:{ball:["volley-inference/src/lib.rs","models/ball.onnx"]}});
resolveCatalog({players:["models/players.onnx"]});
await loading;
assert.deepEqual(fileList.items.map(file=>file.text),["Файлы стадии","lib.rs","ball.onnx"]);
assert.equal(fileList.items[1].title,"volley-inference/src/lib.rs");
const hash="a".repeat(64);
await showFiles("ball",{stage_checksums:{ball:hash},stage_files:{ball:["models/ball.onnx"]}});
assert.equal(fileList.items[0].text,"SHA-256 · "+hash);
const fresh=showFiles("rallies",null);
resolveCatalog({rallies:["volley-app/src/inference_full/joint/rally_mask.rs"]});
await fresh;
assert.equal(fileList.items[1].text,"rally_mask.rs");
console.log("PASS: stage footer uses saved or current files and ignores stale responses");

{
  const handlers={},pending=[],nodes=["ball","rallies","players","pose"].map(stageId=>{
    const badge={};
    return {dataset:{stageId},badge,querySelector:()=>badge};
  });
  let timer,threshold=1;
  const state={tab:"analysis"};
  const ctx={
    state,ui:{start:{addEventListener:(name,fn)=>handlers[name]=fn},video:{value:"clip",options:[{value:"clip"},{value:"second"}]}},
    mainGraph:{querySelectorAll:()=>nodes},
    $:()=>({classList:{toggle(){}},querySelectorAll:()=>[]}),
    window:{addEventListener:(name,fn)=>handlers[name]=fn,VolleyballAnalysisBaseline:()=>({run:"chosen"})},
    gpuProfile:()=>({}),postProfile:()=>({threshold}),projectId:()=>"project",
    setTimeout:fn=>{timer=fn;},clearTimeout:()=>{timer=null;},
    post:(path,payload)=>new Promise(resolve=>pending.push({path,payload,resolve}))
  };
  vm.runInNewContext(flow.slice(flow.indexOf("  let forecastEpoch="),flow.indexOf("  const resetProfile="))+"\nthis.schedule=scheduleForecast;",ctx);
  const result={videos:2,stages:{ball:{action:"reuse"},rallies:{action:"compute"},players:{action:"compute"},pose:{action:"reuse"}}};
  ctx.schedule();
  const first=timer();
  assert.equal(pending[0].path,"/api/studio/pipeline/forecast");
  assert.equal(pending[0].payload.baseline.run,"chosen");
  assert.equal(pending[0].payload.video_profiles,undefined);
  pending[0].resolve(result);
  await first;
  assert.equal(nodes[0].dataset.plan,undefined);
  ctx.ui.start.matches=()=>true;
  handlers.focus?.();
  assert.ok(nodes.every(node=>node.dataset.plan===undefined));
  handlers.pointerenter();
  assert.deepEqual(nodes.map(node=>node.dataset.plan),["reuse","compute","compute","reuse"]);
  assert.equal(nodes[2].badge.textContent,"↻");
  threshold=2;
  handlers["volley:postprocessing-change"]();
  assert.equal(nodes[0].dataset.plan,undefined);
  const stale=timer();
  threshold=3;
  handlers["volley:postprocessing-change"]();
  const latest=timer();
  assert.equal(pending[2].payload.post.threshold,3);
  pending[2].resolve({stages:{ball:{action:"compute"}}});
  await latest;
  pending[1].resolve(result);
  await stale;
  assert.equal(nodes[0].dataset.plan,"compute");
  handlers.pointerleave();
  assert.equal(nodes[0].dataset.plan,undefined);
  handlers.pointerenter();
  state.starting=true;
  ctx.schedule();
  assert.ok(nodes.every(node=>node.dataset.plan===undefined));
  state.starting=false;
  state.pipelineId="running";
  handlers.pointerenter();
  assert.ok(nodes.every(node=>node.dataset.plan===undefined));
  assert.ok(!css.includes('[data-stage-id="video"].is-reused[data-status="complete"]:not([data-plan])'));
  ctx.schedule();
  assert.equal(timer,null);
  console.log("PASS: analysis hover previews the selected baseline and ignores stale profile responses");
}
