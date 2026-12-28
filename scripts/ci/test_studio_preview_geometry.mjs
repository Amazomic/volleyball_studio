import assert from "node:assert/strict";
import {readFileSync,writeFileSync,mkdtempSync,rmSync,existsSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {pathToFileURL} from "node:url";
import {spawn} from "node:child_process";
import {setTimeout as delay} from "node:timers/promises";

const browser=process.env.VOLLEY_TEST_BROWSER||[
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
  "/usr/bin/chromium","/usr/bin/google-chrome"
].find(existsSync);
assert.ok(browser,"Set VOLLEY_TEST_BROWSER to a Chromium browser executable");
const root=new URL("../../rust/volley-app/static/",import.meta.url);
const css=readFileSync(new URL("studio.css",root),"utf8");
const html=readFileSync(new URL("studio.html",root),"utf8")
  .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi,"")
  .replace(/<link\b[^>]*rel="stylesheet"[^>]*>/i,()=>"<style>"+css+"</style>");
const dir=mkdtempSync(join(tmpdir(),"volley-preview-geometry-"));
const file=join(dir,"fixture.html");
writeFileSync(file,html);
const processHandle=spawn(browser,["--headless=new","--disable-gpu","--no-first-run","--no-default-browser-check",
  "--remote-debugging-port=0","--user-data-dir="+dir,pathToFileURL(file).href],{stdio:"ignore"});
