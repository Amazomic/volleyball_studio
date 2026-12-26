"use strict";
// Read-only active-job strip. The browser owns visibility; Rust owns progress.
// CPU endpoints currently run synchronously, so their bar is indeterminate.
(() => {
  const $=id=>document.getElementById(id);
  // Read the active model from Rust, not an outdated HTML label.
  const personDetector={variant:"",label:"Детектор игроков + RTMPose"};
  window.VolleyballPersonDetector=personDetector;
  const setPersonDetector=variant=>{
    personDetector.variant=variant;
    personDetector.label=variant==="rfdetr-medium"?"RF-DETR Medium + RTMPose":
      variant==="rfdetr-large"?"RF-DETR Large + RTMPose":
      variant==="rtmdet-nano"?"RTMDet-Nano + RTMPose":"Детектор игроков + RTMPose";
    const el=$("studio-raw-person-model");
    if(el)el.textContent=personDetector.label;
  };
  const refreshPersonDetector=async()=>{
    try{
      const response=await fetch("/internal/rewrite-status",{cache:"no-store",credentials:"same-origin"});
      if(!response.ok)throw Error("HTTP "+response.status);
      const status=await response.json();
      setPersonDetector(status.person_detector);
    }catch{setPersonDetector("");}
  };
  const root=$("studio-sidebar-tasks"),list=$("studio-sidebar-task-list");
  if(!root||!list)return;
  const tasks=new Map(),rows=new Map();
  let pollTimer=null,pollDelay=null;
  const preparationProjects=new Set();
  const labels={analysis:"Полный анализ",gpu:"1 фаза",cpu:"2 фаза",quick:"Быстрый рилс",montage:"Монтаж"};
  let trackedGpuProject="",trackedAnalysisProject="",trackedAnalysisQueue="",trackedAnalysisRun="",polling=false,refreshPending=false;
  const clamp=p=>Math.max(0,Math.min(100,p));
  const create=(tag,css,text)=>{
    const el=document.createElement(tag);
    if(css)el.className=css;
    if(text!==undefined)el.textContent=text;
    return el;
  };
  function render(){
    const active=[...tasks.entries()].filter(([,task])=>task.active);
    window.VolleyballStudioActivity?.setTaskActive?.("studio-job",active.length>0);
    root.classList.toggle("hidden",active.length===0);
    if(!active.length){
      list.replaceChildren();
      rows.clear();
      return;
    }
    const ordered=active.sort(([a],[b])=>{
      const order=key=>key.startsWith("gpu")?0:key.startsWith("cpu")?1:2;
      return order(a)-order(b);
    });
    for(const [key,task] of ordered){
      let item=rows.get(key);
      if(!item){
        const el=create("div","studio-sidebar-task");
        const head=create("div","studio-sidebar-task-head");
        const name=create("strong","studio-sidebar-task-name");
        const percent=create("span","studio-sidebar-task-percent");
        const stage=create("div","studio-sidebar-task-stage");
        const rail=create("div","studio-sidebar-task-rail");
        rail.setAttribute("role","progressbar");
        rail.setAttribute("aria-valuemin","0");
        rail.setAttribute("aria-valuemax","100");
        const fill=create("span","studio-sidebar-task-fill");
        rail.append(fill);
        head.append(name,percent);
        el.append(head,stage,rail);
        item={el,name,percent,stage,rail,fill};
        rows.set(key,item);
      }
      item.name.textContent=task.label||labels[key]||"Обработка";
      item.stage.textContent=task.stage||"Выполняется";
      const pct=Number(task.progress);
      const measured=task.progress!==null&&task.progress!==undefined&&Number.isFinite(pct);
      item.rail.classList.toggle("is-indeterminate",!measured);
      if(measured){
        const amount=clamp(pct);
        item.fill.style.width=amount+"%";
        item.percent.textContent=amount.toFixed(0)+"%";
        item.rail.setAttribute("aria-valuenow",String(amount));
        item.rail.setAttribute("aria-valuetext",amount.toFixed(0)+"%");
      }else{
        item.fill.style.width="40%";
        item.percent.textContent="•••";
        item.rail.removeAttribute("aria-valuenow");
        item.rail.setAttribute("aria-valuetext","Выполняется, процент неизвестен");
      }
      item.rail.setAttribute("aria-label",item.name.textContent);
    }
    list.replaceChildren(...ordered.map(([key])=>rows.get(key).el));
    for(const key of [...rows.keys()]){
      if(!tasks.get(key)?.active)rows.delete(key);
    }
  }
  function set(kind,detail={}){
    if(typeof kind!=="string"||!kind)return;
    if(detail.active===false){clear(kind);return;}
    const task={
      active:true,
      label:typeof detail.label==="string"?detail.label:labels[kind]||"Обработка",
      stage:typeof detail.stage==="string"?detail.stage:"Выполняется",
      progress:Number.isFinite(detail.progress)?clamp(detail.progress):null
    };
    tasks.set(kind,task);
    if(kind==="gpu"&&typeof detail.projectId==="string"&&detail.projectId){
      trackedGpuProject=detail.projectId;
    }
    if(kind==="analysis"&&typeof detail.projectId==="string"&&detail.projectId){
      if(trackedAnalysisProject!==detail.projectId){trackedAnalysisQueue="";trackedAnalysisRun="";}
      trackedAnalysisProject=detail.projectId;
    }
    render();
    schedule();
  }
  function clear(kind){
    if(!tasks.has(kind))return;
    tasks.delete(kind);
    render();
    schedule();
  }
  // An idle studio must not hammer three status endpoints every 2.6 s around
  // the clock. Poll fast only while a task is active; otherwise back off to
  // 30 s. User actions and server events wake the loop immediately.
  function schedule(){
    const delay=tasks.size?2600:30000;
    if(!restarting&&pollTimer!==null&&pollDelay===delay)return;
    if(pollTimer!==null)clearTimeout(pollTimer);
    if(restarting){pollTimer=null;return;}
    pollDelay=delay;
    pollTimer=setTimeout(async()=>{
      pollTimer=null;
      await refresh();
      schedule();
    },delay);
  }
  const api=async url=>{
    if((url.startsWith("/api/studio/pipeline/status?")||url==="/api/montage/native/status")&&window.VolleyballStudioActivity.statusJson)
      return window.VolleyballStudioActivity.statusJson(url);
    const res=await window.VolleyballStudioActivity.fetch(url,{cache:"no-store",credentials:"same-origin"});
    if(!res.ok)throw Error("HTTP "+res.status);
    return res.json();
  };
  const query=(url,params)=>url+"?"+new URLSearchParams(params).toString();
  async function readGpu(){
    if(tasks.has("analysis")){clear("gpu");return;}
    const current=$("studio-project")?.value||"";
    const project=trackedGpuProject||current;
    if(!project){clear("gpu");return;}
    const data=await api(query("/api/inference/native/full/active",{project_id:project}));
    if(data.project_id!==project||data.schema!=="volley-native-active-gpu/1")return;
    if(!data.active){
      if(project===trackedGpuProject)trackedGpuProject="";
      clear("gpu");
      return;
    }
    const model=data.model==="players"?personDetector.label:data.model==="ball"?"VballNet":"GPU";
    set("gpu",{projectId:project,label:"Анализ GPU · "+model,
      stage:{"queued":"В очереди","loading_model":"Загрузка модели","running":"Инференс"}[data.phase]||
        String(data.phase||"Обработка"),progress:Number.isFinite(data.progress_percent)?data.progress_percent:null});
  }
  async function readPipeline(){
    const current=$("studio-project")?.value||"";
    const project=trackedAnalysisProject||current;
    if(!project){clear("analysis");return;}
    const params={project_id:project};
    if(project===trackedAnalysisProject){
      if(trackedAnalysisQueue)params.queue_id=trackedAnalysisQueue;
      else if(trackedAnalysisRun)params.id=trackedAnalysisRun;
    }
    const data=await api(query("/api/studio/pipeline/status",params));
    if(project!==(trackedAnalysisProject||$("studio-project")?.value||""))return;
    if(data.schema!=="volley-studio-pipeline/1"||data.project_id!==project)return;
    window.dispatchEvent?.(new CustomEvent("volley:pipeline-status",{detail:data}));
    if(!data.project_queue?.active&&!["queued","running","cancelling"].includes(data.status)){
      if(project===trackedAnalysisProject){trackedAnalysisProject="";trackedAnalysisQueue="";trackedAnalysisRun="";}
      clear("analysis");return;
    }
    trackedAnalysisQueue=String(data.queue_id||"");
    trackedAnalysisRun=String(data.id||"");
    const currentStage=Array.isArray(data.stages)?data.stages.at(-1):null;
    const done=Number(currentStage?.frames_processed);
    const total=Number(currentStage?.frames_total);
    const hasFrames=currentStage?.frames_processed!=null&&currentStage?.frames_total!=null&&
      Number.isSafeInteger(done)&&Number.isSafeInteger(total)&&done>=0&&total>0;
    const detail=hasFrames?" · "+done.toLocaleString("ru-RU")+"/"+total.toLocaleString("ru-RU")+
      " кадров ("+(100*done/total).toFixed(1)+"%)":"";
    const queue=data.project_queue;
    set("analysis",{projectId:project,label:queue?"Анализ проекта":"Анализ и постобработка",
      stage:(queue?queue.completed_videos+"/"+queue.total_videos+" видео · ":"")+String(data.stage||"Обработка")+detail,
      progress:queue?.progress_percent??(Number.isFinite(data.progress_percent)?data.progress_percent:null)});
  }
  async function readPreparation(){
    const current=$("studio-project")?.value||"";
    const projects=new Set(preparationProjects);
    if(current)projects.add(current);
    await Promise.allSettled([...projects].map(async project=>{
      const data=await api(query("/api/project-preparation",{project_id:project}));
      if(data.project_id!==project||!Array.isArray(data.videos))return;
      const prefix="preparation:"+project+":";
      const active=new Set();
      for(const video of data.videos){
        if(typeof video.video!=="string"||!["queued","preparing"].includes(video.state))continue;
        const key=prefix+video.video;
        active.add(key);
        set(key,{label:"Подготовка видео",
          stage:video.video+" · "+(video.state==="queued"?"В очереди":"Подготовка видео"),
          progress:Number.isFinite(video.progress)?video.progress:null});
      }
      for(const key of tasks.keys()){
        if(key.startsWith(prefix)&&!active.has(key))clear(key);
      }
      if(active.size)preparationProjects.add(project);
      else preparationProjects.delete(project);
    }));
  }
  const previewTasks=new Map();
  async function readPreviews(){
    const data=await api("/api/video-primary-preview/tasks");
    if(data.schema!=="volley-primary-preview-tasks/1"||!Array.isArray(data.tasks))return;
    const active=new Map();
    for(const job of data.tasks){
      if(typeof job.project_id!=="string"||typeof job.video!=="string")continue;
      const key="primary-preview:"+JSON.stringify([job.project_id,job.video]);
      active.set(key,job);
      const mode=job.stage==="gpu"?" · GPU":job.stage==="cpu"?" · CPU":"";
      const stage={checking:"Проверка источника",gpu:"NVDEC · CUDA · NVENC",cpu:"Резервное кодирование",verifying:"Проверка MP4"}[job.stage]||"Подготовка";
      set(key,{label:"Подготовка предпросмотра"+mode,stage:job.video+" · "+stage,
        progress:Number.isFinite(job.progress)?job.progress:null});
    }
    for(const [key,job] of previewTasks){
      if(!active.has(key)){
        clear(key);
        window.dispatchEvent?.(new CustomEvent("volley:primary-preview-ready",{detail:{project_id:job.project_id,video:job.video}}));
      }
    }
    previewTasks.clear();
    for(const [key,job] of active)previewTasks.set(key,job);
  }
  async function readQuick(){
    const data=await api("/api/quick-reel/native/status");
    if(data.status!=="queued"&&data.status!=="running"){clear("quick");return;}
    const stages=["Подготовка","GPU","CPU","Монтаж"];
    const idx=Number(data.stage_index);
    const stage=typeof data.stage==="string"&&data.stage.trim()?data.stage:
      (idx>=1&&idx<=4?stages[idx-1]:"В очереди");
    set("quick",{label:"Быстрый рилс",stage,
      progress:Number.isFinite(data.progress)?data.progress:null});
  }
  async function readMontage(){
    const data=await api("/api/montage/native/status");
    window.dispatchEvent?.(new CustomEvent("volley:montage-status",{detail:data}));
    if(!["queued","running"].includes(data.state)){
      clear("montage");
      return;
    }
    set("montage",{label:"Монтаж",
      stage:typeof data.stage==="string"&&data.stage.trim()?data.stage:
        (data.state==="queued"?"В очереди":"Сборка видео"),
      progress:Number.isFinite(data.overall_percent)?data.overall_percent:null});
  }
  async function refresh(){
    if(document.hidden||restarting)return;
    if(polling){refreshPending=true;return;}
    if(!window.VolleyballStudioActivity?.fetch)return;
    polling=true;
    try{
      // A failing status request never hides a still-running task.
      await readPipeline().catch(()=>{});
      await Promise.allSettled([readGpu(),readQuick(),readPreparation(),readMontage(),readPreviews()]);
    }finally{
      polling=false;
      if(refreshPending){refreshPending=false;void refresh();}
    }
  }
  const restartButton=$("studio-restart"),restartMessage=$("studio-restart-status");
  let restarting=false,restartWatcher=null,restartMedia=[];
  const releaseRestartMedia=()=>{
    restartMedia=[];
    for(const video of document.querySelectorAll?.("video[src]")||[]){
      restartMedia.push({video,src:video.getAttribute("src"),time:video.currentTime});
      video.pause();
      video.removeAttribute("src");
      video.load();
    }
  };
  const restartFailed=message=>{
    if(restartWatcher!==null)clearInterval(restartWatcher);
    restartWatcher=null;
    restarting=false;
    restartButton.disabled=false;
    for(const {video,src,time} of restartMedia){
      if(!video.isConnected||video.getAttribute("src"))continue;
      video.addEventListener("loadedmetadata",()=>{if(Number.isFinite(time))video.currentTime=time;},{once:true});
      video.src=src;
      video.load();
    }
    restartMedia=[];
    restartNotice(message,true);
    schedule();
    void refresh();
  };
  const restartNotice=(message,isError=false)=>{
    if(!restartMessage)return;
    restartMessage.textContent=message;
    restartMessage.classList.toggle("hidden",!message);
    restartMessage.classList.toggle("is-error",isError);
  };
  const waitForRestart=previousPid=>{
    let attempts=0,checking=false;
    restartWatcher=setInterval(async()=>{
      if(checking)return;
      checking=true;
      try{
        const result=await api("/internal/rewrite-status");
        if(result.pid===previousPid&&result.restart_failed===true){
          restartFailed("Не удалось пересобрать или перезапустить студию. Проверьте .studio-runtime/studio-restart.log.");
          return;
        }
        if(Number.isSafeInteger(result.pid)&&result.pid!==previousPid){
          clearInterval(restartWatcher);
          restartNotice("Студия перезапущена. Обновляем интерфейс…");
          window.location.reload();
          return;
        }
      }catch{/* A short connection loss is expected during the restart. */}
      finally{checking=false;}
      if(++attempts>=2400){
        restartFailed("Не удалось подтвердить перезапуск. Проверьте состояние сервера.");
      }
    },1500);
  };
  const restart=async()=>{
    if(restarting)return;
    restarting=true;
    restartButton.disabled=true;
    restartNotice("Проверяем задачи и запускаем безопасный перезапуск…");
    try{
      const response=await window.VolleyballStudioActivity.fetch("/api/studio/restart",{
        method:"POST",cache:"no-store",credentials:"same-origin",
        headers:{"Content-Type":"application/json"},body:"{}"
      });
      const result=await response.json().catch(()=>({}));
      if(!response.ok)throw Error(result.error||result.message||"HTTP "+response.status);
      if(result.scheduled!==true||!Number.isSafeInteger(result.previous_pid)){
        throw Error("Сервер не подтвердил перезапуск");
      }
      releaseRestartMedia();
      schedule();
      restartNotice("Ожидаем пересборки и запуска новой версии студии…");
      waitForRestart(result.previous_pid);
    }catch(error){
      restartFailed(error.message||String(error));
    }
  };
  restartButton?.addEventListener("click",restart);
  window.VolleyballTasks={set,clear,refresh,refreshMontage:readMontage};
  window.addEventListener("volley:pipeline-status",event=>{
    const data=event.detail;
    if(!data?.project_id||!["queued","running","cancelling"].includes(data.status)&&!data.project_queue?.active)return;
    trackedAnalysisProject=data.project_id;
    trackedAnalysisQueue=String(data.queue_id||"");
    trackedAnalysisRun=String(data.id||"");
  });
  const wake=()=>{
    const current=$("studio-project")?.value||"";
    if(current)preparationProjects.add(current);
    schedule();refresh();
  };
  $("studio-project")?.addEventListener("change",wake);
  window.addEventListener("volley:project-ready",wake);
  document.addEventListener("visibilitychange",()=>{if(!document.hidden)wake();});
  refreshPersonDetector();
  schedule();
  refresh();
})();