let ws;
try{
  const portFile=join(dir,"DevToolsActivePort");
  for(let i=0;i<100&&!existsSync(portFile);i++)await delay(100);
  assert.ok(existsSync(portFile),"Browser did not start");
  const port=readFileSync(portFile,"utf8").split(/\r?\n/)[0];
  const pages=await (await fetch("http://127.0.0.1:"+port+"/json/list")).json();
  ws=new WebSocket(pages.find(p=>p.type==="page").webSocketDebuggerUrl);
  await new Promise((resolve,reject)=>{ws.addEventListener("open",resolve,{once:true});ws.addEventListener("error",reject,{once:true});});
  let id=0;
  const pending=new Map();
  ws.addEventListener("message",e=>{const m=JSON.parse(e.data);if(m.id&&pending.has(m.id)){const {resolve,reject}=pending.get(m.id);pending.delete(m.id);m.error?reject(Error(m.error.message)):resolve(m.result);}});
  const call=(method,params={})=>new Promise((resolve,reject)=>{const key=++id;pending.set(key,{resolve,reject});ws.send(JSON.stringify({id:key,method,params}));});
  const evaluate=async(expression)=>{const r=await call("Runtime.evaluate",{expression,returnByValue:true,awaitPromise:true});if(r.exceptionDetails)throw Error(JSON.stringify(r.exceptionDetails));return r.result.value;};
  await call("Page.navigate",{url:pathToFileURL(file).href});
  for(let i=0;i<50;i++){
    try{if(await evaluate('document.readyState==="complete"&&!!document.querySelector("#studio-preview-view")'))break;}catch{}
    await delay(100);
  }
  await evaluate("document.fonts.ready.then(()=>true)");
  const setup=()=>{const preview=document.querySelector("#studio-preview-view");
    for(const child of preview.parentElement.children)if(child!==preview)child.classList.add("hidden");
    preview.classList.remove("hidden");
    const list=document.querySelector("#studio-rallies");
    const card='<article class="rally-card" tabindex="0"><div class="card-top"><button class="id-label rally-id-copy">ID abc123</button><strong>12:34–12:56</strong></div><div class="rally-card-foot"><span>Players 6</span><button class="gold-toggle">★</button></div><div class="rally-card-teams"><div class="rally-card-team">Team 1</div><div class="rally-card-team">Team 2</div></div><div class="rally-card-progress" tabindex="0"></div></article>';
    window.fixtureCard=card;
    list.innerHTML=card.repeat(30);
  };
  await evaluate("("+setup+")()");
  for(const [width,height,deviceScaleFactor] of [[2514,1332,1],[1734,919,1.45],[1676,888,1.5],[1440,900,1],[1280,720,1]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor,mobile:false});
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:0,y:0});
    await evaluate('document.querySelector(".content").scrollTop=0;document.querySelector("#studio-preview-view").style.marginBottom="2px";document.querySelector("#studio-rallies").scrollTop=0');
    const fixedGeometry=()=>Object.fromEntries([".studio-source-chain",".sidebar",".content","#studio-preview-view",".viewer-layout",".viewer-head",".video-wrap","#studio-video","#studio-video-overlay",".viewer-playback-controls",".rallies-panel-head",".video-timeline"].map(selector=>{
      const r=document.querySelector(selector).getBoundingClientRect();
      return [selector,[r.x,r.y,r.width,r.height]];
    }));
    const baseline=await evaluate("("+fixedGeometry+")()");
    const viewport=await evaluate('(()=>{const c=document.querySelector(".content");c.scrollTop=2;return {scroll:c.scrollTop,overflow:getComputedStyle(c).overflowY};})()');
    assert.equal(viewport.scroll,0,"Desktop preview must never scroll the outer workspace "+width+" "+JSON.stringify(viewport));
    assert.deepEqual(await evaluate("("+fixedGeometry+")()"),baseline,"A 2px outer overflow must not move any preview element "+width);
    await evaluate("window.fixtureGeometry="+fixedGeometry.toString()+";window.fixtureFrames=[];window.fixtureSampling=true;requestAnimationFrame(function sample(){if(window.fixtureSampling){window.fixtureFrames.push(window.fixtureGeometry());requestAnimationFrame(sample);}})");
    const points=await evaluate('(()=>{const list=document.querySelector("#studio-rallies"),r=list.getBoundingClientRect();return [...list.children].map(c=>c.getBoundingClientRect()).filter(c=>c.top+12<r.bottom&&c.top>=r.top).map(c=>({x:c.x+12,y:c.y+12}));})()');
    assert.ok(points.length>=2,"Multiple visible rallies "+width);
    for(const point of points.slice(0,4)){
      await call("Input.dispatchMouseEvent",{type:"mouseMoved",...point});
      await delay(45);
      await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:0,y:0});
      await delay(45);
    }
    await call("Input.dispatchMouseEvent",{type:"mouseWheel",...points[0],deltaX:0,deltaY:180});
    await delay(200);
    const railScroll=await evaluate('document.querySelector("#studio-rallies").scrollTop');
    assert.ok(railScroll>0,"Rally list must remain independently scrollable "+width);
    const samples=await evaluate("window.fixtureSampling=false;window.fixtureFrames");
    assert.ok(samples.length>=5,"Sample actual animation frames "+width);
    for(const sample of samples)assert.deepEqual(sample,baseline,"Transient layout shift at "+width+" / "+deviceScaleFactor);
    await evaluate('document.querySelector("#studio-preview-view").style.removeProperty("margin-bottom");document.querySelector("#studio-rallies").scrollTop=0');
  }
  console.log("Desktop preview: zero outer scrolling and zero frame-by-frame movement while hovering and scrolling rallies at five viewport scales: PASS");

  assert.doesNotMatch(html,/Архивные розыгрыши|Касания CPU \(автоматические\)|Клик или перетаскивание — переход/);
  assert.equal(await evaluate('getComputedStyle(document.querySelector(".video-timeline-legend")).display'),"none","Normal preview has no empty legend row");
  const legend=await evaluate(`(()=>{const preview=document.querySelector("#studio-preview-view");preview.classList.add("training-workspace");const legend=document.querySelector(".video-timeline-legend");const result={display:getComputedStyle(legend).display,keys:[...legend.querySelectorAll("span")].map(node=>node.id)};preview.classList.remove("training-workspace");return result;})()`);
  assert.equal(legend.display,"flex");
  assert.deepEqual(legend.keys,["studio-timeline-ball-key","studio-timeline-manual-key","studio-timeline-candidates-key"]);
  const sortSrc=readFileSync(new URL("studio.js",root),"utf8");
  const sortBinding=sortSrc.slice(sortSrc.indexOf("  const refreshRallySort="),sortSrc.indexOf('  ui.list.addEventListener("scroll"'));
  await evaluate(`(()=>{const s={rallySortReversed:false},ui={filter:document.querySelector("#studio-filter"),sortDirection:document.querySelector("#studio-sort-direction"),list:document.querySelector("#studio-rallies")};const releaseRallyWarm=()=>{},cards=()=>{},failed=()=>{},loadPage=async()=>{};`+sortBinding+`})()`);
  for(const [width,height] of [[1920,1080],[1440,900],[1100,700],[800,900],[480,812]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
    const result=await evaluate(`(()=>{const select=document.querySelector("#studio-filter"),button=document.querySelector("#studio-sort-direction"),head=button.closest(".rallies-panel-head"),r=select.getBoundingClientRect(),b=button.getBoundingClientRect(),h=head.getBoundingClientRect();const states=[];for(const value of ["all","duration_desc","touches_desc","marked"]){select.value=value;select.dispatchEvent(new Event("change"));const before=button.dataset.descending;button.click();states.push([value,before,button.dataset.descending,button.getAttribute("aria-pressed")]);button.click();}select.value="all";select.dispatchEvent(new Event("change"));return {gap:b.left-r.right,dy:Math.abs((b.top+b.bottom-r.top-r.bottom)/2),inside:b.right<=h.right&&r.left>=h.left,states};})()`);
    assert.ok(result.gap>=0&&result.gap<=8&&result.dy<=1&&result.inside,"Sort control adjacency "+width+" "+JSON.stringify(result));
    assert.deepEqual(result.states,[["all","false","true","true"],["duration_desc","true","false","true"],["touches_desc","true","false","true"],["marked","false","true","true"]]);
  }
  console.log("PASS: button adjacent to dropdown in five viewports; actual DOM click changes direction for all filters");
  await evaluate("window.VolleyballStudioActivity={fetch:async()=>{window.fixtureWarmRequests++;await new Promise(r=>setTimeout(r,80));return {ok:true,json:async()=>({state:\"pending\"})}}};window.fixtureWarmRequests=0");
  await evaluate(readFileSync(new URL("studio_playback.js",root),"utf8"));
  const source=readFileSync(new URL("studio.js",root),"utf8");
  const colorStart=source.indexOf("  const playerTeamColor=");
  const spatialDraw=source.slice(colorStart,source.indexOf(";",colorStart)+1)+source.slice(source.indexOf("  const drawSpatialPreview="),source.indexOf("  const drawOverlay="));
  const contextSource=source.slice(source.indexOf("  const overlayContext="),source.indexOf("  const overlayLabels="));
  const selectorSource=source.slice(source.indexOf("  const spatialView="),source.indexOf("  const overlayWindowStart="));
  const drawStart=source.indexOf("  const drawOverlay=");
  const drawHead=source.slice(drawStart,source.indexOf("    const point=ball=>",drawStart))+"};";
  await evaluate(`(()=>{const uiText=value=>String(value);const canvas=document.querySelector("#studio-video-overlay"),selector=document.querySelector("#studio-overlay-spatial");
    const overlay={canvas,spatialMode:selector,raw:false,source:{},flags:{players:true,trajectory:true,court:true},cache:new Map(),presentedTime:1};
    const s={project:"p",video:"v",run:"r",videoKey:"p:v",analysisOffset:0};
    const ui={video:{src:"fixture",seeking:true,readyState:1,currentTime:1.1,videoWidth:1920,videoHeight:1080,requestVideoFrameCallback(){}}};
    const timeline={data:null},fps=()=>30,overlaySourceId=()=>"r",overlayWindowStart=()=>0,overlayWindowKey=()=>"key",cachedOverlayForFrame=()=>null,requestOverlayWindow=()=>{},showBallCandidates=()=>false,overlayMessage=()=>{};
    const record={start_frame:0,end_frame:180,width:1920,height:1080,replay_sha256:"a".repeat(64)};
    const playerLabelKey=(...args)=>args.join(":");
    const overlayLabels={key:playerLabelKey("p","r","v",record.replay_sha256),names:new Map([["42","Player A"]]),loaded:true};
    let labelRequests=0,passedName=null;
    const requestOverlayLabels=()=>labelRequests++;
    let painted=[],cameraPaints=0;
    const drawSpatialPreview=(_box,data,frame,names)=>{if(data){painted.push(frame);passedName=names?.get("42")??null;}};
    const drawCourtPreview=({ctx})=>{cameraPaints++;ctx.fillStyle=overlay.presentedTime===1?"#ff0000":"#00ff00";ctx.fillRect(0,0,20,20);};
    `+selectorSource+contextSource+drawHead+`
    window.fixtureCameraSeek=()=>{
      selector.ariaSelected="false";overlay.cache.set("key",record);
      const pixel=()=>Array.from(canvas.getContext("2d").getImageData(5,5,1,1).data);
      const render=(seeking,readyState,presentedTime)=>{Object.assign(ui.video,{seeking,readyState});overlay.presentedTime=presentedTime;drawOverlay();return pixel();};
      const before=render(false,2,1);
      const pending=render(true,1,null);
      const seeked=render(false,2,null);
      const after=render(false,2,1.1);
      const reverse=render(true,1,null);
      s.run="new-run";
      const changedRun=render(true,1,null);
      s.run="r";
      render(false,2,1);
      selector.ariaSelected="true";drawOverlay();
      selector.ariaSelected="false";
      const changedProjection=render(true,1,null);
      render(false,2,1);
      s.videoKey="p:other";
      const changedVideo=render(true,1,null);
      s.videoKey="p:v";overlay.presentedTime=1;
      return {before,pending,seeked,after,reverse,changedRun,changedProjection,changedVideo};
    };
    window.fixtureProjectionSeek=(mode,hasRecord,seeking=true,stale=false)=>{overlayLabels.key=playerLabelKey("p",stale?"old":"r","v",record.replay_sha256);labelRequests=0;passedName=null;selector.ariaSelected=String(mode==="3d");overlay.cache.clear();if(hasRecord)overlay.cache.set("key",record);
      ui.video.seeking=seeking;ui.video.readyState=seeking?1:2;overlay.presentedTime=1;
      painted=[];cameraPaints=0;drawOverlay();
      const video=document.querySelector("#studio-video"),style=getComputedStyle(video),r=video.getBoundingClientRect();
      return {opacity:style.opacity,display:style.display,width:r.width,height:r.height,painted,cameraPaints,labelRequests,passedName};
    };})()`);
  const seekPixels=await evaluate("fixtureCameraSeek()");
  assert.deepEqual(seekPixels.before,[255,0,0,255],"Initial overlay is visible");
  assert.deepEqual(seekPixels.pending,seekPixels.before,"Keep canvas during decoding");
  assert.deepEqual(seekPixels.seeked,seekPixels.before,"Keep canvas until presentation callback");
  assert.deepEqual(seekPixels.after,[0,255,0,255],"Replace overlay on next presented frame");
  assert.deepEqual(seekPixels.reverse,seekPixels.after,"Keep overlay on backward seek");
  for(const key of ["changedRun","changedProjection","changedVideo"])assert.deepEqual(seekPixels[key],[0,0,0,0],"Clear stale overlay: "+key);
  const orbitSource=source.slice(source.indexOf("  const bindSpatialOrbit="),source.indexOf("  bindSpatialOrbit(ui.video"));
  await evaluate(`(()=>{const video=document.createElement("video"),overlay={spatialMode:{ariaSelected:"true"},raw:false};
    let clicks=0,draws=0;
    ${orbitSource}
    bindSpatialOrbit(video,()=>draws++);
    video.addEventListener("click",()=>clicks++);
    window.orbitGesture=(mode,x,y)=>{
      overlay.spatialMode.ariaSelected=String(mode==="3d");
      const send=(type,a,b)=>video.dispatchEvent(new PointerEvent(type,{pointerId:7,clientX:a,clientY:b,button:0}));
      send("pointerdown",0,0);send("pointermove",x,y);send("pointerup",x,y);video.click();
      return {clicks,draws,orbit:overlay.orbit};
    };
  })()`);
  const dragged=await evaluate('orbitGesture("3d",100,500)');
  assert.equal(dragged.clicks,0);
  assert.equal(dragged.draws,1);
  assert.ok(dragged.orbit.pitch>0&&dragged.orbit.pitch<Math.PI/2);
  assert.equal((await evaluate('orbitGesture("3d",1,1)')).clicks,1);
  for(const mode of ["camera"])assert.deepEqual((await evaluate('orbitGesture("'+mode+'",80,40)')).orbit,dragged.orbit);
  const camera=await evaluate('fixtureProjectionSeek("camera",true)');
  assert.equal(camera.opacity,"1");
  assert.deepEqual(camera.painted,[]);
  for(const mode of ["3d"]){
    for(const cached of [true,false]){
      const result=await evaluate("fixtureProjectionSeek("+JSON.stringify(mode)+","+cached+")");
      assert.equal(result.opacity,"0",mode+" must hide the source even with a cleared canvas");
      assert.equal(result.display,camera.display,"Video remains mounted for playback");
      assert.equal(result.width,camera.width,"No layout shift");
      assert.equal(result.height,camera.height,"No layout shift");
      assert.deepEqual(result.painted,cached?[33]:[],mode+" draws requested timeline frame, not last decoded video frame");
      assert.equal(result.cameraPaints,0);
    }
    const after=await evaluate("fixtureProjectionSeek("+JSON.stringify(mode)+",true,false)");
    assert.deepEqual(after.painted,[33]);
    assert.equal(after.labelRequests,1,"Spatial view must request labels without opening camera view");
    assert.equal(after.passedName,"Player A");
    const stale=await evaluate("fixtureProjectionSeek("+JSON.stringify(mode)+",true,false,true)");
    assert.equal(stale.passedName,null,"Never use labels from another analysis");
  }
  assert.equal((await evaluate('fixtureProjectionSeek("camera",true)')).opacity,"1");
  console.log("Projection seek: source hidden while decoding or loading, timeline frame selected, camera restored: PASS");
  await evaluate("(()=>{const uiText=value=>String(value);const overlay={canvas:document.querySelector(\"#studio-video-overlay\"),spatialMode:document.querySelector(\"#studio-overlay-spatial\"),flags:{court:true,players:true,trajectory:true}};"+spatialDraw+"window.drawFixtureSpatial=(mode)=>{overlay.spatialMode.ariaSelected=String(mode===\"3d\");const c=overlay.canvas;c.width=c.clientWidth;c.height=c.clientHeight;const ctx=c.getContext(\"2d\");if(mode===\"camera\"){ctx.clearRect(0,0,c.width,c.height);return;}drawSpatialPreview({ctx},{spatial_reconstruction:{state:\"complete\",court_length_m:18,court_width_m:9,vertical_calibrated:true,net_height_m:2.1,net_check:\"consistent\"},frames:[{frame:30,spatial:{ball_xyz_m:[1,0.3,6],players:[{id:42,floor_xy_m:[0,0]}]}}]},30);}})()");
  await evaluate(`(()=>{const uiText=value=>String(value);const overlay={canvas:document.querySelector("#studio-video-overlay"),spatialMode:document.querySelector("#studio-overlay-spatial"),flags:{court:true,players:true,trajectory:true}};`+spatialDraw+`
    window.fixtureTrail=(mode,enabled,missing,lastPoint=[12,0,2],source=null,orbit=null)=>{overlay.orbit=orbit;overlay.spatialMode.ariaSelected=String(mode==="3d");overlay.flags.trajectory=enabled;
      const c=overlay.canvas;c.width=c.clientWidth;c.height=c.clientHeight;const ctx=c.getContext("2d");
      let links=0,dashed=0,labels=[],position=null,markers=0;
      const stroke=ctx.stroke.bind(ctx),text=ctx.fillText.bind(ctx),arc=ctx.arc.bind(ctx);
      ctx.arc=(x,y,r,...args)=>{if(r===6)markers++;if(r===5)position=[x,y];arc(x,y,r,...args);};
      ctx.stroke=()=>{if(ctx.strokeStyle==="#f1bd51"){links++;if(ctx.getLineDash().length)dashed++;}stroke();};
      ctx.fillText=(label,...args)=>{labels.push(String(label));text(label,...args);};
      const make=(frame,p,link,interpolated=false)=>({frame,ball:[.3+frame*.001,.4],ball_interpolated:!interpolated,spatial:{ball_xyz_m:p,ball_link_previous:link,ball_interpolated:interpolated,players:[]}});
      const frames=[make(26,[0,0,2],false),make(27,[.2,.1,2.1],true,true),make(28,null,false),make(29,[5,0,2],false),make(30,missing?null:lastPoint,false)];
      frames[1].spatial.contacts=[{source}];
      drawSpatialPreview({ctx},{spatial_reconstruction:{state:"complete",court_length_m:18,court_width_m:9,vertical_calibrated:true,trajectory_space_bounds_m:[20,10,10]},frames},30);
      delete ctx.stroke;delete ctx.fillText;delete ctx.arc;
      return {links,dashed,labels,position,markers};
    };})()`);
  for(const mode of ["3d"]){
    const shown=await evaluate("fixtureTrail("+JSON.stringify(mode)+",true,false)");
    const rotated=await evaluate("fixtureTrail("+JSON.stringify(mode)+",true,false,undefined,null,"+JSON.stringify(dragged.orbit)+")");
    assert.notDeepEqual(rotated.position,shown.position);
    const candidate=await evaluate("fixtureTrail("+JSON.stringify(mode)+",true,false,undefined,'ball_3d_flight')");
    assert.equal(candidate.markers,1);
    assert.ok(candidate.labels.some(label=>label.includes("возможное касание")));
    assert.equal((await evaluate("fixtureTrail("+JSON.stringify(mode)+",true,false,undefined,'saved_timeline_diagnostics')")).markers,0);
    assert.equal(shown.links,1,"Only physically linked consecutive points are connected");
    assert.equal(shown.dashed,1,"Interpolated observation keeps a distinct trail");
    assert.equal((await evaluate("fixtureTrail("+JSON.stringify(mode)+",false,false)")).links,0,"Trajectory toggle works in spatial view");
    const missing=await evaluate("fixtureTrail("+JSON.stringify(mode)+",true,true)");
    assert.ok(!missing.labels.includes("2D · камера"),"Uncertain height never exposes the camera in a projection");
    assert.ok(missing.labels.includes("Мяч: недостаточно данных для оценки высоты"));
  }
  const overheadPoint=(x,y)=>evaluate(`fixtureTrail("3d",true,false,[${x},${y},1],null,{yaw:Math.PI/2,pitch:1.45})`);
  const farLeft=await overheadPoint(10,-3);
  const farRight=await overheadPoint(10,3);
  const nearLeft=await overheadPoint(-10,-3);
  assert.ok(farLeft.position[0]<farRight.position[0],"Camera-left remains left when rotating 3D overhead");
  assert.ok(farLeft.position[1]<nearLeft.position[1],"Far service zone remains above the near service zone");

  await evaluate(`(()=>{const uiText=value=>String(value);const overlay={canvas:document.querySelector("#studio-video-overlay"),spatialMode:document.querySelector("#studio-overlay-spatial"),flags:{court:false,players:true,pose:true,trajectory:false}};`+spatialDraw+`
    window.fixtureBody=(mode,kind,enabled=true,poseEnabled=true,interpolated=false,linked=false,conflict=false,far=false,crossed=false,missing=false,unknown=false,touch=false)=>{
      overlay.spatialMode.ariaSelected=String(mode==="3d");overlay.flags.players=enabled;overlay.flags.pose=poseEnabled;
      const c=overlay.canvas;c.width=c.clientWidth;c.height=c.clientHeight;const ctx=c.getContext("2d");
      let lines=0,dots=[],labels=[],paint=[];
      const color=unknown?"#b8c2ce":far?"#ff626e":"#71acff";
      const stroke=ctx.stroke.bind(ctx),arc=ctx.arc.bind(ctx),text=ctx.fillText.bind(ctx),fill=ctx.fill.bind(ctx);
      ctx.stroke=()=>{if(ctx.strokeStyle===color)lines++;if([color,"#9aaabd","#c084fc"].includes(ctx.strokeStyle))paint.push([ctx.strokeStyle,ctx.globalAlpha]);stroke();};
      ctx.arc=(x,y,r,...args)=>{if(r>0)dots.push([x,y,r]);arc(x,y,r,...args);};
      ctx.fillText=(label,...args)=>{labels.push(String(label));text(label,...args);};
      ctx.fill=()=>{if([color,"#9aaabd","#c084fc"].includes(ctx.fillStyle))paint.push([ctx.fillStyle,ctx.globalAlpha]);fill();};
      const p={id:42,touch_highlight:touch,team_side:unknown?null:far?"far":"near",floor_xy_m:[(far!==crossed)?2:-2,0],interpolated,body_height_m:1.8,body_pose_source:"schematic"};
      if(kind==="pose"){
        const joints=Array(17).fill(null);
        for(const [i,v] of [[0,[-2,0,1.7]],[5,[-2.2,-.18,1.4]],[6,[-1.8,.18,1.4]],[7,[-2.45,-.22,1.9]],[9,[-2.7,-.24,2.4]],[11,[-2.12,-.12,.9]],[12,[-1.88,.12,.9]],[13,[-2.15,-.12,.45]],[14,[-1.85,.12,.45]],[15,[-2.2,-.12,.05]],[16,[-1.8,.12,.05]]])joints[i]=v;
        p.body_joints_xyz_m=joints;p.body_pose_source=interpolated?"rtmpose_interpolated_plane_estimate":"rtmpose_plane_estimate";
      }
      drawSpatialPreview({ctx},{spatial_reconstruction:{state:"complete",court_length_m:18,court_width_m:9,vertical_calibrated:true,trajectory_space_bounds_m:[20,10,10]},frames:[{frame:30,players:missing?[]:[{id:42,identity_conflict:conflict}],spatial:{players:[p]}}]},30,linked?new Map([["42","Player A"]]):undefined);
      delete ctx.stroke;delete ctx.arc;delete ctx.fillText;delete ctx.fill;
      return {lines,dots,labels,paint};
    };})()`);
  for(const mode of ["3d"]){
    const generic=await evaluate("fixtureBody("+JSON.stringify(mode)+',"schematic")');
    const pose=await evaluate("fixtureBody("+JSON.stringify(mode)+',"pose")');
    assert.ok(generic.lines>=4 && generic.dots.length>=1,"Missing pose must render a figure, not just a dot");
    assert.ok(pose.lines>=7,"Pose joints must render connected body parts");
    assert.ok(pose.labels.includes("42"));
    assert.deepEqual(await evaluate("fixtureBody("+JSON.stringify(mode)+',"pose",false)'),{lines:0,dots:[],paint:[],labels:(await evaluate("fixtureBody("+JSON.stringify(mode)+',"pose",false)')).labels});
    const disabledPose=await evaluate("fixtureBody("+JSON.stringify(mode)+',"pose",true,false)');
    assert.equal(disabledPose.lines,generic.lines,"Pose visibility toggle selects schematic figure");
  }
  for(const mode of ["3d"])for(const kind of ["pose","schematic"])for(const far of [false,true]){
    const query=(interpolated,linked,conflict)=>"fixtureBody("+JSON.stringify(mode)+","+JSON.stringify(kind)+",true,true,"+[interpolated,linked,conflict,far].join(",")+")";
    const measured=await evaluate(query(false,false,false));
    const inferred=await evaluate(query(true,true,false));
    assert.ok(measured.paint.length>0);
    assert.deepEqual(inferred.paint,measured.paint,"Interpolation must not change player color or opacity");
    const crossed=await evaluate("fixtureBody("+JSON.stringify(mode)+","+JSON.stringify(kind)+",true,true,true,true,false,"+far+",true,true)");
    assert.deepEqual(crossed.paint,measured.paint,"Saved team color survives crossing net and missing camera detection");
    const unknown=await evaluate("fixtureBody("+JSON.stringify(mode)+","+JSON.stringify(kind)+",true,true,true,false,false,"+far+",false,true,true)");
    assert.ok(unknown.paint.length>0&&unknown.paint.every(([color])=>color==="#b8c2ce"),"Unknown team must not be inferred from position");
    const touching=await evaluate("fixtureBody("+JSON.stringify(mode)+","+JSON.stringify(kind)+",true,true,true,true,false,"+far+",true,true,false,true)");
    assert.ok(touching.paint.length>0&&touching.paint.every(([color,alpha])=>color==="#c084fc"&&alpha===1),"Attributed contact highlights the entire player purple");
    assert.deepEqual((await evaluate(query(false,false,false))).paint,measured.paint,"Team color returns after contact");
    assert.ok(inferred.labels.includes("Player A")&&!inferred.labels.includes("42"),"Bound player name");
    assert.ok((await evaluate(query(true,false,false))).labels.includes("42"),"Unbound ID");
    assert.ok((await evaluate(query(true,true,true))).labels.includes("42"),"Conflicting ID");
  }
  console.log("Spatial players: consistent colors, linked names, unbound/conflicting ID, body rendering and toggles: PASS");
  const keyboardStart=source.indexOf("  // Left/right arrows scrub the one source-wide timeline");
  const keyboardEnd=source.indexOf('  ui.video.addEventListener("keydown"',keyboardStart);
  const keyboard=source.slice(keyboardStart,keyboardEnd);
  await evaluate(`(()=>{const s={project:"p",video:"v",videoKey:"p:v",current:"a",generation:1,seekAt:100};const ui={video:{readyState:2,currentTime:100,paused:true,pause(){this.paused=true;}},list:document.querySelector("#studio-rallies")};const overlay={presentedTime:null};const timeline={data:null},training={active:false};const previewIsVisible=()=>true,timelineDuration=()=>200,alignActiveRally=()=>{};window.fixtureKeyActions=[];const toggleVideoPlayback=()=>fixtureKeyActions.push("space");const seekTimeline=(t)=>{fixtureKeyActions.push(t>ui.video.currentTime?"right":"left");s.seekAt=t;ui.video.currentTime=t;};window.VolleyballUi={engine:{volley_preview_seek_step:(t,d)=>t+d*.1,volley_preview_seek_hold_delta:()=>0}};window.resetFixtureKeys=()=>{fixtureKeyActions.length=0;s.current="a";ui.list.innerHTML='<article class="rally-card" data-rally-id="a"></article><article class="rally-card" data-rally-id="b"></article>';for(const c of ui.list.children)c.addEventListener("click",()=>{s.current=c.dataset.rallyId;fixtureKeyActions.push(s.current);});};`+keyboard+"})()");
  for(const mode of ["processed","raw","spatial"]){
    await evaluate(`resetFixtureKeys();document.querySelector("#studio-overlay-${mode}").focus()`);
    for(const [key,code,vk] of [[" ","Space",32],["ArrowRight","ArrowRight",39],["ArrowLeft","ArrowLeft",37],["ArrowDown","ArrowDown",40],["ArrowUp","ArrowUp",38]]){
      await call("Input.dispatchKeyEvent",{type:"rawKeyDown",key,code,windowsVirtualKeyCode:vk});
      await call("Input.dispatchKeyEvent",{type:"keyUp",key,code,windowsVirtualKeyCode:vk});
    }
    const result=await evaluate("({actions:fixtureKeyActions,mode:document.activeElement.id})");
    assert.deepEqual(result.actions,["space","right","left","b","a"],mode+" keyboard focus");
    assert.equal(result.mode,"studio-overlay-"+mode,"Keyboard keeps focus on the overlay tab");
  }
  console.log("Preview keyboard: real browser focus on all three preview tabs: PASS");
  const measure=()=>Object.fromEntries([".viewer-layout",".viewer-panel",".viewer-head",".video-wrap",".video-timeline",".rallies-panel"].map(s=>{const {x,y,width,height}=document.querySelector("#studio-preview-view "+s).getBoundingClientRect();return [s,[x,y,width,height]];}));
  const snapshot=()=>evaluate("("+measure+")()");
  const changes=[];
  function compare(before,after,label){
    for(const key of Object.keys(before))for(let i=0;i<4;i++)if(Math.abs(before[key][i]-after[key][i])>1)
      changes.push(label+" "+key+" "+JSON.stringify(before[key])+" -> "+JSON.stringify(after[key]));
  }
  for(const [width,height] of [[1920,1080],[1440,900],[1100,700],[800,900],[480,812]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
    const quick=await evaluate(`(()=>{const q=s=>document.querySelector(s),box=s=>{const r=q(s).getBoundingClientRect();return {left:r.left,right:r.right,top:r.top,bottom:r.bottom};};return {button:box("#studio-quick-open"),brand:box(".brand"),text:box(".brand strong"),sidebar:box(".sidebar"),project:box("#studio-project"),add:box("#studio-project-new"),analysis:box("#studio-analysis-choice"),net:box(".sidebar-net"),sourceColumns:getComputedStyle(q(".studio-source-chain")).gridTemplateColumns.split(" ").length};})()`);
    assert.ok(quick.button.left>=quick.text.right-1&&quick.button.right<=quick.brand.right+1&&quick.button.right<=quick.sidebar.right+1,"Quick Reel fits to the right of the brand at "+width+": "+JSON.stringify(quick));
    assert.ok(Math.abs((quick.button.top+quick.button.bottom)/2-(quick.text.top+quick.text.bottom)/2)<15,"Quick Reel aligns with brand at "+width);
    assert.ok(quick.add.right<=quick.project.left&&quick.add.top===quick.project.top&&quick.project.right<=quick.sidebar.right&&quick.analysis.right<=quick.sidebar.right&&quick.project.bottom<=quick.analysis.top,"Sidebar selectors fit and stack at "+width);
    assert.ok(quick.analysis.bottom<=quick.net.top&&quick.net.bottom>quick.net.top,"Net below selectors at "+width);
    assert.equal(quick.sourceColumns,1,"Project and analysis columns at "+width);
    assert.deepEqual(await evaluate('[...document.querySelectorAll(".studio-source-chain select")].filter(node=>node.getBoundingClientRect().width>0).map(node=>node.id)'),["studio-project","studio-analysis-choice"]);
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:0,y:0});
    await evaluate(`document.querySelector(".content").scrollTop=0;document.querySelector("#studio-rallies").innerHTML=fixtureCard.repeat(30);document.querySelector("#studio-video-time").textContent="—";document.querySelector("#studio-rally-total").textContent="—";document.querySelector("#studio-rally-favorite-total").textContent="0";document.querySelector("#studio-timeline-status").textContent="Выберите CPU-версию";document.querySelector("#studio-timeline-manual-key").hidden=true;`);

    const toolbar=await evaluate(`(()=>{const q=s=>document.querySelector(s),box=s=>{const r=q(s).getBoundingClientRect();return {top:r.top,bottom:r.bottom,left:r.left,right:r.right,width:r.width};};const actions=q('#studio-overlay-actions');actions.classList.remove('hidden');const result={filters:box('.video-overlay-filters'),actions:box('#studio-overlay-actions'),modes:box('.video-overlay-modes'),video:box('#studio-preview-view .video-wrap')};actions.classList.add('hidden');return result;})()`);
    const precedingBottom=Math.max(toolbar.filters.bottom,toolbar.modes.bottom);
    assert.ok(toolbar.actions.top>=toolbar.filters.bottom-1&&toolbar.actions.top-precedingBottom<=10,`Touch filters must follow the display filters without a blank row at ${width}: ${JSON.stringify(toolbar)}`);
    assert.ok(toolbar.modes.right<=toolbar.video.right&&toolbar.modes.left>=toolbar.video.left,"All three modes fit the video at "+width);
    const compact=await evaluate(`(()=>{const card=document.querySelector(".rally-card");const rows=getComputedStyle(card).gridTemplateRows.split(" ").length;const height=card.getBoundingClientRect().height;const note=document.createElement("div");note.className="rally-card-techniques";note.textContent="Touch events";card.insertBefore(note,card.querySelector(".rally-card-teams"));card.style.gridTemplateAreas='"head" "foot" "types" "teams" "progress"';const extra=card.getBoundingClientRect().height-height;const expected=note.getBoundingClientRect().height+parseFloat(getComputedStyle(card).rowGap);note.remove();card.style.removeProperty("grid-template-areas");return {rows,extra,expected};})()`);
    assert.equal(compact.rows,4,"No reserved breakdown row at "+width);
    assert.ok(compact.extra>0&&Math.abs(compact.extra-compact.expected)<=1,"Card shrinks by the removed row and gap at "+width);
    if(width<=780)await evaluate('document.querySelector(".rally-card").scrollIntoView({block:"center"})');
    await evaluate('(()=>{window.fixtureWarmRequests=0;const card=document.querySelector(".rally-card");const video=document.querySelector("#studio-video");card.addEventListener("pointerenter",()=>window.VolleyballPlayback.warmSource(video,"fixture","alternate.mp4",12));})()');
    const hoverBefore=await snapshot();
    const point=await evaluate(`(()=>{const r=document.querySelector(".rally-card").getBoundingClientRect();return {x:r.x+10,y:r.y+10}})()`);
    assert.ok(point.y>=0&&point.y<height,"Card must be visible for real hover "+width);
    {
      await call("Input.dispatchMouseEvent",{type:"mouseMoved",...point});
      await delay(180);
      assert.equal(await evaluate('document.querySelector(".rally-card").matches(":hover")'),true,"Actual hover "+width);
      assert.equal(await evaluate("window.fixtureWarmRequests"),1,"Actual alternate-source prewarm "+width);
      compare(hoverBefore,await snapshot(),width+" hover/prewarm");
      await evaluate('document.querySelector(".rally-card").classList.add("active","gold");document.querySelector(".rally-card").focus({preventScroll:true})');
      compare(hoverBefore,await snapshot(),width+" active/focus");
    }
    const before=await snapshot();
    for(const mode of ["3d","camera"]){
      await evaluate("drawFixtureSpatial("+JSON.stringify(mode)+")");
      compare(before,await snapshot(),width+" spatial "+mode);
    }
    await evaluate(`document.querySelector("#studio-video-time").textContent="01:23:45.678 / 12:34:56.789";document.querySelector("#studio-rally-total").textContent="12:34:56";document.querySelector("#studio-rally-favorite-total").textContent="01:23:45";document.querySelector("#studio-timeline-status").textContent="Шкала недоступна: "+"длинное сообщение об ошибке ".repeat(20);document.querySelector("#studio-timeline-manual-key").hidden=false;`);
    compare(before,await snapshot(),width+" data/status");
    await evaluate('document.querySelector("#studio-rallies").innerHTML=fixtureCard');
    compare(before,await snapshot(),width+" short list");
  }
  const activitySource=readFileSync(new URL("studio_ui.js",root),"utf8").split("// Minimal browser adapters")[0];
  await evaluate(`window.fetch=async()=>{window.fixtureWarmRequests++;await new Promise(r=>setTimeout(r,350));return {ok:true,json:async()=>({state:"pending"})}};`);
  await evaluate(activitySource);
  for(const [width,height] of [[1920,1080],[1440,900],[1280,720],[1100,539],[800,600],[781,540],[780,539],[480,812]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:0,y:0});
    await evaluate(`(()=>{
      const q=s=>document.querySelector(s),list=q("#studio-rallies");
      q(".content").scrollTop=0;list.innerHTML=fixtureCard.repeat(30);
      q("#studio-timeline-middle").textContent="00:00.0";q("#studio-timeline-end").textContent="12:34:56";
      const card=list.children[2],video=q("#studio-video");
      list.scrollTop=card.getBoundingClientRect().top-list.getBoundingClientRect().top+list.scrollTop;
      card.addEventListener("pointerenter",()=>window.VolleyballPlayback.warmSource(video,"fixture","long-"+${width}+".mp4",12));
      if(${width}<=780)card.scrollIntoView({block:"center"});
      window.fixtureWarmRequests=0;
    })()`);
    const before=await snapshot();
    const point=await evaluate(`(()=>{const list=document.querySelector("#studio-rallies"),r=list.children[2].getBoundingClientRect(),l=list.getBoundingClientRect();return {x:r.x+15,y:Math.max(r.y+8,l.y+2)}})()`);
    assert.ok(point.y>=0&&point.y<height,"Scrolled rally visible "+width+" "+JSON.stringify(point));
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",...point});
    await delay(220);
    assert.equal(await evaluate('document.querySelector("#studio-rallies").children[2].matches(":hover")'),true,"Actual scrolled hover "+width);
    assert.equal(await evaluate("window.fixtureWarmRequests"),1,"Slow prewarm started "+width);
    compare(before,await snapshot(),width+" slow hover in scrolled list");
    await delay(250);
    compare(before,await snapshot(),width+" slow hover completed");
    await evaluate(`(()=>{
      const q=s=>document.querySelector(s);
      q("#studio-timeline-middle").textContent="12345:12:34.567";
      q("#studio-timeline-end").textContent="12:34:56 / "+("long duration ".repeat(50));
      q("#studio-video-time").textContent="01:23:45.678 / 12:34:56.789";
      q("#studio-overlay-status").classList.remove("hidden");
      q("#studio-overlay-status").textContent="Loading… ".repeat(100);
      q("#studio-video-empty").classList.add("hidden");
      const layer=document.createElement("div");layer.className="studio-preview-handoff";layer.innerHTML='<canvas width="3840" height="2160"></canvas><span>Loading…</span>';q(".video-wrap").append(layer);
    })()`);
    compare(before,await snapshot(),width+" async media/timeline status");
    await evaluate('document.querySelector("#studio-rallies").children[2].focus({preventScroll:true});');
    compare(before,await snapshot(),width+" focus after media/status");
    await evaluate(`document.querySelector(".studio-preview-handoff").remove();document.querySelector("#studio-overlay-status").classList.add("hidden");`);
  }
  assert.equal(changes.length,0,changes.join("\n"));
  console.log("Preview isolation: slow background prewarm, scrolled rail and media/status changes at eight viewports: PASS");
  const flow=readFileSync(new URL("studio_tabs.js",root),"utf8");
  const part=(begin,end)=>flow.slice(flow.indexOf(begin),flow.indexOf(end,flow.indexOf(begin)));
  const graphFixture=[
    'const $=id=>document.getElementById(id);window.VolleyballUi={translate:x=>x};const openGraphSettings=()=>{};',
    part("const make=","const api="),
    part("const pipelineStages=","const pipelineId="),
    part("const pipelineEdges=","const graphLinkState="),
    'const graphLinkState=condition=>condition==="no_pose"?"disabled":condition==="pose"?"optional":"available";',
    part("const paintGraphEdges=",'$("analysis-flow-feedback")'),
    part("const graphHoverDescriptions=","let graphMoved="),
    part("const graphLabel=","const graphSvg="),
    part("const graphSvg=","const pipelineStageActivity="),
    'const view=document.querySelector("#studio-analysis-view");for(const child of view.parentElement.children)if(child!==view)child.classList.add("hidden");view.classList.remove("hidden");const diagram=document.querySelector("#analysis-flow-diagram");createPipelineGraph(diagram,{});window.drawTestGraph=()=>{diagram.querySelector("[data-stage-id=tracking]").classList.add("is-active");paintGraphEdges(diagram,{},["tracking"]);drawGraphEdges(diagram);};'
  ].join("\n");
  await evaluate("(()=>{"+graphFixture+"})()");
  assert.equal(await evaluate('document.querySelectorAll("#analysis-flow-diagram .analysis-flow-phase,#analysis-flow-diagram h3").length'),0);
  assert.equal(await evaluate('document.querySelectorAll("#analysis-flow-diagram .analysis-flow-grid > .analysis-flow-cards").length'),2);
  for(const [width,height] of [[1920,1080],[1440,900],[1100,700],[800,900],[480,812]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
    await evaluate("window.drawTestGraph()");
    const buttons=await evaluate(`(()=>["full"].map(phase=>{const b=document.getElementById("analysis-flow-"+phase+"-start"),r=b.getBoundingClientRect(),h=b.parentElement.getBoundingClientRect();return {phase,owner:b.closest(".analysis-flow-phase")?.dataset.phase??"toolbar",visible:r.width>0&&r.height>0,aligned:Math.abs(r.right-h.right)<1,unique:document.querySelectorAll("#"+b.id).length===1}}))()`);
    assert.deepEqual(buttons,[{phase:"full",owner:"toolbar",visible:true,aligned:true,unique:true}],width+" single analysis start button placement");
    const result=await evaluate(`(()=>{const nodes=[...document.querySelectorAll("#analysis-flow-diagram .analysis-flow-node")];return nodes.map(n=>{const r=n.getBoundingClientRect(),h=n.querySelector(".analysis-flow-node-heading-row").getBoundingClientRect(),g=n.closest(".analysis-flow-rally,.analysis-flow-cards").getBoundingClientRect(),pad=n.closest(".analysis-flow-rally")?9:0;return {id:n.dataset.stageId,w:r.width,h:r.height,x:r.left,y:r.top,right:r.right,gridLeft:g.left+pad,gridRight:g.right-pad,phase:n.closest(".analysis-flow-cards").dataset.phase,inside:h.top>=r.top&&h.bottom<=r.bottom};});})()`);
    assert.equal(result.length,19);
    assert.deepEqual(result.filter(n=>n.phase==="cpu").map(n=>n.id),["tracking","touches","rally_score","publish","identity","spatial_reconstruction"]);
    const rosterPulse=await evaluate(`(()=>{
      const roster=document.querySelector('[data-stage-id="boxes"]');
      const links=[document.querySelector('[data-edge-source="players"][data-edge-target="boxes"]'),document.querySelector('[data-edge-source="boxes"][data-edge-target="pose"]')];
      const rect=roster.getBoundingClientRect();
      roster.classList.add("is-waiting");
      window.drawTestGraph();
      const names=[roster,...links].map(node=>getComputedStyle(node).animationName);
      const visible=links.every(link=>link.getTotalLength()>0&&getComputedStyle(link).visibility==="visible");
      const stable=rect.width===roster.getBoundingClientRect().width&&rect.height===roster.getBoundingClientRect().height;
      roster.classList.remove("is-waiting");
      window.drawTestGraph();
      return {names,visible,stable,reduced:matchMedia("(prefers-reduced-motion: reduce)").matches};
    })()`);
    assert.ok(rosterPulse.visible&&rosterPulse.stable,width+" Rally Roster waiting layout");
    assert.deepEqual(rosterPulse.names,rosterPulse.reduced?["none","none","none"]:["roster-wait","roster-link-wait","roster-link-wait"]);
    const handoff=await evaluate(`(()=>{const arrow=document.querySelector('[data-edge-source="pose"][data-edge-target="tracking"]');return [arrow.getTotalLength()>0,getComputedStyle(arrow).visibility,arrow.classList.contains("is-active"),matchMedia("(prefers-reduced-motion: reduce)").matches||getComputedStyle(arrow).animationName==="analysis-flow-pulse"]})()`);
    assert.deepEqual(handoff,[true,"visible",true,true],width+" Finalize arrow");
    const group=await evaluate(`(()=>{const group=document.querySelector("#analysis-flow-diagram .analysis-flow-rally"),r=group.getBoundingClientRect();return [...group.querySelectorAll(".analysis-flow-node")].map(n=>{const b=n.getBoundingClientRect();return b.left>=r.left&&b.right<=r.right&&b.top>=r.top&&b.bottom<=r.bottom?n.dataset.stageId:null})})()`);
    assert.deepEqual(group,["serve_detector","touch_detector","net_detector","sand_detector","under_net_detector","ball_hold_detector"]);
    assert.deepEqual(result.slice(3,11).map(n=>n.id),[...group,"rallies","players"]);
    const misplaced=await evaluate(`[...document.querySelectorAll("#analysis-flow-diagram .analysis-flow-node")].filter(node=>{
      const icon=node.querySelector(".analysis-flow-node-icon").getBoundingClientRect();
      const title=node.querySelector(".analysis-flow-node-title").getBoundingClientRect();
      if(!node.closest(".analysis-flow-rally"))return icon.bottom>title.top;
      return icon.left<title.right||Math.abs(icon.top+icon.height/2-title.top-title.height/2)>1||icon.right>node.getBoundingClientRect().right;
    }).map(node=>node.dataset.stageId)`);
    assert.deepEqual(misplaced,[],width+" stage icon placement");
    const primary=result.filter(n=>n.phase==="gpu");
    const rally=primary.find(n=>n.id==="rallies");
    const children=primary.filter(n=>group.includes(n.id));
    assert.ok(children.every(n=>n.y+n.h<rally.y));
    assert.ok(Math.abs((children[0].x+children.at(-1).right)/2-rally.x-rally.w/2)<1);
    if(width>=1100){
      assert.equal(new Set(primary.map(n=>n.y)).size,2,"Two primary rows at "+width);
      assert.equal(primary.filter(n=>n.y===rally.y).length,7);
    }
    assert.ok(await evaluate(`[...document.querySelectorAll(".analysis-flow-rally .analysis-flow-node-stats")].filter(n=>n.getBoundingClientRect().height>0).length===6`));
    assert.deepEqual(result.slice(0,3).map(n=>n.id),["video","ball","ball_stabilizer"]);
    assert.equal(result.find(n=>n.id==="spatial_reconstruction").phase,"cpu");
    assert.ok(result[0].w>0&&result[0].h>0);
    for(const n of result){
      assert.ok(Math.abs(n.h-(group.includes(n.id)?68:112))<=1,width+" incorrect stage height "+JSON.stringify(n));
      assert.ok(n.inside,width+" clipped title "+n.id);
    }
    for(const phase of ["gpu","cpu"]){
      const cards=result.filter(n=>n.phase===phase);
      const rows=Map.groupBy(cards,n=>n.y);
      for(const row of rows.values()){
        assert.ok(row.every(n=>Math.abs(n.w-row[0].w)<=1),width+" different widths within row of "+phase);
        assert.ok(Math.abs(Math.min(...row.map(n=>n.x))-row[0].gridLeft)<=1,width+" empty left columns "+phase);
        assert.ok(Math.abs(Math.max(...row.map(n=>n.right))-row[0].gridRight)<=1,width+" empty right columns "+phase);
        assert.ok(row.every((n,i)=>!i||(phase==="gpu"?row[i-1].x<n.x:row[i-1].x>n.x)),width+" stage order "+phase);
      }
    }
  }
  console.log("Analysis stage geometry: equal widths within each row, full rows, compact rally stages and Spatial Reconstruction in the unified graph across five viewports: PASS");
  console.log("Preview geometry: real pointer hover, duration/status updates and list changes across five viewports: PASS");
  await evaluate(`document.querySelector("#studio-nav-analysis").classList.add("active");document.querySelector("#studio-build-commit-slot").outerHTML='<small class="studio-build-commit">Commit · <code>12345678</code></small>'`);
  for(const [width,height] of [[1920,1080],[1440,900],[800,900],[480,812]]){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false});
    for(const density of ["comfortable","compact"]){
      const footer=await evaluate(`(()=>{document.body.dataset.uiDensity="${density}";const q=s=>document.querySelector(s),box=s=>{const r=q(s).getBoundingClientRect();return {left:r.left,right:r.right,top:r.top,bottom:r.bottom,width:r.width};};return {nav:box(${JSON.stringify(width>650?".menu .active":".menu")}),sidebar:box(".sidebar"),first:box("#studio-language-toggle"),middle:box("#studio-restart"),last:box("#studio-video-library-toggle"),commit:box(".studio-build-commit")};})()`);
      const label=width+" "+density+": "+JSON.stringify(footer);
      assert.ok(Math.abs(footer.first.left-footer.nav.left)<=1&&Math.abs(footer.last.right-footer.nav.right)<=1,"Sidebar actions align with navigation: "+label);
      assert.ok(Math.abs((footer.middle.left-footer.first.right)-(footer.last.left-footer.middle.right))<=1,"Equal action spacing: "+label);
      assert.ok(Math.abs((footer.commit.top-footer.first.bottom)-(footer.sidebar.bottom-footer.commit.bottom))<=1,"Commit centered between actions and bottom: "+label);
      assert.ok(Math.abs((footer.commit.left+footer.commit.right)/2-(footer.nav.left+footer.nav.right)/2)<=1,"Commit centered horizontally: "+label);
    }
  }
  console.log("Sidebar footer: aligned buttons and symmetric commit at four viewports and two densities: PASS");
  await call("Emulation.setDeviceMetricsOverride",{width:1100,height:720,deviceScaleFactor:1,mobile:false});
  await evaluate(`(()=>{
    const editor=document.querySelector("#studio-analysis-editor");
    document.body.replaceChildren(editor);
    editor.open=true;
    const stage=document.querySelector("#studio-analysis-stage");
    stage.style.cssText="position:fixed;left:20px;top:20px;width:960px;height:540px;z-index:1000";
    const video=stage.querySelector("video");
    Object.defineProperties(video,{videoWidth:{value:1920},videoHeight:{value:1080},src:{value:"",writable:true}});
    video.style.background="linear-gradient(130deg,#225583,#438658)";
    window.VolleyballStudioActivity={fetch:async(path,options)=>{
      if(options.body)window.savedEdit=JSON.parse(options.body);
      return Response.json({trim_end_sec:60});
    }};
  })()`);
  await evaluate(readFileSync(new URL("studio_editor.js",root),"utf8"));
  const checkZoom=async()=>{
    const el=name=>document.getElementById("studio-analysis-"+name);
    await window.VolleyballEditor.load("fixture","zoom.mp4");
    el("net-mode").click();
    const scroll=el("scroll"),canvas=el("court"),frame=el("frame");
    const box=node=>node.getBoundingClientRect();
    for(let i=0;i<14;i++)el("zoom-in").click();
    const start=box(canvas);
    const points=[];
    for(const limit of [0,100000]){
      scroll.scrollLeft=scroll.scrollTop=limit;
      await new Promise(requestAnimationFrame);
      const image=box(frame),view=box(canvas);
      if(view.left!==start.left||view.top!==start.top||view.width!==960||view.height!==540)throw Error("Canvas moved");
      const x=limit?image.right-96:image.left+96,y=limit?image.bottom-54:image.top+54;
      if(document.elementFromPoint(x,y)!==canvas)throw Error("Point inaccessible "+[x,y,document.elementFromPoint(x,y)?.outerHTML.slice(0,160),getComputedStyle(canvas).pointerEvents]);
      canvas.dispatchEvent(new PointerEvent("pointerdown",{clientX:x,clientY:y}));
      points.push([(x-image.left)/image.width,(y-image.top)/image.height]);
    }
    await window.VolleyballEditor.finish();
    return {points,net:window.savedEdit.net,width:box(frame).width,height:box(frame).height};
  };
  const zoomResult=await evaluate("("+checkZoom+")()");
  assert.deepEqual(zoomResult,{points:[[.0125,.0125],[.9875,.9875]],net:[[.0125,.0125],[.9875,.9875]],width:7680,height:4320});
  if(process.env.VOLLEY_ZOOM_SCREENSHOT)writeFileSync(process.env.VOLLEY_ZOOM_SCREENSHOT,Buffer.from((await call("Page.captureScreenshot")).data,"base64"));
  console.log("PASS: court canvas and saved net coordinates at opposite scroll limits at 800%");
}finally{
  ws?.close();
  processHandle.kill();
  await delay(300);
  try{rmSync(dir,{recursive:true,force:true,maxRetries:3,retryDelay:100});}catch{}
}
