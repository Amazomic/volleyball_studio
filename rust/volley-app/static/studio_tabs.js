"use strict";
// Browser-only DOM and same-origin network adapters. Rust/WASM validates
// navigation, language, settings and async load epochs; native Rust owns
// evidence checksums, stage isolation and revision-safe mutations.
(() => {
  const $ = id => document.getElementById(id);
  const ui = {
    preview:$("studio-preview-view"),montage:$("studio-montage-view"),
    analysis:$("studio-analysis-view"),
    players:$("studio-players-view"),report:$("studio-report-view"),quick:$("studio-quick-view"),
    project:$("studio-project"),video:$("studio-analysis-video"),
    note:$("studio-analysis-note"),start:$("studio-analysis-start"),
    gpuOnly:$("studio-analysis-gpu-only"),postOnly:$("studio-analysis-post-only"),
    reset:$("studio-analysis-reset"),
    progress:$("studio-analysis-progress"),profileDelta:$("studio-analysis-profile-delta"),
    logPanel:$("studio-analysis-log-panel"),logOutput:$("studio-analysis-log-output"),
    logCurrent:$("studio-analysis-log-current"),logCount:$("studio-analysis-log-count"),
    historyList:$("studio-history-list"),historyRefresh:$("studio-history-refresh"),historyMore:$("studio-history-more"),historyClear:$("studio-history-clear"),
    playerForm:$("studio-player-create"),playerName:$("studio-player-name"),
    playerList:$("studio-player-list"),playerCount:$("studio-player-count"),
    playerRefresh:$("studio-player-refresh")
  };
  const runtime=window.VolleyballUi;
  if(!runtime?.ready)throw Error("Studio UI initialization missing");
  const state={
    tab:"preview",analysisGeneration:0,playerGeneration:0,formProject:"",
    pipelineId:"",pipelineProject:"",pipelineQueue:"",pipelineTimer:null,
    starting:false,stopRequested:false,polling:false,pollErrors:0,completedId:"",completionNotice:null,
    logKey:"",logOffset:0,logBusy:false,logLastCall:"",logPending:null,
    historyRows:[],historyFilter:"all",historyEpoch:0,historyOffset:0,historyProject:"",latestPipeline:null,lastPipelineStatusAt:null,
    revision:"absent",players:[],mutating:false,playersLoaded:false,playersLoading:null,playersProject:null,
    projectMemberIds:new Set(),trackCoverScope:"",trackCovers:new Map(),playerTrackCounts:null
  };
  // Per-project form snapshot: store only deviations from the versioned gold
  // defaults. A changed native default never gets silently overwritten.
  const analysisFormCache=(()=>{
    const prefix="volley:studio-analysis-form:v1:";
    const read=(project,video)=>{
      if(!/^[a-f0-9]{12}$/.test(project||""))return null;
      try{
        const raw=(video?localStorage.getItem(prefix+project+":"+encodeURIComponent(video)):null)||
          localStorage.getItem(prefix+project);
        if(!raw||raw.length>8192)return null;
        const data=JSON.parse(raw);
        if(!data||![1,2,3].includes(data.version)||!data.fields||typeof data.fields!=="object"||(video&&data.video!==video))return null;
        if(data.version!==3){
          const fields={...data.fields};
          delete fields["studio-post-require-pose"];
          const migrated={version:3,video:data.video,fields};
          localStorage.setItem(prefix+project,JSON.stringify(migrated));
          if(migrated.video)localStorage.setItem(prefix+project+":"+encodeURIComponent(migrated.video),JSON.stringify(migrated));
          return migrated;
        }
        if(data.video&&!localStorage.getItem(prefix+project+":"+encodeURIComponent(data.video)))
          localStorage.setItem(prefix+project+":"+encodeURIComponent(data.video),JSON.stringify(data));
        return data;
      }catch{return null;}
    };
    const write=(project,video,fields)=>{
      if(!/^[a-f0-9]{12}$/.test(project||""))return;
      try{
        const snapshot=JSON.stringify({version:3,video,fields});
        if(video)localStorage.setItem(prefix+project+":"+encodeURIComponent(video),snapshot);
        localStorage.setItem(prefix+project,snapshot);
      }catch{}
    };
    return {read,write};
  })();
  const uiText=value=>window.VolleyballUi?.translate?.(value)??String(value);
  const make=(tag,klass,text)=>{
    const node=document.createElement(tag);
    if(klass)node.className=klass;
    if(text!==undefined)node.textContent=String(text);
    return node;
  };
  const clear=node=>{while(node.firstChild)node.firstChild.remove();};
  const api=async(path,opts={})=>{
    if(!opts.method&&path.startsWith("/api/studio/pipeline/status?")&&window.VolleyballStudioActivity.statusJson)
      return window.VolleyballStudioActivity.statusJson(path);
    const res=await window.VolleyballStudioActivity.fetch(path,{cache:"no-store",credentials:"same-origin",...opts});
    const data=await res.json().catch(()=>({}));
    if(!res.ok){
      const msg=typeof data.message==="string"?data.message:
        typeof data.error==="string"?data.error:"HTTP "+res.status;
      throw Error(msg);
    }
    return data;
  };
  const get=(path,params)=>api(path+"?"+new URLSearchParams(params));
  const post=(path,body)=>api(path,{method:"POST",headers:{"Content-Type":"application/json"},
    body:JSON.stringify(body)});
  const requestId=()=>{
    const id=window.crypto?.randomUUID?.().replace(/-/g,"");
    if(!/^[a-f0-9]{32}$/.test(id||""))
      throw Error("Для безопасного запуска нужен криптографический идентификатор запроса");
    return id;
  };
  // A lost POST response is ambiguous: the Rust pipeline may already be
  // queued. Check the durable server status before reporting an error.
  const startWithRecovery=async(payload,allVideos=false)=>{
    const endpoint=allVideos?"/api/studio/pipeline/start-project":"/api/studio/pipeline/start";
    try{return await post(endpoint,payload);}
    catch(error){
      if(!/failed to fetch|networkerror|network request failed|load failed/i.test(
        String(error?.message||error)))throw error;
      saveMessage("Связь прервана. Проверяем, был ли запуск принят сервером…");
      for(let attempt=0;attempt<5;attempt++){
        try{
          const status=await get("/api/studio/pipeline/status",{
            project_id:payload.project_id
          });
          if(status.schema==="volley-studio-pipeline/1"&&
              status.project_id===payload.project_id&&
              status.client_request_id===payload.client_request_id&&
              (allVideos?status.queue_start_video===payload.video:status.video===payload.video)&&status.mode===payload.mode&&
              /^[a-f0-9]{32}$/.test(String(status.id||""))){
            return {schema:status.schema,id:status.id,status:status.status,queue_id:status.queue_id,recovered:true};
          }
        }catch{/* WSL port forwarding may briefly disconnect. */}
        if(attempt<4)await new Promise(resolve=>setTimeout(resolve,500));
      }
      // Same client token: the Rust endpoint is idempotent even if the
      // original POST was accepted but its response disappeared.
      try{return await post(endpoint,payload);}
      catch{
        throw Error("Связь с сервером потеряна. Запуск мог продолжиться. "+
          "Обновите страницу, чтобы восстановить задачу, прежде чем запускать её снова.");
      }
    }
  };
  const announce=(text,error=false)=>{
    const banner=$("studio-banner");
    banner.textContent=String(text);
    banner.className=error?"banner error":"banner ok";
  };
  const failure=e=>announce(e instanceof Error?e.message:String(e),true);
  const stopPipelinePolling=()=>{
    if(state.pipelineTimer!==null)clearInterval(state.pipelineTimer);
    state.pipelineTimer=null;
  };
  // Keep every media element scoped to its visible workspace. Hidden views
  // stay mounted for fast navigation but must never keep playing.
  const views={
    preview:ui.preview,montage:ui.montage,quick:ui.quick,
    analysis:ui.analysis,players:ui.players,report:ui.report
  };
  const mediaIsActive=(media,activeTab)=>{
    if(document.hidden||!activeTab)return false;
    const library=document.getElementById("studio-video-library-player");
    return !!(views[activeTab]?.contains(media)||(library?.open&&library.contains(media)));
  };
  const pauseInactiveMedia=(activeTab)=>{
    for(const media of document.querySelectorAll("video, audio")){
      if(!media.paused&&(!mediaIsActive(media,activeTab)))media.pause();
    }
  };
  const renderTab=next=>{
    for(const [name,view] of Object.entries(views))view.classList.toggle("hidden",name!==next);
    for(const nav of document.querySelectorAll("[data-studio-tab]")){
      const active=nav.dataset.studioTab===next;
      nav.classList.toggle("active",active);
      if(active)nav.setAttribute("aria-current","page");
      else nav.removeAttribute("aria-current");
    }
  };
  const switchTab=(requested)=>{
    const previous=state.tab;
    const next=runtime.navigate(requested);
    if(previous!==next)runtime.beginLoad(previous);
    state.tab=next;
    renderTab(next);
    pauseInactiveMedia(next);
    window.dispatchEvent(new CustomEvent("volley:tab-change",{detail:{tab:next}}));
    if(next==="analysis"&&state.formProject!==projectId())loadVideos().catch(failure);
    if(next==="players"&&!state.playersLoaded)loadPlayers().catch(failure);
  };
  // Browser backgrounding and navigation never preserve active playback.
  // A capture listener also guards delayed play() calls from hidden panels.
  document.addEventListener("visibilitychange",()=>{
    if(document.hidden)pauseInactiveMedia(null);
  });
  window.addEventListener("pagehide",()=>pauseInactiveMedia(null));
  document.addEventListener("play",event=>{
    const media=event.target;
    if(media?.tagName!=="VIDEO"&&media?.tagName!=="AUDIO")return;
    if(!mediaIsActive(media,state.tab))media.pause();
  },true);
  const projectId=()=>ui.project.value;
  const inputValue=(id)=>{
    const input=$(id),raw=input.value.trim(),value=Number(raw);
    const low=Number(input.min),high=Number(input.max);
    if(!raw||!Number.isFinite(value)||value<low||value>high||
        (input.step==="1"&&!Number.isSafeInteger(value))||!input.checkValidity()){
      throw Error(input.labels?.[0]?.textContent?.trim()+": недопустимое значение");
    }
    return value;
  };
  const refreshPersonSamplingRate=()=>{
    const step=Number($("studio-gpu-person-stride").value);
    const rate=$("studio-gpu-person-rate");
    if(!Number.isSafeInteger(step)||step<1||step>30){
      rate.textContent="Видео: 30 кадров в секунду (30 FPS). Укажите шаг от 1 до 30.";
      return;
    }
    const frequency=30/step;
    const count=frequency.toLocaleString("ru-RU",{maximumFractionDigits:2});
    const form=Number.isInteger(frequency)&&frequency%100>=11&&frequency%100<=14?"раз":
      Number.isInteger(frequency)&&frequency%10===1?"раз":
      Number.isInteger(frequency)&&frequency%10>=2&&frequency%10<=4?"раза":
      Number.isInteger(frequency)?"раз":"раза";
    rate.textContent="Видео: 30 кадров в секунду (30 FPS). Каждый "+step+
      "-й кадр → "+count+" "+form+"/с.";
  };
  const gpuProfile=()=>({
      stride:9,
      person_detector:$("studio-gpu-person-detector").value,
      parallel_rally_poses:true,
      gpu_memory_limit_mb:inputValue("studio-gpu-memory"),
      cpu_threads:inputValue("studio-gpu-threads"),
      pose_enabled:$("studio-gpu-pose-enabled").value==="1",
      pose_mode:"photo",
      pose_stride:inputValue("studio-gpu-person-stride"),
      touch_pose_stride:1,
      background_pose_stride:inputValue("studio-gpu-background-pose-stride"),
      primary_rallies:{
        min_trajectory_seconds:inputValue("studio-gpu-rally-min-seconds"),
        merge_gap_seconds:inputValue("studio-gpu-rally-merge-seconds"),
        stationary_ball_ms:inputValue("studio-gpu-rally-stationary-ms"),
        padding_before_ms:inputValue("studio-gpu-rally-padding-before-ms"),
        padding_after_ms:inputValue("studio-gpu-rally-padding-after-ms")
      }
  });
  // Mirrors volley-core's validated native defaults (no JS-only processing).
  const postProfile=()=>({
    ball_stabilizer:{
      max_gap_frames:inputValue("studio-post-ball-stabilizer-gap"),
      max_step_fraction:inputValue("studio-post-ball-stabilizer-step")
    },
    interpolate_players:$("studio-gpu-interpolate-players").checked,
    interpolate_pose:$("studio-gpu-interpolate-pose").checked,
    pose_classification:true,
    auto_assign_threshold_percent:inputValue("studio-post-auto-assign-threshold"),
    reid_device:$("studio-post-reid-device").value,
    reid_buffer_mib:inputValue("studio-post-reid-buffer"),
    tracking:{
      min_player_score:inputValue("studio-post-player-score"),
      nms_iou:inputValue("studio-post-nms"),
      max_gap_frames:inputValue("studio-post-max-gap"),
      lost_low_confidence_max_gap_frames:inputValue("studio-post-lost-low-gap"),
      lost_low_confidence_min_iou:inputValue("studio-post-lost-low-iou"),
      min_track_observations:inputValue("studio-post-min-track-frames"),
      min_assignment_score:inputValue("studio-post-assignment"),
      ambiguity_margin:inputValue("studio-post-margin")
    },
    touches:{
      algorithm:"ball_trajectory",
      threshold:inputValue("studio-post-touch-threshold"),
      min_ball_score:inputValue("studio-post-ball-score"),
      smooth:inputValue("studio-post-smooth"),
      min_gap:inputValue("studio-post-touch-gap"),
      max_reach_ratio:inputValue("studio-post-reach"),
      min_interval_sec:inputValue("studio-post-interval"),
      require_pose:false,
      pose_min_confidence:inputValue("studio-post-pose-confidence"),
      pose_max_distance:inputValue("studio-post-pose-distance"),
      occluded_min_turn_deg:inputValue("studio-post-occluded-turn")
    },
    rallies:{
      min_ball_score:inputValue("studio-post-ball-score"),
      max_ball_gap_frames:inputValue("studio-post-ball-gap"),
      max_idle_frames:inputValue("studio-post-idle"),
      stationary_px_per_frame:inputValue("studio-post-stationary"),
      min_rally_frames:inputValue("studio-post-rally-min"),
      min_ball_samples:inputValue("studio-post-samples"),
      min_ball_coverage:inputValue("studio-post-coverage"),
      min_touch_candidates:inputValue("studio-post-min-touches"),
      max_without_touch_frames:inputValue("studio-post-no-touch"),
      suggested_context_frames:inputValue("studio-post-context")
    }
  });
  const allProfileFields=()=>[...ui.analysis.querySelectorAll("input[data-default],select[data-default]")];
  const fieldValue=input=>input.type==="checkbox"?(input.checked?"1":"0"):input.value;
  const applyFieldValue=(input,value)=>{
    if(input.id==="studio-gpu-touch-pose-stride")input.value="1";
    else if(input.type==="checkbox")input.checked=value==="1";
    else input.value=value;
  };
  const saveAnalysisSettings=()=>{
    const fields={};
    for(const input of allProfileFields()){
      if(fieldValue(input)!==input.dataset.default)
        fields[input.id]=[input.dataset.default,fieldValue(input)];
    }
    analysisFormCache.write(projectId(),ui.video.value,fields);
  };
  const restoreAnalysisSettings=(project,video)=>{
    const saved=analysisFormCache.read(project,video);
    for(const input of allProfileFields()){
      applyFieldValue(input,input.dataset.default);
      const row=saved?.fields?.[input.id];
      if(Array.isArray(row)&&row.length===2&&
          (row[0]===input.dataset.default||
           (input.id==="studio-gpu-threads"&&row[0]==="8"&&input.dataset.default==="0")||
           (input.id==="studio-post-ball-stabilizer-gap"&&row[0]==="15"&&input.dataset.default==="10")||
           (input.id==="studio-post-max-gap"&&row[0]==="90"&&input.dataset.default==="120"))&&typeof row[1]==="string"&&
          row[1].length<=64){
        applyFieldValue(input,row[1]);
        if(!input.checkValidity())applyFieldValue(input,input.dataset.default);
      }
    }
    return typeof saved?.video==="string"?saved.video:"";
  };
  const selectedGpuSource=()=>{
    const grouped=window.VolleyballStudioSelectedFusion?.(ui.video.value);
    if(grouped)return grouped;
    const raw=$("studio-inference")?.value;
    if(!raw)return "";
    try{
      const tuple=JSON.parse(raw);
      return Array.isArray(tuple)&&tuple.length===3&&tuple[0]===ui.video.value&&
        tuple[1]==="fusion"&&/^[a-f0-9]{32}$/.test(tuple[2])?tuple[2]:"";
    }catch{return "";}
  };
  const updateProfile=()=>{
    refreshPersonSamplingRate();
    let gpuValid=true,postValid=true,invalid="";
    try{gpuProfile();}catch(e){gpuValid=false;invalid=String(e.message||e);}
    try{postProfile();}catch(e){postValid=false;invalid=String(e.message||e);}
    const valid=gpuValid&&postValid;
    if(!valid)ui.profileDelta.textContent=invalid;
    if(valid){
      const changed=allProfileFields().filter(item=>fieldValue(item)!==item.dataset.default);
      ui.profileDelta.textContent=changed.length?
        "Изменено параметров: "+changed.length+
        ". Изменения детекции, стабилизации рамок и поз требуют 1 фазы; остальные — 2 фазы.":
        "Эталонный профиль активен. Совпадающие готовые версии используются повторно.";
    }
    const running=Boolean(state.pipelineId);
    ui.start.textContent=running?
      (state.stopRequested?"Остановка анализа…":"■ Остановить анализ"):
      Array.from(ui.video.options||[]).filter(option=>option.value).length>1?"▶ Полный анализ проекта":"▶ Полный анализ";
    ui.start.classList.toggle("is-stop",running);
    ui.start.disabled=state.starting||(running?state.stopRequested:
      (!valid||!projectId()||!ui.video.value));
    const blocked=running||state.starting||!projectId()||!ui.video.value;
    // Primary analysis starts above the history panel. Show live progress on
    // that very button so large FFmpeg preparations do not look like a no-op.
    const live=state.latestPipeline;
    const primaryRunning=running&&state.pipelineProject===projectId()&&
      live?.id===state.pipelineId&&live.mode==="gpu"&&
      ["queued","running","cancelling"].includes(live.status);
    if(state.starting&&!running){
      ui.gpuOnly.textContent="… Создание задачи";
    }else if(primaryRunning){
      const total=Number(live.progress_percent);
      const measured=Number.isFinite(total)?Math.max(0,Math.min(100,total)):null;
      const preparing=live.stage==="Подготовка исходного видео";
      const phase=preparing?"Подготовка":
        /V[Bb]allNet/.test(live.stage||"")?"Мяч":
        /RF-DETR|RTMPose|RTMDet/.test(live.stage||"")?"Игроки":"1 фаза";
      const shown=measured===null?"…":
        (preparing?Math.min(100,measured/8*100):measured).toFixed(1)+"%";
      ui.gpuOnly.textContent="◌ "+phase+" · "+shown;
      ui.gpuOnly.title=String(live.stage||"Выполняется")+
        (measured===null?"":" · "+measured.toFixed(1)+"% всего");
    }else{
      ui.gpuOnly.textContent="▶ Начать анализ";
      ui.gpuOnly.title="Запустить 1 фазу: детекция, рамки и позы";
    }
    ui.gpuOnly.disabled=blocked||!valid;
    ui.postOnly.disabled=blocked||!postValid||!selectedGpuSource();
    for(const [id,button] of [["analysis-flow-gpu-start",ui.gpuOnly],
      ["analysis-flow-cpu-start",ui.postOnly],["analysis-flow-full-start",ui.start]]){
      const node=$(id);
      node.disabled=button.disabled;
      if(id==="analysis-flow-full-start"){
        node.textContent=ui.start.textContent;
        node.classList.toggle("is-stop",running);
      }
    }
    ui.postOnly.title=selectedGpuSource()?
      "Создать новый CPU-вариант выбранного GPU-анализа без повторного GPU":
      "Сначала выберите объединённый GPU-анализ в шапке";
  };
  const saveMessage=(message,error=false)=>{
    ui.note.textContent=message;
    ui.note.classList.toggle("analysis-error",error);
  };
  const resetLog=()=>{
    state.logKey="";state.logOffset=0;state.logLastCall="";state.logPending=null;
    ui.logCount.textContent="0 записей";
    ui.logCurrent.textContent="Ожидание запуска";
    ui.logOutput.textContent="Пока нет записей.";
  };
  const formatLogRow=entry=>{
    const date=new Date(Number(entry.timestamp_ms));
    const time=Number.isFinite(date.getTime())?date.toLocaleTimeString("ru-RU",{hour12:false}):"--:--:--";
    const label=String(entry.level||"info").toUpperCase();
    const stage=pipelineNames.get(pipelineId(String(entry.stage||"")))||
      String(entry.stage||"Обработка");
    const message=String(entry.message||"");
    const heading="["+time+"] "+label+" ["+stage+"] "+message;
    const call=entry.call;
    if(!call||typeof call!=="object")return heading;
    if(call.type==="process"){
      const argv=Array.isArray(call.argv)?call.argv.map(String):[];
      return heading+"\n  EXEC: "+String(call.name||argv[0]||"process")+
        "\n  argv: "+JSON.stringify(argv,null,2);
    }
    return heading+"\n  RUST: "+String(call.name||"unknown")+
      "\n  args: "+JSON.stringify(call.arguments??{},null,2);
  };
  const loadLog=async(status)=>{
    const project=String(status.project_id||""),id=String(status.id||"");
    if(!project||!id||project!==projectId())return;
    if(state.logBusy){state.logPending=status;return;}
    const key=project+":"+id;
    if(state.logKey!==key){
      state.logKey=key;state.logOffset=0;state.logLastCall="";
      ui.logCount.textContent="0 записей";
      ui.logOutput.textContent="Журнал загружается…";
    }
    const after=state.logOffset;
    let more=false;
    state.logBusy=true;
    try{
      const data=await get("/api/studio/pipeline/log",{project_id:project,id,after});
      if(state.logKey!==key||projectId()!==project)return;
      if(data.schema!=="volley-studio-pipeline-log/1"||data.id!==id||
        data.project_id!==project||!Array.isArray(data.entries)||
        !Number.isSafeInteger(data.next_offset)||data.next_offset<after)
        throw Error("Некорректный ответ журнала");
      const atBottom=ui.logOutput.scrollTop+ui.logOutput.clientHeight>=
        ui.logOutput.scrollHeight-55;
      const additions=[];
      for(const entry of data.entries){
        additions.push(formatLogRow(entry));
        if(entry.call&&typeof entry.call==="object")
          state.logLastCall=entry.call.type==="process"?
            "FFmpeg (внешний процесс)":"Rust: "+String(entry.call.name||"unknown");
      }
      if(additions.length){
        if(after===0)ui.logOutput.textContent="";
        ui.logOutput.textContent+=(ui.logOutput.textContent?"\n\n":"")+additions.join("\n\n");
        if(atBottom)ui.logOutput.scrollTop=ui.logOutput.scrollHeight;
      }else if(after===0){
        ui.logOutput.textContent="Ожидание первых событий сервера…";
      }
      state.logOffset=data.next_offset;
      more=data.has_more===true&&data.entries.length>0;
      ui.logCount.textContent=state.logOffset+" записей"+(data.has_more?" · загрузка…":"");
      ui.logCurrent.textContent="Стадия: "+(concurrentStageLabel(status)||String(status.stage||"—"))+
        " · "+(state.logLastCall||"ожидание вызова");
    }catch(error){
      if(state.logKey===key){
        ui.logCurrent.textContent="Журнал: "+String(error.message||error);
      }
    }finally{state.logBusy=false;}
    const pending=state.logPending;state.logPending=null;
    if(pending&&pending.project_id===projectId())await loadLog(pending);
    else if(more&&state.logKey===key)await loadLog(status);
  };

  const pipelineStages=[
    ["video","Подготовка видео","input",1],
    ["ball","Детекция мяча","gpu",1],
    ["ball_stabilizer","ball_stabilizer","cpu",1],
    ["serve_detector","Подача","cpu",1,"rallies"],
    ["touch_detector","Touch Detector","cpu",1,"rallies"],
    ["net_detector","Касание сетки","cpu",1,"rallies"],
    ["sand_detector","Касание песка","cpu",1,"rallies"],
    ["under_net_detector","Под сеткой","cpu",1,"rallies"],
    ["ball_hold_detector","Удержание","cpu",1,"rallies"],
    ["rallies","Границы розыгрыша","cpu",1],
    ["players","Поиск игроков","gpu",1],
    ["boxes","Стабилизация рамок","cpu",1],
    ["pose","Позы по стабилизированным рамкам","gpu",1],
    ["tracking","Трекинг ID","cpu",2],
    ["touches","Touch Attribution","cpu",2],
    ["rally_score","Rally Score","cpu",2],
    ["publish","Публикация розыгрышей","output",2],
    ["identity","Привязка игроков","mixed",2],
    ["spatial_reconstruction","Пространственная реконструкция","cpu",2]
  ];
  const pipelineNames=new Map(pipelineStages.map(item=>[item[0],item[1]]));
  pipelineNames.set("fusion","Данные GPU");
  pipelineNames.set("cache","Кэш GPU");
  pipelineNames.set("material","Результат");
  const pipelineModelMeta=(id,run)=>{
    const legacy=run?.player_tracking_stats?.association==="autonomous_bytetrack"||(run?.status==="complete"&&!run?.player_tracking_stats?.association);
    const known={
      ball:["VballNetV4c","model"],
      ball_stabilizer:["Ball Stabilizer","algorithm"],
      players:[(run?run.profile?.gpu?.person_detector:$("studio-gpu-person-detector")?.value)==="rfdetr-large"?"RF-DETR Large":"RF-DETR Medium","model"],
      pose:["RTMPose-M Body7","model"],
      boxes:[legacy?"ByteTrack · BBox":"Rally Roster","algorithm"],
      tracking:[legacy?"ByteTrack · Track ID":"Track ID · Finalize","algorithm"],
      touch_detector:["Touch Detector","algorithm"],
      serve_detector:["Подача","algorithm"],
      net_detector:["Касание сетки","algorithm"],
      sand_detector:["Касание песка","algorithm"],
      under_net_detector:["Под сеткой","algorithm"],
      ball_hold_detector:["Удержание","algorithm"],
      rallies:["Rally Detector","algorithm"],
      touches:["Touch Attribution","algorithm"],
      rally_score:["Rally Score","algorithm"],
      spatial_reconstruction:["Spatial Reconstruction","algorithm"],
    identity:["ReID","mixed"]
    };
    return known[id]||null;
  };
  const pipelineGlyphs={
    video:[["rect",{x:2,y:5,width:14,height:14,rx:3}],["path",{d:"m16 10 6-4v12l-6-4"}]],
    ball_stabilizer:[["path",{d:"M2 18l5-5 4 2 5-9 6 4"}],["circle",{cx:7,cy:13,r:2}]],
    ball:[["path",{d:"M4 20C10 12 18 9 25 9",opacity:.9,"stroke-width":1.8}],["path",{d:"M2 23C9 15 17 12 25 12",opacity:.6,"stroke-width":1.4}],["path",{d:"M10 23C15 18 20 15 26 15",opacity:.35,"stroke-width":1.1}],["circle",{cx:36,cy:12,r:10}],["path",{d:"M2.8 7.4c5.2-1 10.7 2.8 11 7.5m5.4-11.1C14 8 12 15 14.6 21.6M4.1 18.2c4.1-4.4 9.2-5.5 17.4-4.5",transform:"translate(24 0)"}]],
    serve_detector:[["circle",{cx:5,cy:16,r:3}],["path",{d:"M4 10Q11 1 21 9m-6 0h6V3M2 22h9"}]],
    net_detector:[["circle",{cx:7,cy:6,r:3}],["path",{d:"M2 10h20M3 10v12m18-12v12M3 18h18M3 14h18M9 10v8m6-8v8"}]],
    sand_detector:[["circle",{cx:12,cy:14,r:3}],["path",{d:"M2 20h20M3 3l6 7m6 1 5-4M7 16l-3-1m13 1 3-1"}]],
    under_net_detector:[["circle",{cx:12,cy:18,r:3}],["path",{d:"M2 4h20M4 4v8h16V4M4 8h16M9 4v8m6-8v8M2 18h5m10 0h5l-3-3"}]],
    ball_hold_detector:[["circle",{cx:12,cy:8,r:3}],["path",{d:"M3 12v5l5 5h9l5-6M3 15l5 3h7M6 4v6m12-6v6"}]],
    rallies:[["path",{d:"m12 2 10 6-10 6L2 8l10-6Zm-10 11 10 6 10-6M2 18l10 6 10-6"}]],
    players:[["circle",{cx:9,cy:7,r:3}],["path",{d:"M2 21v-2a7 7 0 0 1 14 0v2M17 4a4 4 0 0 1 0 7m4 10v-2a6 6 0 0 0-4-5.7"}]],
    pose:[["circle",{cx:12,cy:3,r:2}],["path",{d:"M12 5v7m0 0-7 9m7-9 7 9M5 8l7 4 7-4M5 8l-2 6m16-6 2 6"}]],
    boxes:[["rect",{x:3,y:3,width:18,height:18,rx:2}],["path",{d:"M7 7h10v10H7z"}]],
    tracking:[["rect",{x:2,y:3,width:20,height:18,rx:3}],["circle",{cx:8,cy:9,r:2}],["path",{d:"M4 17c1-3 7-3 8 0m4-9h4m-4 5h4m-4 5h3"}]],
    touches:[["path",{d:"M8 22V11a2 2 0 0 1 4 0V5a2 2 0 0 1 4 0v6a2 2 0 0 1 4 0v5a7 7 0 0 1-7 7h-2a8 8 0 0 1-6-3l-3-4a2 2 0 0 1 3-3l3 3"}]],
    rally_score:[["rect",{x:3,y:3,width:18,height:18,rx:3}],["path",{d:"M7 12l3 3 7-7"}]],
    publish:[["path",{d:"M10 4H5a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-5"}],["path",{d:"m10 11 5 3-5 3z"}],["path",{d:"M14 9l7-7m-6 0h6v6"}]],
    spatial_reconstruction:[["path",{d:"M3 8l9-5 9 5v9l-9 5-9-5zM3 8l9 5 9-5M12 13v9"}]],
    identity:[["path",{d:"M10 13a5 5 0 0 0 7 .5l3-3a5 5 0 0 0-7-7l-2 2m3 5a5 5 0 0 0-7-.5l-3 3a5 5 0 0 0 7 7l2-2"}]],
  };
  pipelineGlyphs.touch_detector=[["path",{d:"M3 19C10 8 21 3 32 6",opacity:.75,"data-part":"trajectory"}],["path",{d:"M17 16l-2-2a1.5 1.5 0 0 0-2 2l4 5 2 2h7c3-2 4-5 4-8v-3a1.5 1.5 0 0 0-3 0v3-5a1.5 1.5 0 0 0-3 0v5-6a1.5 1.5 0 0 0-3 0v6-4a1.5 1.5 0 0 0-3 0v7l-1-2Z","data-part":"palm"}],["circle",{cx:40,cy:7,r:6}],["path",{d:"M36 3c3 0 5 2 5 5m3-5c-3 2-4 5-3 9m-6-2c2-3 6-4 10-2","data-part":"ball-seams"}],["path",{d:"m33 13 1-2m0 5 3-1","stroke-width":1.3}]];
  const pipelineIcon=id=>{
    const svg=document.createElementNS("http://www.w3.org/2000/svg","svg");
    svg.setAttribute("class","analysis-flow-node-icon");
    svg.setAttribute("viewBox",(id==="ball"||id==="touch_detector")?"0 0 48 24":"0 0 24 24");
    svg.setAttribute("fill","none");
    svg.setAttribute("stroke","currentColor");
    svg.setAttribute("stroke-width","1.7");
    svg.setAttribute("stroke-linecap","round");
    svg.setAttribute("stroke-linejoin","round");
    svg.setAttribute("aria-hidden","true");
    for(const [tag,attributes] of pipelineGlyphs[id]||[]){
      const part=document.createElementNS("http://www.w3.org/2000/svg",tag);
      for(const [key,value] of Object.entries(attributes))part.setAttribute(key,String(value));
      svg.append(part);
    }
    return svg;
  };
  const pipelineId=entry=>window.VolleyStudioChain.call(6,{kind:"id",entry});
  const combineRallyStages=stages=>window.VolleyStudioChain.call(6,{kind:"combine",stages});
  const pipelineLabel=entry=>window.VolleyballUi.translate(pipelineNames.get(pipelineId(entry))||String(entry?.name||"Стадия"));
  const playerTrackingSummary=(run,id)=>{
    const stats=run?.player_tracking_stats;
    const engine=stats?.association==="direct_rally_roster_v1"?"Rally Roster":"ByteTrack";
    const fmt=n=>n.toLocaleString("ru-RU");
    if(id==="boxes"){
      const total=stats?.total_track_ids;
      if(!Number.isSafeInteger(total)||total<0)return null;
      return {text:fmt(total)+" Track ID",title:engine+" создал "+fmt(total)+" предварительных Track ID до фильтрации."};
    }
    if(id==="tracking"){
      const total=stats?.total_track_ids,short=stats?.short_track_ids,final=stats?.track_ids;
      if(![total,short,final].every(n=>Number.isSafeInteger(n)&&n>=0)||
        total<final||total<short)return null;
      return {
        text:fmt(final)+" ID после "+engine,
        title:engine+" создал "+fmt(total)+" Track ID, отбросил "+
          fmt(short)+" коротких ID; осталось "+fmt(final)+
          " ID. Это треки, а не подтверждённые личности игроков."
      };
    }
    return null;
  };
  const rallyBlockStages=["boxes","touch_detector","pose"];
  const touchStageDuration=(entry,now)=>window.VolleyStudioChain.call(6,{kind:"touch_duration",entry,now});
  const rallyStageEntry=(id,entry,run)=>window.VolleyStudioChain.call(6,{kind:"entry",id,entry,blocks:run?.rally_stage_progress,now:Date.now()});
  const rallyStageState=(id,entry,run)=>window.VolleyStudioChain.call(6,{kind:"state",id,entry,blocks:run?.rally_stage_progress});
  const rallyStageHistory=(stages,run)=>window.VolleyStudioChain.call(6,{kind:"history",stages,blocks:run?.rally_stage_progress,now:Date.now()});
  const stageResultText=(id,entry,run,now,done,running)=>{
    if(done&&!running){
      if(id==="video")return "Видео подготовлено";
      if(["serve_detector","net_detector","sand_detector","under_net_detector","ball_hold_detector"].includes(id)){
        const counts=run?.rally_event_counts??run?.gpu_rally_mask?.rally_events?.counts;
        const count=counts?.[id];
        if(count===null)return "Нет калибровки";
        if(Number.isSafeInteger(count))return ({serve_detector:"Подач",under_net_detector:"Проходов",ball_hold_detector:"Удержаний"}[id]??"Касаний")+" · "+count.toLocaleString("ru-RU");
        return "—";
      }
      if(id==="tracking")return playerTrackingSummary(run,id)?.text||"Завершено";
      if(id==="publish"){
        const count=run?.rallies_published;
        if(!Number.isSafeInteger(count)||count<0)return "Опубликовано";
        const single=count%10===1&&count%100!==11;
        const few=count%10>=2&&count%10<=4&&(count%100<12||count%100>14);
        return count.toLocaleString("ru-RU")+(single?" розыгрыш опубликован":few?" розыгрыша опубликовано":" розыгрышей опубликовано");
      }
    }
    if(id==="identity"){
      const progress=entry?.reid_progress;
      if(progress?.stage==="failed")return "Ошибка автопривязки";
      if(done||progress?.stage==="complete"){
        const count=run?.automatic_identity?.automatic_count??run?.automatic_identity_count;
        return Number.isSafeInteger(count)?count.toLocaleString("ru-RU")+" ID привязано":"Завершено";
      }
      if(!running)return "—";
      const names={prepare:"Подготовка ReID",track_crops:"Кадры партии Track ID",compare_tracks:"Признаки Track ID",
        compare_photos:"Признаки фотографий",prepare_samples:"Подготовка дополнительных кадров",
        sample_crops:"Дополнительные кадры",sample_features:"Признаки дополнительных кадров",
        cache_features:"Сохранение признаков",verify_matches:"Проверка совпадений",save_matches:"Сохранение привязок"};
      const name=names[progress?.stage]||"Подготовка ReID";
      const {completed,total}=progress||{};
      const count=Number.isSafeInteger(completed)&&Number.isSafeInteger(total)&&total>0?
        " · "+completed.toLocaleString("ru-RU")+" / "+total.toLocaleString("ru-RU"):"";
      return name+count;
    }
    if(id==="rally_score"){
      const count=run?.project_queue?.rally_score_count??run?.rally_score_count;
      if(!Number.isSafeInteger(count)||count<0)return "—";
      const noun=count%10===1&&count%100!==11?"очко":
        count%10>=2&&count%10<=4&&(count%100<12||count%100>14)?"очка":"очков";
      return count.toLocaleString("ru-RU")+" "+noun;
    }
    if(id==="touch_detector"){
      const count=run?.project_queue?.touch_detector_count??run?.touch_detector_count;
      if(!Number.isSafeInteger(count)||count<0)return "—";
      const noun=count%10===1&&count%100!==11?"касание":
        count%10>=2&&count%10<=4&&(count%100<12||count%100>14)?"касания":"касаний";
      return count.toLocaleString("ru-RU")+" "+noun;
    }
    if(id==="touches"){
      const count=run?.project_queue?.touch_attribution_count??run?.touch_attribution_count;
      const total=run?.project_queue?.touch_detector_count??run?.touch_detector_count;
      const source=run?.project_queue??run;
      const assigned=source?.servers_assigned,serves=source?.serves_total;
      const parts=[];
      if(Number.isSafeInteger(count)&&count>=0&&Number.isSafeInteger(total)&&total>=0)
        parts.push(count.toLocaleString("ru-RU")+"/"+total.toLocaleString("ru-RU")+" типов касаний определено");
      if(Number.isSafeInteger(assigned)&&assigned>=0&&Number.isSafeInteger(serves)&&serves>=assigned)
        parts.push("Подающие "+assigned.toLocaleString("ru-RU")+"/"+serves.toLocaleString("ru-RU"));
      return parts.join(" · ")||"—";
    }
    if(entry?.rallies_total&&rallyBlockStages.includes(id)){
      const fmt=value=>Number.isSafeInteger(value)?value.toLocaleString("ru-RU"):"—";
      const count=id==="pose"?fmt(entry.sampled_frames)+" кадров":fmt(entry.tracks)+" Track ID";
      return count+" · "+fmt(entry.rallies_completed)+"/"+fmt(entry.rallies_total)+" розыгр."+
        (entry.state==="waiting"?" · Ожидание":"");
    }
    if(id==="boxes"&&done&&!running){
      const summary=playerTrackingSummary(run,id);
      if(summary)return summary.text;
    }
    if(id==="pose"&&!entry&&!running&&done){
      const {processed,total}=run?.pose_frame_progress||{};
      if(Number.isSafeInteger(processed)&&processed>=0&&Number.isSafeInteger(total)&&total>0&&processed===total)
        return processed.toLocaleString("ru-RU")+" / "+total.toLocaleString("ru-RU")+" кадров";
    }
    if(id==="pose"&&!entry&&(run?.gpu_jobs?.pose||run?.primary_tracking?.pose_ready||running)){
      const shared=run?.shared_pose;
      const player=run?.stages?.find(stage=>stage.id==="players");
      const joint=shared?.source_stage_id==="players"||/RF-DETR.*RTMPose/.test(String(player?.name||""));
      if(!joint)return running?"Выполняется":"Позы сохранены";
      const scoped=Number.isSafeInteger(shared?.eligible_pose_frames);
      const count=scoped?shared.eligible_pose_frames:shared?.sampled_frames,poses=shared?.player_poses;
      if(Number.isSafeInteger(count)&&count>=0&&Number.isSafeInteger(poses)&&poses>=0)
        return count.toLocaleString("ru-RU")+(scoped?" игровых кадр. · ":" выборок · ")+poses.toLocaleString("ru-RU")+" поз";
      return "С RF-DETR";
    }
    let result="";
    if(id==="ball_stabilizer"&&(entry||done)&&(run?.ball_stabilizer||run?.gpu_rally_mask?.ball_stabilizer||run?.gpu_ball_stabilizer)){
      const primary=run.gpu_rally_mask?.ball_stabilizer??run.gpu_ball_stabilizer;
      const stats=run.ball_stabilizer??primary;
      const continuity=primary?.continuity??stats.continuity;
      const valid=value=>Number.isSafeInteger(value)&&value>=0;
      const restored=continuity?.interpolated_frames;
      const observed=primary?.observed_frames??stats.observed_frames;
      const noun=(count,one,few,many)=>({one,few})[new Intl.PluralRules("ru").select(count)]??many;
      if(valid(restored)){
        const unit=noun(restored,"точка","точки","точек");
        result=(unit==="точка"?"Восстановлена ":"Восстановлено ")+restored.toLocaleString("ru-RU")+" "+unit;
      }else if(valid(stats.rejected_frames)&&valid(stats.interpolated_frames)){
        result="−"+stats.rejected_frames+" / +"+stats.interpolated_frames+" точек";
      }else if(valid(observed)){
        result=observed.toLocaleString("ru-RU")+" "+noun(observed,"кадр","кадра","кадров")+" с мячом";
      }
      const gaps=continuity?.internal_gap_count;
      if(valid(gaps))result+=(result?" · разрывов: ":"Разрывов: ")+gaps;
    }else if(id==="rallies"&&(entry||done)&&Number.isSafeInteger(run?.gpu_rally_count??run?.gpu_rally_mask?.merged?.length)){
      const count=run.gpu_rally_count??run.gpu_rally_mask.merged.length;
      const noun=count%10===1&&count%100!==11?"розыгрыш":
        count%10>=2&&count%10<=4&&(count%100<12||count%100>14)?"розыгрыша":"розыгрышей";
      result=count.toLocaleString("ru-RU")+" "+noun;
    }else if(entry&&Number.isSafeInteger(entry.frames_processed)&&entry.frames_processed>=0&&
        Number.isSafeInteger(entry.frames_total)&&entry.frames_total>0){
      result=entry.frames_processed.toLocaleString("ru-RU")+" / "+
        entry.frames_total.toLocaleString("ru-RU")+" кадров";
    }else if(done)return "—";
    else if(running)result="Выполняется";
    if(!result)return "—";
    return result;
  };
  const stageProgressPercent=(entry,running,done)=>window.VolleyStudioChain.call(6,{kind:"percent",entry,running:!!running,done:!!done});
  const pipelineEdges=[
    ["video","ball"],
    ["ball","ball_stabilizer"],
    ["video","players"],
    ["rallies","players"],
    ["video","pose","pose"],
    ["boxes","pose","pose"],
    ["ball","boxes"],
    ["players","boxes"],
    ["rallies","boxes"],
    ["pose","tracking","pose"],
    ["boxes","tracking","no_pose"],
    ["ball_stabilizer","rallies"],
    ["ball_stabilizer","serve_detector"],
    ["serve_detector","touch_detector"],
    ["touch_detector","net_detector"],
    ["net_detector","sand_detector"],
    ["sand_detector","under_net_detector"],["under_net_detector","ball_hold_detector"],
    ["under_net_detector","rallies"],["ball_hold_detector","rallies"],["sand_detector","rallies"],
    ["serve_detector","rallies"],
    ["touch_detector","rallies"],
    ["net_detector","rallies"],
    ["ball_stabilizer","touch_detector"],
    ["ball_stabilizer","touches"],
    ["tracking","touches"],
    ["rallies","touches"],
    ["touch_detector","touches"],
    ["pose","touches","pose"],
    ["rallies","rally_score"],
    ["tracking","rally_score"],
    ["touches","rally_score"],
    ["rally_score","publish"],
    ["publish","identity"],
    ["video","identity"],
    ["tracking","identity"],
    ["rallies","identity"],
    ["video","spatial_reconstruction"],
    ["ball_stabilizer","spatial_reconstruction"],
    ["tracking","spatial_reconstruction"],
    ["touches","spatial_reconstruction"],
    ["publish","spatial_reconstruction"],
    ["identity","spatial_reconstruction","sequence"],
  ];
  const graphLinkState=(condition,run)=>window.VolleyStudioChain.call(6,{kind:"link",condition,
    poseReady:!!(run?.gpu_jobs?.pose||run?.primary_tracking?.pose_ready||Number(run?.player_tracking_stats?.refined_poses)>0),
    poseEnabled:run?.profile?.gpu?.pose_enabled,hasRun:!!run});
  const graphSettings={
    video:[".analysis-profile-source","#studio-analysis-editor"],
    ball:["#studio-gpu-stride","#studio-gpu-memory","#studio-gpu-threads"],
    ball_stabilizer:["#studio-post-ball-stabilizer-gap","#studio-post-ball-stabilizer-step"],
    rallies:["#studio-gpu-rally-min-seconds","#studio-gpu-rally-merge-seconds","#studio-gpu-rally-stationary-ms","#studio-gpu-rally-padding-before-ms","#studio-gpu-rally-padding-after-ms","#studio-post-min-touches","#studio-post-no-touch"],
    players:["#studio-gpu-person-detector","#studio-gpu-person-stride","#studio-gpu-touch-pose-stride","#studio-gpu-background-pose-stride"],
    pose:["#studio-gpu-pose-enabled","#studio-gpu-interpolate-pose"],
    boxes:["#studio-gpu-interpolate-players","#studio-post-player-score","#studio-post-max-gap","#studio-post-nms"],
    tracking:["#studio-gpu-interpolate-players","#studio-post-player-score","#studio-post-max-gap",
      "#studio-post-lost-low-gap","#studio-post-lost-low-iou","#studio-post-min-track-frames","#studio-post-nms","#studio-post-assignment","#studio-post-margin"],
    touches:["#studio-post-reach","#studio-post-pose-confidence","#studio-post-pose-distance"],
    identity:["#studio-post-reid-device","#studio-post-reid-buffer","#studio-post-auto-assign-threshold"]
  };
  const graphDescriptions={
    video:"Выбор видео, интервалов анализа и разметки площадки.",
    ball:"VBallNetV4c работает с фиксированным окном из 9 кадров. Детекции мяча поступают в ball_stabilizer.",
    ball_stabilizer:"Отбрасывает ложные точки и интерполирует короткие пропуски. Одна сохранённая траектория используется для поиска розыгрышей, касаний и предпросмотра.",
    serve_detector:"Ищет начало полёта, похожего на подачу через сетку. Без калибровки использует интервалы движения мяча.",
    net_detector:"Проверяет изломы траектории у сетки с учётом разметки площадки. Это предположения о касаниях мяча, а не нарушения игроков.",
    sand_detector:"Среди касаний выделяет контакты с поверхностью площадки и за её пределами. Учитывает отскок, остановку и качение мяча.",
    under_net_detector:"Определяет проход мяча под сеткой.",
    ball_hold_detector:"Определяет удержание мяча после свободного полёта.",
    rallies:"Сопоставляет подачу, касания, сетку и песок. Учитывает потерю мяча, задержку, пролёт под сеткой и паузы между касаниями. По умолчанию нужны три касания, включая подачу. Здесь фиксируются состав и границы розыгрышей. Уточнение касаний и расчёт счёта их не меняют.",
    players:"RF-DETR ищет игроков только внутри найденных игровых интервалов.",
    boxes:"Rally Roster назначает ID непосредственно детекциям RF-DETR внутри розыгрыша, от опорного кадра в обе стороны. При включённой интерполяции восстанавливает пропуски между наблюдениями.",
    pose:"RTMPose-M Body7 измеряет точки тела в исходных кадрах. Рядом с кандидатом касания позы измеряются в каждом кадре окна ±8 кадров. Между измерениями позы одного Track ID интерполируются, если включена интерполяция.",
    tracking:"Публикует готовые Track ID и прикрепляет измеренные позы RTMPose. Повторного сопоставления ID нет.",
    touch_detector:"На всей траектории находит изменения движения, которые не объясняются свободным полётом под действием гравитации. В счётчик входят только касания внутри принятых розыгрышей.",
    touches:"Сохраняет все касания Rally Detector на исходных кадрах. Уточняет тип и привязывает игрока по Track ID. Если тип неизвестен, сохраняет ID. Если игрок не определён, касание остаётся без привязки.",
    rally_score:"После Touch Attribution определяет победителя по сохранённым касаниям, командам и событиям пола. Не публикует промежуточный результат.",
    publish:"Сохраняет готовые границы, касания, команды и результаты розыгрышей без повторного анализа.",
    spatial_reconstruction:"После публикации розыгрышей независимо восстанавливает координаты мяча, игроков и суставов. Сохранённые касания используются только для сравнения и подсветки, без подгонки координат или изменения игрового анализа.",
    identity:"Подготавливает фотографии игроков из исходных кадров и сравнивает признаки внешности с библиотекой после публикации розыгрышей.",
    cache:"Готовый GPU-анализ переиспользуется при совместимых настройках."
  };
  const graphHoverDescriptions={
    video:"Проверяет исходное видео и выбранный интервал.",
    ball:"Находит мяч на кадрах видео.",
    ball_stabilizer:"Убирает ошибочные точки и восстанавливает пропуски траектории мяча.",
    serve_detector:"Ищет предполагаемую подачу по началу полёта мяча.",
    net_detector:"Отмечает вероятные касания мяча о сетку.",
    sand_detector:"Отмечает отскоки и остановки мяча на песке.",
    ball_hold_detector:"Определяет удержание мяча после свободного полёта.",
    under_net_detector:"Определяет проход мяча под сеткой.",
    rallies:"Определяет итоговые границы и сохраняет события каждого розыгрыша.",
    players:"Находит игроков на кадрах розыгрыша.",
    boxes:"Связывает рамки одного игрока и восстанавливает пропуски его движения.",
    touch_detector:"Ищет изменения полёта мяча, не объясняемые гравитацией.",
    pose:"Определяет положение тела игроков.",
    tracking:"Закрепляет устойчивые ID игроков и связывает рамки с позами.",
    touches:"Определяет игрока и тип касания мяча.",
    rally_score:"Определяет команду, получившую очко.",
    publish:"Сохраняет розыгрыши и их события для просмотра.",
    spatial_reconstruction:"Вторая фаза: независимое восстановление пространственных координат и сравнение с касаниями.",
    identity:"Сравнивает фотографии и связывает треки с известными игроками."
  };
  const graphDevices={video:"CPU",ball:"GPU",ball_stabilizer:"CPU",serve_detector:"CPU",net_detector:"CPU",sand_detector:"CPU",under_net_detector:"CPU",ball_hold_detector:"CPU",rallies:"CPU",
    players:"GPU",boxes:"CPU",touch_detector:"CPU",pose:"GPU",tracking:"CPU",
    touches:"CPU",rally_score:"CPU",publish:"CPU",spatial_reconstruction:"CPU",identity:"GPU/CPU"};
  let graphMoved=[],graphFocus=null,graphHintTarget=null,graphSaving=false;
  const graphDialog=$("analysis-flow-dialog");
  const graphHint=document.createElement("div");
  graphHint.className="analysis-flow-stage-hint hidden";
  graphHint.id="analysis-flow-stage-hint";
  graphHint.setAttribute("role","tooltip");
  graphDialog.append(graphHint);
  const hideGraphHint=()=>{
    graphHintTarget=null;
    graphHint.classList.add("hidden");
  };
  const positionGraphHint=()=>{
    if(!graphHintTarget?.isConnected)return hideGraphHint();
    const anchor=graphHintTarget.getBoundingClientRect();
    graphHint.style.left="12px";
    graphHint.style.top="12px";
    graphHint.classList.remove("hidden");
    const bubble=graphHint.getBoundingClientRect();
    const margin=12;
    const x=Math.max(margin,Math.min(anchor.left,window.innerWidth-bubble.width-margin));
    const below=anchor.bottom+8;
    const y=below+bubble.height<=window.innerHeight-margin?below:
      Math.max(margin,anchor.top-bubble.height-8);
    graphHint.style.left=x+"px";
    graphHint.style.top=y+"px";
  };
  const showGraphHint=element=>{
    const target=element?.closest?.(".analysis-setting-help[data-analysis-hint],.analysis-help");
    if(!target||!$("analysis-flow-dialog-body").contains(target))return hideGraphHint();
    const description=target.classList.contains("analysis-help")?
      target.querySelector(".analysis-tooltip")?.textContent:
      (document.documentElement.lang==="en"?target.dataset.analysisHintEn:
        target.dataset.analysisHint)||target.dataset.analysisHint;
    if(!description)return hideGraphHint();
    graphHintTarget=target;
    graphHint.textContent=description.trim();
    positionGraphHint();
  };
  let preparationCountEpoch=0;
  const refreshPreparationCount=async()=>{
    const active=()=>!graphDialog.classList.contains("hidden")&&
      graphDialog.querySelector(".analysis-flow-dialog-panel").classList.contains("is-editor");
    if(!active())return;
    const token=++preparationCountEpoch,project=projectId();
    const label=$("analysis-flow-dialog-description");
    const show=(marked,total)=>{
      label.textContent=(document.documentElement.lang==="en"?"Marked videos ":"Размечено видео ")+marked+"/"+total;
    };
    if(!project){show(0,0);return;}
    if(state.formProject!==project){show("—","—");return;}
    const videos=[...new Set(Array.from(ui.video.options||[]).map(option=>option.value).filter(Boolean))];
    if(!videos.length){show(0,0);return;}
    show("—",videos.length);
    try{
      const edits=await Promise.all(videos.map(video=>get("/api/video-edit",{project_id:project,video})));
      if(token!==preparationCountEpoch||project!==projectId()||!active())return;
      show(edits.filter(edit=>Array.isArray(edit?.court)&&edit.court.length===4).length,videos.length);
    }catch{
      if(token===preparationCountEpoch&&project===projectId()&&active())show("—",videos.length);
    }
  };
  const closeGraphSettings=()=>{
    if(graphSaving)return false;
    hideGraphHint();
    const dialog=$("analysis-flow-dialog");
    if(dialog.classList.contains("hidden"))return;
    for(const [node,placeholder,wasOpen] of graphMoved){
      placeholder.replaceWith(node);
      if(wasOpen!==null)node.open=wasOpen;
    }
    graphMoved=[];dialog.classList.add("hidden");
    dialog.querySelector(".analysis-flow-dialog-panel").classList.remove("is-editor","is-compact");
    if(graphFocus?.isConnected)graphFocus.focus({preventScroll:true});
  };
  let stageFilesEpoch=0;
  const showStageFiles=async(id,run)=>{
    const epoch=++stageFilesEpoch,target=$("analysis-flow-files");
    clear(target);
    const english=document.documentElement.lang==="en";
    let paths=run?.stage_files?.[id];
    if(!Array.isArray(paths)){
      const gpu=gpuProfile();
      try{
        const catalog=await get("/api/studio/stage-files",{detector:gpu.person_detector,memory:gpu.gpu_memory_limit_mb,pose:String(gpu.pose_enabled)});
        paths=catalog[id];
      }catch{}
    }
    if(epoch!==stageFilesEpoch)return;
    if(!Array.isArray(paths)||!paths.length){
      target.textContent=english?"File list unavailable":"Список файлов недоступен";
      return;
    }
    const checksum=run?.stage_checksums?.[id];
    if(checksum)target.append(make("code","analysis-stage-sha","SHA-256 · "+checksum));
    target.append(make("strong","",english?"Stage files":"Файлы стадии"));
    for(const path of paths){
      const file=make("code","",path.split("/").pop());
      file.title=path;
      target.append(file);
    }
  };
  const openGraphSettings=id=>{
    if(closeGraphSettings()===false)return;
    graphFocus=document.activeElement;
    $("analysis-flow-dialog-title").textContent=graphLabel(id,mainGraph?._graphRun);
    $("analysis-flow-dialog-description").textContent=graphDescriptions[id]||"";
    showStageFiles(id,mainGraph?._graphRun);
    const body=$("analysis-flow-dialog-body");clear(body);
    for(const selector of graphSettings[id]||[]){
      const control=ui.analysis.querySelector(selector);
      if(!control)continue;
      const item=control.matches("input,select")?
        control.closest(".analysis-profile-toggle")||control.parentElement:control;
      if(!item||graphMoved.some(([node])=>node===item))continue;
      const mark=document.createComment("stage-settings");
      item.before(mark);
      graphMoved.push([item,mark,item.tagName==="DETAILS"?item.open:null]);
      body.append(item);
      if(item.tagName==="DETAILS")item.open=true;
    }
    if(id==="rally_score"){
      const rules=make("ol","analysis-score-rules");
      for(const rule of [
        "Мяч упал внутри площадки: очко команде на противоположной половине.",
        "Если нисходящая траектория окончательно потеряна внутри одной половины, это предварительное падение на ней. При ауте или отсутствии такой оценки: очко сопернику команды последнего атрибутированного касания. Излом без Track ID не считается касанием игрока.",
        "Мяч после удара попал в сетку и опустился под ней до пола без нового касания: очко сопернику атакующей команды, если траектория подтверждает неудачный перелёт.",
        "Неоднозначная сторона падения уточняется по геометрии площадки и наблюдаемой рамке мяча. Если победитель не определён, очко не начисляется.",
        "Один розыгрыш — не более одного очка. Итоговый счётчик учитывает только розыгрыши с определённой командой-победителем."
      ])rules.append(make("li","",rule));
      body.append(rules);
    }
    if(!body.children.length)body.append(make("p","panel-note","Дополнительных параметров нет."));
    const panel=$("analysis-flow-dialog").querySelector(".analysis-flow-dialog-panel");
    panel.classList.toggle("is-editor",id==="video");
    panel.classList.toggle("is-compact",id!=="video"&&body.children.length<=4);
    $("analysis-flow-dialog").classList.remove("hidden");
    if(id==="video")void refreshPreparationCount();
    $("analysis-flow-dialog-close").focus();
  };
  graphDialog.addEventListener("pointerover",event=>{
    const target=event.target.closest?.(".analysis-setting-help[data-analysis-hint],.analysis-help");
    if(target&&target!==graphHintTarget)showGraphHint(target);
  });
  graphDialog.addEventListener("pointerout",event=>{
    if(graphHintTarget?.contains(event.target)&&
      !graphHintTarget.contains(event.relatedTarget))hideGraphHint();
  });
  graphDialog.addEventListener("focusin",event=>{
    const target=event.target.closest?.(".analysis-setting-help[data-analysis-hint],.analysis-help");
    if(target)showGraphHint(target);
    else if(graphHintTarget)hideGraphHint();
  });
  graphDialog.addEventListener("focusout",event=>{
    if(graphHintTarget===event.target)hideGraphHint();
  });
  graphDialog.addEventListener("scroll",hideGraphHint,true);
  window.addEventListener("resize",hideGraphHint);
  window.addEventListener("volley:ui-language",()=>{
    if(graphHintTarget)showGraphHint(graphHintTarget);
    void refreshPreparationCount();
  });
  window.addEventListener("volley:court-calibration-updated",event=>{
    if(event.detail?.project_id===projectId())void refreshPreparationCount();
  });
  $("analysis-flow-dialog-close").addEventListener("click",closeGraphSettings);
  const finishGraphSettings=async()=>{
    if(graphSaving)return;
    const dialog=$("analysis-flow-dialog");
    if(!dialog.querySelector(".analysis-flow-dialog-panel").classList.contains("is-editor")){
      closeGraphSettings();return;
    }
    const done=$("analysis-flow-dialog-ok"),close=$("analysis-flow-dialog-close");
    graphSaving=true;done.disabled=true;close.disabled=true;
    let saved=false;
    try{saved=await window.VolleyballEditor.finish();}
    finally{graphSaving=false;done.disabled=false;close.disabled=false;}
    if(saved)closeGraphSettings();
  };
  $("analysis-flow-dialog-ok").addEventListener("click",finishGraphSettings);
  $("analysis-flow-dialog").addEventListener("click",event=>{
    if(event.target.id==="analysis-flow-dialog")closeGraphSettings();
  });
  document.addEventListener("keydown",event=>{
    if(event.key==="Escape"&&!$("analysis-flow-dialog").classList.contains("hidden"))
      closeGraphSettings();
  });
  const graphLabel=(id,run)=>{
    const meta=pipelineModelMeta(id,run);
    return window.VolleyballUi.translate(meta?.[0]||pipelineNames.get(id)||id);
  };
  const graphText=(element,label)=>{
    element.dataset.graphText=label;
    element.textContent=window.VolleyballUi.translate(label);
  };
  const graphRoutes=(boxes,links,width)=>{
    const rows=new Map(),ports=new Map();
    for(const box of boxes.values()){
      if(!rows.has(box.t))rows.set(box.t,[]);
      rows.get(box.t).push(box);
    }
    for(const row of rows.values())row.sort((a,b)=>a.l-b.l);
    const rowTops=[...rows.keys()].sort((a,b)=>a-b);
    const laneCounts=new Map();
    const routes=links.map(([from,to])=>{
      const a=boxes.get(from),b=boxes.get(to),row=rows.get(a.t);
      const neighbors=a.t===b.t&&Math.abs(row.indexOf(a)-row.indexOf(b))===1;
      if(!neighbors){
        for(const id of [from,to])ports.set(id,(ports.get(id)||0)+1);
        for(const top of new Set([a.t,b.t]))laneCounts.set(top,(laneCounts.get(top)||0)+1);
      }
      return {from,to,a,b,neighbors};
    });
    const rowLanes=new Map(),usedPorts=new Map();
    const port=(id,box)=>{
      const index=(usedPorts.get(id)||0)+1;
      usedPorts.set(id,index);
      return box.l+(box.r-box.l)*index/(ports.get(id)+1);
    };
    const lane=top=>{
      const index=rowLanes.get(top)||0;
      rowLanes.set(top,index+1);
      return top-7-index*Math.min(3.5,21/Math.max(1,laneCounts.get(top)-1));
    };
    return routes.map(({from,to,a,b,neighbors},index)=>{
      const cyA=(a.t+a.b)/2,cyB=(b.t+b.b)/2;
      if(neighbors){
        const forward=a.l<b.l,ax=forward?a.r:a.l,bx=forward?b.l:b.r;
        const mid=(ax+bx)/2;
        return cyA===cyB?[[ax,cyA],[bx,cyB]]:[[ax,cyA],[mid,cyA],[mid,cyB],[bx,cyB]];
      }
      if(to==="tracking"&&(from==="pose"||from==="boxes")&&a.t!==b.t&&
        rows.get(a.t).at(-1)===a&&rows.get(b.t).at(-1)===b){
        const x=(Math.max(...[...boxes.values()].map(box=>box.r))+width)/2;
        return [[a.r,cyA],[x,cyA],[x,cyB],[b.r,cyB]];
      }
      const ax=port(from,a),bx=port(to,b),ay=lane(a.t);
      if(a.t===b.t)return [[ax,a.t],[ax,ay],[bx,ay],[bx,b.t]];
      const by=lane(b.t),left=ax+bx<width,offset=5+12*(index+1)/(links.length+1);
      const adjacentRows=rowTops.indexOf(b.t)-rowTops.indexOf(a.t)===1;
      const x=adjacentRows?a.r+4+5*(index+1)/(links.length+1):left?offset:width-offset;
      return [[ax,a.t],[ax,ay],[x,ay],[x,by],[bx,by],[bx,b.t]];
    });
  };
  const graphEdgeVisible=({local,state})=>
    state!=="disabled"&&local;
  const drawGraphEdges=target=>{
    const svg=target.querySelector(".analysis-flow-arrows");
    if(!svg||!target.clientWidth)return;
    const origin=target.getBoundingClientRect();
    const boxes=new Map([...target.querySelectorAll(".analysis-flow-node")].map(node=>{
      const rect=node.getBoundingClientRect();
      return [node.dataset.stageId,{l:rect.left-origin.left,r:rect.right-origin.left,
        t:rect.top-origin.top,b:rect.bottom-origin.top}];
    }));
    const ordered=pipelineStages.map(stage=>stage[0]);
    const group=target.querySelector(".analysis-flow-rally").getBoundingClientRect();
    const rally=boxes.get("rallies");
    const inline=boxes.get("ball_stabilizer").t===rally.t;
    const allEdges=[...svg.querySelectorAll(".analysis-flow-edge")];
    const handoffSource=allEdges.some(edge=>edge.dataset.edgeSource==="pose"&&
      edge.dataset.edgeTarget==="tracking"&&edge.dataset.state!=="disabled")?"pose":"boxes";
    const edges=allEdges.filter(edge=>{
      const {edgeSource,edgeTarget,state}=edge.dataset;
      if(edgeSource==="ball_hold_detector"&&edgeTarget==="rallies"){
        const x=(rally.l+rally.r)/2;
        edge.setAttribute("d","M"+x+" "+(group.bottom-origin.top)+" V"+rally.t);
        return false;
      }
      const consecutive=edgeSource==="ball_stabilizer"?
        edgeTarget===(inline?"rallies":"serve_detector"):
        ordered.indexOf(edgeTarget)===ordered.indexOf(edgeSource)+1;
      const handoff=edgeSource===handoffSource&&edgeTarget==="tracking";
      const local=consecutive||handoff;
      const visible=graphEdgeVisible({local,state});
      if(!visible)edge.removeAttribute("d");
      return visible;
    });
    const links=edges.map(({dataset})=>[dataset.edgeSource,dataset.edgeTarget]);
    svg.setAttribute("viewBox","0 0 "+target.clientWidth+" "+target.clientHeight);
    graphRoutes(boxes,links,target.clientWidth).forEach((points,index)=>{
      edges[index].setAttribute("d","M"+points.map(point=>point.join(",")).join(" L"));
    });
  };
  const graphSvg=(tag,attributes)=>{
    const element=document.createElementNS("http://www.w3.org/2000/svg",tag);
    for(const [name,value] of Object.entries(attributes))element.setAttribute(name,value);
    return element;
  };
  let graphId=0;
  const createPipelineGraph=(target,run)=>{
    const phaseStarts=new Map(["gpu","cpu"].map(phase=>[phase,$("analysis-flow-"+phase+"-start")]));
    clear(target);
    const grid=make("div","analysis-flow-grid");
    const phases=new Map();
    for(const [phase,label,row] of [
      ["gpu","1 фаза · Первичный анализ",1],
      ["cpu","2 фаза · Постобработка",2]
    ]){
      const panel=make("section","analysis-flow-phase");
      panel.dataset.phase=phase;
      const title=make("h3","analysis-flow-phase-label");
      graphText(title,label);
      const cards=make("div","analysis-flow-cards");
      const header=make("div","analysis-flow-phase-header");
      header.append(title,phaseStarts.get(phase));
      panel.append(header,cards);
      phases.set(row,cards);
      grid.append(panel);
    }
    const rallyGroup=make("section","analysis-flow-rally");
    rallyGroup.setAttribute("aria-label","Rally Detector");
    for(const [id,,kind,row,parent] of pipelineStages){
      const cell=make("div","analysis-flow-cell");
      const node=make("button","analysis-flow-node");
      node.type="button";
      node.dataset.stageId=id;node.dataset.kind=kind;
      const heading=make("span","analysis-flow-node-title",graphLabel(id,run));
      const headingRow=make("span","analysis-flow-node-heading-row");
      headingRow.append(pipelineIcon(id),heading);
      const device=make("span","analysis-flow-node-device",graphDevices[id]);
      device.dataset.device=graphDevices[id];
      const indicator=make("span","analysis-flow-node-status");
      indicator.setAttribute("aria-hidden","true");
      const cacheLabel=make("span","analysis-flow-node-cache","cache");
      node.append(device,cacheLabel,headingRow,indicator);
      node.dataset.status="idle";
      node.title=graphHoverDescriptions[id]||graphLabel(id,run);
      node.addEventListener("click",()=>openGraphSettings(id));
      const stats=make("small","analysis-flow-node-stats","—");
      cell.append(node,stats);
      if(parent==="rallies"&&!rallyGroup.parentElement)phases.get(row).append(rallyGroup);
      if(id==="rallies")cell.classList.add("analysis-flow-rally-result");
      if(parent==="rallies")rallyGroup.append(cell);
      else phases.get(row).append(cell);
    }
    const svg=graphSvg("svg",{class:"analysis-flow-arrows","aria-hidden":"true"});
    const arrowId="analysis-flow-arrow-"+(++graphId);
    const defs=graphSvg("defs",{});
    const marker=graphSvg("marker",{id:arrowId,viewBox:"0 0 8 8",refX:8,refY:4,
      markerWidth:7,markerHeight:7,orient:"auto",markerUnits:"userSpaceOnUse"});
    marker.append(graphSvg("path",{d:"M0 0 L8 4 L0 8 Z",class:"analysis-flow-arrowhead"}));
    defs.append(marker);
    svg.append(defs);
    for(const [from,to,condition] of pipelineEdges){
      svg.append(graphSvg("path",{class:"analysis-flow-edge","data-edge-source":from,
        "data-edge-target":to,"data-edge-condition":condition||"","marker-end":"url(#"+arrowId+")"}));
    }
    target.append(grid,svg);
  };
  const pipelineStageActivity=(run,mode=run?.mode)=>{
    const stage=String(run?.stage||"");
    if(run?.live_stale||run?.status!=="running"||stage.startsWith("Ожидание очереди"))
      return {ids:[],running:false};
    const id=pipelineId({id:run.stage_id,name:stage});
    if(mode==="post")return {ids:pipelineStages.some(item=>item[0]===id&&item[3]===2)?[id]:[],running:true};
    const block=run.rally_stage_progress;
    if(id==="players"&&block){
      const ids=Number.isFinite(block.detector_finished_ms)?[]:["players"];
      for(const key of rallyBlockStages)if(block[key]?.state==="running")ids.push(key);
      return {ids,running:ids.length>0};
    }
    return {ids:id==="players"&&/RTMPose/.test(stage)?[id,"pose"]:id?[id]:[],running:true};
  };
  const pipelineStageLabel=run=>{
    const {ids}=pipelineStageActivity(run);
    const visible=ids.filter(id=>pipelineStages.some(stage=>stage[0]===id));
    return visible.length?visible.map(id=>graphLabel(id,run)).join(" + "):String(run?.stage||"");
  };
  const queuedBallInput=run=>{
    const queue=run?.project_queue;
    if(run?.live_stale||!queue?.active||!Array.isArray(queue.videos))return null;
    const index=queue.videos.findIndex(video=>pipelineStageActivity(video,video.mode??run.mode).ids.includes("ball"));
    if(index<0)return null;
    const row=queue.videos[index];
    return {ordinal:index+1,total:queue.videos.length,row,
      frames:{frames_processed:row.frames_processed,frames_total:row.ball_frames_total}};
  };
  const updatePipelineGraph=(target,run)=>{
    target._graphRun=run;
    if(!target.querySelector(".analysis-flow-grid"))createPipelineGraph(target,run);
    if(!window.VolleyballUi.isReady())return;
    const stages=combineRallyStages(Array.isArray(run?.stages)?run.stages:[]);
    const seen=new Map();
    for(const item of stages){const id=pipelineId(item);if(id)seen.set(id,item);}
    const liveRow=run?.project_queue?.active&&run.project_queue.videos?.find(video=>video.id===run.id);
    const active=pipelineStageActivity(liveRow?{...liveRow,live_stale:run.live_stale}:run,liveRow?.mode??run?.mode).ids;
    const current=liveRow||run;
    const pendingStage=!run?.live_stale&&current?.status==="running"?String(current.stage||""):"";
    const beforeTracking=current?.stage_id==="fusion"||pendingStage==="Ожидание очереди публикации"||pendingStage==="Ожидание очереди RTMPose";
    const ballInput=queuedBallInput(run);
    const parallel=new Map();
    if(!run?.live_stale&&run?.project_queue?.active){
      for(const video of run.project_queue.videos||[]){
        if(video.id===run.id)continue;
        for(const id of pipelineStageActivity(video,video.mode??run.mode).ids){
          if(!parallel.has(id))parallel.set(id,[]);
          parallel.get(id).push(video);
        }
      }
    }
    const currentId=pipelineId({id:run?.stage_id,name:run?.stage});
    const cached=run?.gpu_reused===true;
    const complete=run?.status==="complete";
    const savedGpu={
      ball:run?.gpu_jobs?.ball,rallies:run?.gpu_rally_mask||Number.isSafeInteger(run?.gpu_rally_count),players:run?.gpu_jobs?.players,
      ball_stabilizer:run?.gpu_rally_mask?.ball_stabilizer||run?.gpu_ball_stabilizer,
      boxes:run?.primary_tracking?.replay_id||run?.cpu_runs?.tracking,
      touch_detector:run?.primary_tracking?.pose_sampling?.version,
      pose:run?.gpu_jobs?.pose||(run?.primary_tracking?.pose_ready?run.primary_tracking.replay_id:Number(run?.player_tracking_stats?.refined_poses)>0?run?.cpu_runs?.tracking:null)
    };
    const eventCounts=run?.rally_event_counts??run?.gpu_rally_mask?.rally_events?.counts;
    for(const id of ["serve_detector","net_detector","sand_detector","under_net_detector","ball_hold_detector"]){
      savedGpu[id]=eventCounts?.[id]!==undefined;
    }
    const savedCpu={
      spatial_reconstruction:run?.spatial_reconstruction?.model_policy==="independent_observations_v1"&&run?.spatial_reconstruction?.coordinates_state==="ready",
      boxes:run?.cpu_runs?.tracking,tracking:run?.cpu_runs?.tracking,ball_stabilizer:run?.ball_stabilizer,
      touches:run?.cpu_runs?.touches,
      rally_score:run?.cpu_runs?.rallies,publish:run?.cpu_runs?.rallies,identity:run?.automatic_identity||run?.automatic_identity_available
    };
    for(const node of target.querySelectorAll(".analysis-flow-node")){
      const id=node.dataset.stageId;
      const hasPose=!!run?.gpu_jobs?.pose||run?.primary_tracking?.pose_ready===true||Number(run?.player_tracking_stats?.refined_poses)>0;
      const focused=active.includes(id)||id==="rallies"&&active.some(key=>key.endsWith("_detector"));
      const otherRuns=parallel.get(id)||[];
      const otherVideos=otherRuns.map(video=>String(video.video||"").split(/[\\/]/).pop()).filter(Boolean);
      const running=focused||otherRuns.length>0;
      const primaryReplay=run?.mode==="post"&&pipelineStages.some(item=>item[0]===id&&item[3]===1);
      const recorded=primaryReplay?null:seen.get(id);
      const currentPass=focused&&id===currentId&&currentId!=="players";
      const parallelReid=id==="identity"&&!focused&&otherRuns.length===1?otherRuns[0].reid_stage:null;
      const entry=primaryReplay?null:parallelReid||(currentPass?recorded:rallyStageEntry(id,recorded,run));
      const blockState=primaryReplay||currentPass?null:rallyStageState(id,entry,run);
      const spatialUnavailable=id==="spatial_reconstruction"&&!!run&&(run.mode==="gpu"||run.spatial_reconstruction?.state!=="complete"||run.spatial_reconstruction?.model_policy!=="independent_observations_v1"||run.spatial_reconstruction?.coordinates_state!=="ready");
      const done=!primaryReplay&&!running&&!spatialUnavailable&&(blockState!==null?blockState==="complete":!!entry&&(entry.finished_ms!=null||complete)||
        (complete&&eventCounts?.[id]!==undefined&&!cached)||
        (id==="ball_stabilizer"&&complete&&!!savedGpu.ball_stabilizer&&!cached)||
        (id==="boxes"&&!!run?.primary_tracking?.replay_id&&!cached)||
        (id==="pose"&&hasPose)||
        (id==="touch_detector"&&!!savedGpu.touch_detector&&!cached));
      const cacheEntry=id==="pose"&&!hasPose?null:run?.cached_stage_results?.[id];
      const poseProgress=run?.pose_frame_progress;
      const reused=run?.reused_stages?.[id]===true||!running&&!entry&&(!!cacheEntry||(cached&&(!!savedGpu[id]||primaryReplay&&id==="video"&&!!run?.analysis_id))||(run?.result_reused===true&&!!savedCpu[id])||
        (id==="pose"&&hasPose&&Number.isSafeInteger(poseProgress?.total)&&poseProgress.total>0&&poseProgress.processed===poseProgress.total));
      const resultEntry=entry||(reused?cacheEntry:null);
      node.classList.toggle("is-active",!!running);
      node.classList.toggle("is-complete",done);
      node.classList.toggle("is-reused",reused);
      node.classList.toggle("is-skipped",
        !running&&(id==="pose"&&graphLinkState("pose",run)==="disabled"||spatialUnavailable&&run?.spatial_reconstruction?.state!=="failed"));
      node.classList.toggle("is-failed",
        !running&&(!primaryReplay&&run?.status==="failed"&&id===currentId||
        id==="identity"&&run?.completion_quality==="identity_failed"||spatialUnavailable&&run?.spatial_reconstruction?.state==="failed"));
      node.dataset.status=node.classList.contains("is-failed")?"failed":
        node.classList.contains("is-skipped")?"idle":running?"running":done||reused?"complete":"idle";
      const inputFrames=id==="ball"?ballInput?.frames:null;
      const pct=stageProgressPercent(inputFrames||(running&&!focused&&!parallelReid?null:entry),running||blockState==="waiting",done);
      node.style.setProperty("--stage-progress",(pct??0)+"%");
      node.classList.toggle("is-progress-unknown",!!running&&pct===null);
      const heading=node.querySelector(".analysis-flow-node-title");
      const label=running&&!focused?
        [...new Set(otherRuns.map(video=>graphLabel(id,video)))].join(" / "):graphLabel(id,run);
      if(heading.textContent!==label)heading.textContent=label;
      const stats=node.nextElementSibling;
      if(stats?.classList.contains("analysis-flow-node-stats")){
        const pending=!running&&!done&&!reused&&(id==="tracking"&&beforeTracking||id==="identity"&&pendingStage==="Ожидание очереди ReID");
        const statusText=pending&&pendingStage?window.VolleyballUi.translate(pendingStage):
          (id==="touch_detector"||id==="touches"||id==="rally_score")?stageResultText(id,entry,run,Date.now(),done||reused,running):
          inputFrames?stageResultText(id,{...(focused?entry:null),...inputFrames},run,Date.now(),false,true):
          running&&!focused&&!parallelReid?
          window.VolleyballUi.translate("Выполняется")+(otherVideos.length?" · "+otherVideos.join(", "):""):
          node.classList.contains("is-skipped")?window.VolleyballUi.translate("Пропущено"):
          stageResultText(id,resultEntry,run,Date.now(),done||reused,running);
        if(id==="spatial_reconstruction"&&run?.spatial_reconstruction?.model_policy==="independent_observations_v1"){
          const spatial=run.spatial_reconstruction;
          stats.textContent=spatial.state==="complete"?(spatial.vertical_calibrated?"3D":"X/Y")+" · "+(spatial.coordinates_state==="ready"?spatial.windows+" окон":spatial.coordinates_state==="filling"?spatial.windows_processed+" / "+spatial.windows_total+" окон":spatial.coordinates_state==="failed"?"Координаты недоступны":"Калибровка готова"):spatial.state==="failed"?"Ошибка калибровки":"Нет калибровки";
        }else stats.textContent=id!=="touch_detector"&&id!=="touches"&&id!=="rally_score"&&running&&pct!==null?Math.round(pct)+"% · "+statusText:statusText;
        const sharedPose=id==="pose"&&!entry&&
          (run?.shared_pose?.source_stage_id==="players"||
            /RF-DETR.*RTMPose/.test(String(seen.get("players")?.name||"")));
        stats.title=stats.textContent==="—"?"Нет данных об этапе":
          (id==="tracking"||id==="boxes"&&!resultEntry?.rallies_total)&&(done||reused)?
          playerTrackingSummary(run,id)?.title||stats.textContent:
          sharedPose?"RTMPose и RF-DETR использовали общий GPU-проход. "+stats.textContent:stats.textContent;
      }
      if(node.title!==(graphHoverDescriptions[id]||label))node.title=graphHoverDescriptions[id]||label;
      const statusLabel={complete:"Завершено",failed:"Ошибка",running:"Выполняется",idle:"Не выполнялось"};
      node.setAttribute?.("aria-label",label+" · "+graphDevices[id]+" · "+statusLabel[node.dataset.status]+
        (reused&&node.dataset.status==="complete"?" · cache":"")+
        (otherVideos.length?" · "+otherVideos.join(", "):""));
    }
    paintGraphEdges(target,run,active,ballInput);
    target._scheduleGraphDraw?.();
  };
  const paintGraphEdges=(target,run,active,ballInput)=>{
    const nodes=new Map([...target.querySelectorAll(".analysis-flow-node")].map(node=>[node.dataset.stageId,node]));
    const inputs=new Map();
    for(const edge of target.querySelectorAll(".analysis-flow-edge")){
      const {edgeSource,edgeTarget,edgeCondition}=edge.dataset;
      const source=nodes.get(edgeSource),destination=nodes.get(edgeTarget);
      const state=graphLinkState(edgeCondition,run);
      const block=run?.rally_stage_progress;
      const partial=block&&((edgeSource==="players"&&edgeTarget==="boxes"&&block.detector_rallies_ready>0)||
        (edgeSource==="boxes"&&block.boxes?.rallies_completed>0));
      const input=!!ballInput&&edgeSource==="video"&&edgeTarget==="ball";
      const ready=state==="available"&&
        (input||partial||source.classList.contains("is-complete")||source.classList.contains("is-reused"));
      const transition=edgeTarget==="tracking"||edgeCondition==="sequence"||edgeSource==="publish"&&edgeTarget==="identity";
      const running=destination.classList.contains("is-active")&&
        (transition?state!=="disabled":ready&&(input||!active||active.includes(edgeTarget)||edgeTarget==="rallies"&&edgeSource==="ball_stabilizer"));
      edge.classList.toggle("is-input-active",input&&running);
      edge.dataset.state=state;
      edge.classList.toggle("is-complete",!!ready);
      edge.classList.toggle("is-active",!!running);
      if(state!=="disabled"&&edgeCondition!=="sequence"){
        if(!inputs.has(edgeTarget))inputs.set(edgeTarget,[]);
        inputs.get(edgeTarget).push(window.VolleyballUi.translate(pipelineNames.get(edgeSource)));
      }
    }
    for(const [id,node] of nodes){
      const names=inputs.get(id);
      if(names?.length)node.setAttribute("aria-description",names.join(", "));
      else node.removeAttribute("aria-description");
    }
  };
  $("analysis-flow-feedback").append(ui.note,ui.profileDelta);
  const mainGraph=$("analysis-flow-diagram");
  if(mainGraph&&typeof mainGraph.querySelector==="function"){
    updatePipelineGraph(mainGraph,null);
    let drawFrame=0;
    const scheduleDraw=()=>{
      if(drawFrame)return;
      drawFrame=requestAnimationFrame(()=>{
        drawFrame=0;
        drawGraphEdges(mainGraph);
      });
    };
    mainGraph._scheduleGraphDraw=scheduleDraw;
    scheduleDraw();
    if(typeof ResizeObserver!=="undefined"){
      const observer=new ResizeObserver(scheduleDraw);
      observer.observe(mainGraph);
      for(const cell of mainGraph.querySelectorAll(".analysis-flow-cell"))observer.observe(cell);
    }
    let hoveredStage="",keyboardStage="";
    const stageAt=element=>element?.closest?.(".analysis-flow-node")?.dataset.stageId||"";
    const highlight=()=>{
      const id=hoveredStage||keyboardStage;
      for(const node of mainGraph.querySelectorAll(".analysis-flow-node"))
        node.classList.toggle("is-linked-focus",id===node.dataset.stageId);
    };
    for(const type of ["pointerover","pointerout","focusin","focusout"]){
      mainGraph.addEventListener(type,event=>{
        if(type==="pointerover"||type==="pointerout"){
          if(event.pointerType!=="touch")hoveredStage=stageAt(type==="pointerover"?event.target:event.relatedTarget);
        }else{
          const focused=type==="focusin"?event.target:event.relatedTarget;
          keyboardStage=focused?.matches?.(":focus-visible")?stageAt(focused):"";
        }
        highlight();
      });
    }
    window.addEventListener("volley:ui-language",()=>{
      for(const element of mainGraph.querySelectorAll("[data-graph-text]"))
        graphText(element,element.dataset.graphText);
      for(const node of mainGraph.querySelectorAll(".analysis-flow-node")){
        const heading=node.querySelector(".analysis-flow-node-title");
        heading.textContent=graphLabel(node.dataset.stageId,mainGraph._graphRun);
      }
      updatePipelineGraph(mainGraph,mainGraph._graphRun);
    });
  }
  for(const [id,button] of [["analysis-flow-gpu-start",ui.gpuOnly],
    ["analysis-flow-cpu-start",ui.postOnly],["analysis-flow-full-start",ui.start]]){
    $(id).addEventListener("click",()=>button.click());
  }
  if(mainGraph&&typeof mainGraph.querySelector==="function")ui.analysis.classList.add("analysis-flow-ready");
  const historyDuration=ms=>{
    if(!Number.isFinite(ms)||ms<0)return "—";
    const seconds=Math.floor(ms/1000),hours=Math.floor(seconds/3600);
    return hours?hours+" ч "+Math.floor(seconds%3600/60)+" мин":
      seconds>=60?Math.floor(seconds/60)+" мин "+seconds%60+" с":seconds+" с";
  };
  const historyLog=async(project,id,output)=>{
    let after=0,more=true,rows=[];
    try{
      while(more){
        const data=await get("/api/studio/pipeline/log",{project_id:project,id,after});
        if(projectId()!==project)return;
        if(data.schema!=="volley-studio-pipeline-log/1"||data.id!==id||
          data.project_id!==project||!Array.isArray(data.entries)||
          !Number.isSafeInteger(data.next_offset)||data.next_offset<after)
          throw Error("Некорректный ответ журнала");
        rows.push(...data.entries.map(formatLogRow));
        more=data.has_more===true&&data.next_offset>after;
        after=data.next_offset;
      }
      output.textContent=rows.length?rows.join("\n\n"):"Записей нет.";
      return true;
    }catch(error){output.textContent="Не удалось загрузить журнал: "+String(error.message||error);return false;}
  };
  const showGraphResult=(source,queue)=>{
    const target=$("analysis-flow-result");
    if(!target)return;
    clear(target);
    target.dataset.activity=source&&!source.live_stale&&((queue?.active?queue.videos||[]:[source])
      .some(run=>pipelineStageActivity(run,run.mode??source.mode).running))?"running":"idle";
    if(!source){
      target.append(make("span","analysis-flow-result-muted",
        "После анализа здесь будет виден последний результат."));
      return;
    }
    const mode=source.mode==="gpu"?"1 фаза":source.mode==="post"?"2 фаза":"Полный анализ";
    const statuses={queued:"В очереди",running:"В процессе",cancelling:"Останавливается",
      complete:"Завершён",failed:"Ошибка",cancelled:"Отменён",interrupted:"Прерван"};
    const activeQueue=queue?.active===true;
    const multiVideo=activeQueue&&queue.total_videos>1;
    const currentStatus=activeQueue&&source.status==="complete"?"running":source.status;
    const elapsed=activeQueue?(queue.elapsed_ms??source.elapsed_ms):source.elapsed_ms??source.duration_ms;
    const started=Number(activeQueue?(queue.started_ms??source.started_ms):source.started_ms);
    const remaining=multiVideo?queue.remaining_ms:(source.remaining_ms??(activeQueue?queue.remaining_ms:null));
    const showRemaining=!source.live_stale&&!source.cancel_requested&&
      ["queued","running"].includes(currentStatus);
    const eta=showRemaining?(Number.isFinite(remaining)&&remaining>0?
      " \u00b7 \u041e\u0441\u0442\u0430\u043b\u043e\u0441\u044c \u2248 "+historyDuration(remaining):
      " \u00b7 \u041e\u0441\u0442\u0430\u043b\u043e\u0441\u044c: \u0440\u0430\u0441\u0441\u0447\u0438\u0442\u044b\u0432\u0430\u0435\u0442\u0441\u044f"):"";
    const timestamp=Number.isFinite(started)&&started>0?
      " · "+new Date(started).toLocaleString("ru-RU"):"";
    const ballInput=queuedBallInput(source);
    const stage=ballInput?"Видео "+ballInput.ordinal+"/"+ballInput.total+" → "+graphLabel("ball",ballInput.row):
      source.status==="running"&&!source.live_stale?pipelineStageLabel(source):"";
    const video=ballInput?.row.video||source.video;
    target.append(
      make("strong","analysis-flow-result-title",
        (stage?stage:"Последний запуск · "+mode)+" · "+
        ([...ui.video.options].find(option=>option.value===video)?.textContent||video||"—")),
      make("span","analysis-flow-result-status",
        (source.live_stale?"Ожидание данных":currentStatus==="complete"&&source.completion_quality==="identity_failed"?
          "Ошибка автопривязки":
         currentStatus==="complete"&&source.completion_quality==="identity_review_required"?
          "Нужна проверка ID":
          statuses[currentStatus]||"Ожидание данных")+
        (elapsed==null?"":" · "+historyDuration(Number(elapsed)))+eta+timestamp)
    );
  };
  const liveHistory=()=>{
    const status=state.latestPipeline;
    return status&&status.project_id===projectId()&&status.id&&status.status!=="idle"?status:null;
  };
  const projectHistoryRows=()=>{
    const project=projectId();
    return project&&state.historyProject===project?state.historyRows.filter(row=>
      row?.project_id===project&&(!Array.isArray(row.videos)||row.videos.every(video=>video?.project_id===project))):[];
  };
  const renderGraphSummary=()=>{
    if(!mainGraph||typeof mainGraph.querySelector!=="function")return;
    const video=state.formProject===projectId()?ui.video.value:"";
    const latest=liveHistory();
    const active=latest&&(latest.project_queue?.active||["queued","running","cancelling"].includes(latest.status));
    const stale=state.pollErrors>=3||
      state.lastPipelineStatusAt!=null&&Date.now()-state.lastPipelineStatusAt>8000;
    const source=active?(stale?{...latest,live_stale:true}:latest):video?(latest?.video===video?latest:
      projectHistoryRows().flatMap(row=>Array.isArray(row.videos)?row.videos:[row]).find(row=>row.video===video)||null):null;
    const graphSource=source&&latest?.project_queue?.videos?.some(row=>row.id===source.id)?
      {...source,project_queue:latest.project_queue}:source;
    updatePipelineGraph(mainGraph,graphSource);
    showGraphResult(source,latest?.project_queue);
  };
  const historyVisibleByProject=new Map();
  const visibleHistoryRuns=project=>{
    if(!historyVisibleByProject.has(project)){
      let stored=[];
      try{
        const raw=window.sessionStorage?.getItem("volley:analysis-session-runs:v1:"+project);
        const parsed=JSON.parse(raw||"[]");
        if(Array.isArray(parsed))stored=parsed.filter(id=>/^[a-f0-9]{32}$/.test(id)).slice(-40);
      }catch{}
      historyVisibleByProject.set(project,new Set(stored));
    }
    return historyVisibleByProject.get(project);
  };
  const recordHistoryRun=(project,id)=>{
    if(!/^[a-f0-9]{12}$/.test(project||"")||!/^[a-f0-9]{32}$/.test(id||""))return;
    const ids=visibleHistoryRuns(project);
    ids.add(id);
    if(ids.size>40)ids.delete(ids.values().next().value);
    try{window.sessionStorage?.setItem("volley:analysis-session-runs:v1:"+project,
      JSON.stringify([...ids]));}catch{}
  };
  const forgetHistoryRuns=project=>{
    historyVisibleByProject.delete(project);
    try{window.sessionStorage?.removeItem("volley:analysis-session-runs:v1:"+project);}catch{}
  };
  const concurrentStageLabel=status=>{
    const block=status?.rally_stage_progress;
    if(status?.stage_id!=="players"||!block)return null;
    const ids=[];
    if(!Number.isFinite(block.detector_finished_ms))ids.push("players");
    for(const id of ["boxes","touch_detector","pose"])if(block[id]?.state==="running")ids.push(id);
    return ids.length?ids.map(id=>graphLabel(id,status)).join(" + "):null;
  };
  const historyTimeLine=row=>Number.isFinite(row.duration_ms)?
    "Всего · "+historyDuration(row.duration_ms):"";
  const renderStageTimeline=(target,row,current)=>{
    clear(target);
    const stages=rallyStageHistory(combineRallyStages((Array.isArray(current?.stages)&&current.stages.length)?
      current.stages:(Array.isArray(row?.stages)?row.stages:[])),current||row);
    if(!stages.length){
      target.append(make("span","analysis-history-no-stages",
        current?"Стадии появятся после запуска.":"Время стадий не записано."));
      return;
    }
    const now=Date.now();
    for(const entry of stages){
      const live=!!current&&["running","cancelling"].includes(current.status)&&
        entry.started_ms!=null&&entry.finished_ms==null&&entry.state!=="waiting";
      const started=entry.started_ms==null?NaN:Number(entry.started_ms);
      const elapsed=entry.id==="touch_detector"&&Number.isFinite(entry.active_duration_ms)?
        touchStageDuration(entry,now):(live||entry.state==="waiting"&&current?.status==="running")&&Number.isFinite(started)?Math.max(0,now-started):
        entry.duration_ms==null?null:Number(entry.duration_ms);
      const line=make("div","analysis-history-stage"+(live?" is-running":""));
      line.append(
        make("span","analysis-history-stage-name",pipelineLabel(entry)),
        make("span","analysis-history-stage-duration",entry.id==="touch_detector"&&Number.isFinite(elapsed)&&elapsed>0&&elapsed<1000?Math.round(elapsed)+" мс":Number.isFinite(elapsed)&&elapsed>=1000?historyDuration(elapsed):"")
      );
      target.append(line);
    }
  };
  const renderHistory=()=>{
    $("studio-analysis-live-host").append(ui.progress,ui.logPanel);
    clear(ui.historyList);
    const latest=liveHistory();
    renderGraphSummary();
    const active=latest&&(latest.project_queue?.active||["queued","running","cancelling"].includes(latest.status));
    const activeId=active?(latest.queue_id||latest.id):null;
    const rows=projectHistoryRows().filter(row=>
      ["complete","failed","cancelled","interrupted"].includes(row.status)&&row.id!==activeId&&
      (state.historyFilter==="all"||row.mode===state.historyFilter||!row.mode||row.mode==="full"));
    const labels={gpu:"1 фаза",post:"2 фаза",full:"Полный анализ"};
    const statuses={complete:"Завершён",failed:"Ошибка",cancelled:"Отменён",interrupted:"Прерван"};
    const statusLabel=row=>row.status==="complete"&&row.completion_quality==="identity_failed"?
      "Ошибка автопривязки":
      row.status==="complete"&&row.completion_quality==="identity_review_required"?
        "Нужна проверка ID":statuses[row.status]||String(row.status||"—");
    const logProject=projectId();
    const appendVideo=(body,row)=>{
      const stages=make("div","analysis-history-stages");
      renderStageTimeline(stages,row,null);
      body.append(stages);
      const log=make("details"),title=make("summary","","Журнал выполнения"),
        output=make("pre","analysis-run-log-output","Загрузка…");
      log.append(title,output);body.append(log);
      let loaded=false;
      log.addEventListener("toggle",()=>{
        if(log.open&&!loaded){loaded=true;
          historyLog(logProject,row.id,output).then(ok=>{if(!ok)loaded=false;});
        }
      });
      if(row.error)body.append(make("p","",String(row.error)));
    };
    for(const row of rows){
      const videos=Array.isArray(row.videos)?row.videos:null;
      const details=make("details","analysis-history-run"),summary=make("summary");
      details.dataset.runId=row.id;
      summary.append(make("strong","",(labels[row.mode]||labels.full)+" · "+
        (videos?"Проект ("+videos.length+" видео)":String(row.video||"—"))));
      const date=Number.isFinite(row.started_ms)?new Date(row.started_ms).toLocaleString():"Дата недоступна";
      summary.append(make("span","analysis-history-date",date),
        make("span","analysis-history-status",statusLabel(row)),
        make("span","analysis-history-runtime",historyTimeLine(row)));
      if(row.result_reused===true)summary.append(make("span","","Готовый результат"));
      else if(row.gpu_reused===true)summary.append(make("span","","GPU использован повторно"));
      details.append(summary);
      const body=make("div","analysis-history-detail");
      if(videos){
        for(const video of videos){
          const section=make("div","analysis-history-video");
          section.append(make("strong","",String(video.video||"—")+" · "+statusLabel(video)));
          appendVideo(section,video);
          body.append(section);
        }
      }else appendVideo(body,row);
      details.append(body);ui.historyList.append(details);
    }
  };
  const updateLiveHistory=status=>{
    if(status.project_id!==projectId()||!status.id||status.status==="idle")return;
    state.latestPipeline=status;
    renderGraphSummary();
  };
  const loadHistory=async(append=false)=>{
    const project=projectId();
    if(state.historyProject!==project){
      state.historyProject=project;state.historyRows=[];state.historyOffset=0;append=false;
      renderHistory();
    }
    const epoch=++state.historyEpoch,offset=append?state.historyOffset:0;
    if(!append)state.historyOffset=0;
    ui.historyMore.classList.add("hidden");
    if(!project){ui.historyList.textContent="Выберите проект.";return;}
    if(!append&&!ui.historyList.children.length&&!liveHistory())
      ui.historyList.textContent="Загрузка истории…";
    try{
      const data=await get("/api/studio/pipeline/history",{project_id:project,offset});
      if(epoch!==state.historyEpoch||project!==projectId())return;
      if(data.schema!=="volley-studio-pipeline-history/1"||data.project_id!==project||!Array.isArray(data.runs)||
        !Number.isSafeInteger(data.next_offset)||data.next_offset<offset)
        throw Error("Некорректный ответ истории");
      state.historyRows=append?projectHistoryRows().concat(data.runs):data.runs;
      state.historyProject=project;
      state.historyOffset=data.next_offset;
      ui.historyMore.classList[data.has_more?"remove":"add"]("hidden");
      renderHistory();
    }catch(error){if(epoch===state.historyEpoch&&project===projectId()){
      if(append)ui.historyMore.classList.remove("hidden");
      else if(liveHistory())renderHistory();
      else ui.historyList.textContent="Не удалось загрузить историю: "+String(error.message||error);
    }}
  };
  ui.historyRefresh.addEventListener("click",()=>loadHistory());
  ui.historyClear.addEventListener("click",async()=>{
    const project=projectId();
    if(!project||ui.historyClear.disabled)return;
    ui.historyClear.disabled=true;
    state.historyEpoch++;
    try{
      await post("/api/studio/pipeline/history",{project_id:project});
      forgetHistoryRuns(project);
      if(project===projectId())await loadHistory();
    }catch(error){if(project===projectId())ui.historyList.textContent="Не удалось очистить историю: "+String(error.message||error);}
    finally{ui.historyClear.disabled=false;}
  });
  ui.historyMore.addEventListener("click",()=>loadHistory(true));
  setInterval(()=>{
    const current=liveHistory();
    if(current&&["queued","running","cancelling"].includes(current.status))
      updateLiveHistory(current);
  },1000);
  for(const button of document.querySelectorAll("[data-history-filter]")){
    button.addEventListener("click",()=>{
      state.historyFilter=button.dataset.historyFilter;
      for(const tab of document.querySelectorAll("[data-history-filter]"))
        tab.setAttribute("aria-selected",String(tab===button));
      renderHistory();
    });
  }
  const syncCompletionNotice=()=>{
    const notice=state.completionNotice;
    if(!notice||notice.status.project_id!==projectId())return;
    const status=notice.status;
    const gpu=window.VolleyballStudioSelectedFusion?.(status.video)||"";
    const cpu=$("studio-run")?.value||"";
    const matches=Boolean(gpu&&gpu===status.analysis_id&&cpu===(status.postprocessing_id||""));
    ui.progress.value=matches?notice.percent:0;
    saveMessage(matches?notice.message:"Готово к новому запуску.",matches&&notice.error);
  };
  const displayPipeline=(status,notifyCompletion=false)=>{
    if(!status||status.schema!=="volley-studio-pipeline/1")return;
    const percent=Number(status.progress_percent);
    const selectedProject=status.project_id===projectId();
    if(selectedProject)
      ui.progress.value=Number.isFinite(percent)?Math.max(0,Math.min(percent,100)):0;
    const active=status.project_queue?.active===true||["queued","running","cancelling"].includes(status.status);
    if(status.status==="cancelling")state.stopRequested=true;
    if(selectedProject)state.lastPipelineStatusAt=Date.now();
    const stage=concurrentStageLabel(status)||String(status.stage||"Обработка");
    const project=String(status.project_id||"");
    const mode=["full","gpu","post"].includes(status.mode)?status.mode:"full";
    const runLabel=mode==="gpu"?"1 фаза · GPU":
      mode==="post"?"2 фаза · CPU":"Полный анализ · GPU/CPU";
    if(active){
      if(selectedProject)state.completionNotice=null;
      window.dispatchEvent(new CustomEvent("volley:pipeline-status",{detail:status}));
      window.VolleyballTasks?.set("analysis",{label:status.project_queue?"Анализ проекта":runLabel,
        projectId:project,stage,progress:status.project_queue?.progress_percent??percent});
      if(selectedProject)saveMessage(status.status==="cancelling"?
        "Отмена запрошена · ожидаем остановки текущего GPU/CPU-вызова":
        stage+" · "+(Number.isFinite(percent)?percent.toFixed(1)+"%":"—"));
    }else{
      if(status.status!=="idle")window.VolleyballTasks?.clear("analysis");
      const identityFailed=status.completion_quality==="identity_failed";
      const identityReview=status.completion_quality==="identity_review_required";
      const message=status.status==="complete"?
        (identityFailed?
          "Анализ сохранён, но автопривязка игроков не выполнена: "+
            String(status.automatic_identity_error||"не удалось вычислить совпадения")+
            ". Проверьте вкладку «Игроки» и повторите обновление признаков.":
         identityReview?
          "Анализ сохранён. Остались непривязанные Track ID — проверьте вкладку «Игроки».":
         mode==="gpu"?"Первая фаза сохранена. Версия доступна в шапке.":
         mode==="post"?"Создан новый вариант CPU-постобработки для выбранного GPU.":
         status.result_reused===true?
          "Настройки совпали: выбраны готовые версии GPU и CPU.":
          status.gpu_reused===true?
          "GPU использован повторно. Новая 2 фаза доступна в шапке.":
          "GPU и CPU завершены. Новые версии доступны в шапке страницы."):
        status.status==="cancelled"?"Анализ отменён. Частичные версии не выбраны.":
        status.status==="failed"||status.status==="interrupted"?
          "Ошибка анализа: "+String(status.error||stage):
          "Готово к новому запуску.";
      const error=status.status==="failed"||status.status==="interrupted"||
        identityFailed||identityReview;
      if(selectedProject){
        state.completionNotice=status.status==="complete"?{status,message,error,
          percent:Number.isFinite(percent)?Math.max(0,Math.min(percent,100)):0}:null;
        if(state.completionNotice)syncCompletionNotice();
        else saveMessage(message,error);
      }
    }
    if(notifyCompletion&&["failed","cancelled","interrupted"].includes(status.status))
      window.dispatchEvent(new CustomEvent("volley:pipeline-status",{detail:status}));
    if(notifyCompletion&&!active&&status.status==="complete"&&status.id!==state.completedId&&
        status.project_id===projectId()){
      state.completedId=status.id;
      window.dispatchEvent(new CustomEvent("volley:pipeline-complete",{
        detail:{project_id:status.project_id,video:status.video,
          analysis_id:status.analysis_id,postprocessing_id:status.postprocessing_id,pipeline_id:status.id,queue_id:status.queue_id,project_queue:status.project_queue}
      }));
    }
    updateLiveHistory(status);
    if(!active&&status.id===state.pipelineId){
      stopPipelinePolling();
      state.pipelineId="";state.pipelineProject="";state.pipelineQueue="";state.stopRequested=false;
      loadHistory();
      if(selectedProject&&(status.status==="failed"||status.status==="interrupted"))
        announce(runLabel+": "+String(status.error||stage),true);
    }
    updateProfile();
    loadLog(status).catch(failure);
  };
  const pollPipeline=async()=>{
    if(!state.pipelineId||state.polling)return;
    state.polling=true;
    const id=state.pipelineId,project=state.pipelineProject,queue=state.pipelineQueue;
    try{
      const status=await get("/api/studio/pipeline/status",queue?{project_id:project,queue_id:queue}:{project_id:project,id});
      if(state.pipelineId===id&&state.pipelineQueue===queue){
        if(queue&&status.queue_id!==queue)throw Error("Ответ относится к другой очереди");
        if(queue&&status.id!==id){
          state.pipelineId=status.id;
          recordHistoryRun(project,status.id);
          resetLog();
        }
        state.pollErrors=0;
        displayPipeline(status,true);
      }
    }catch(e){
      if(state.pipelineId===id&&++state.pollErrors===3&&project===projectId()){
        saveMessage("Связь с анализом временно потеряна, повторяем подключение: "+String(e.message||e),true);
      }
    }finally{state.polling=false;}
  };
  const restorePipeline=async()=>{
    const project=projectId();
    if(!project||state.pipelineId)return;
    const epoch=state.analysisGeneration;
    const status=await get("/api/studio/pipeline/status",{project_id:project});
    if(project!==projectId()||epoch!==state.analysisGeneration||status.project_id!==project)return;
    if(status.project_queue?.active||["queued","running","cancelling"].includes(status.status)){
      recordHistoryRun(project,status.id);
      state.pipelineId=status.id;
      state.pipelineProject=project;
      state.pipelineQueue=String(status.queue_id||"");
      state.stopRequested=status.status==="cancelling";
      ui.logPanel.open=true;
      saveMessage("Подключение к уже запущенному анализу…");
      stopPipelinePolling();
      await pollPipeline();
      if(state.pipelineId)state.pipelineTimer=setInterval(pollPipeline,1800);
    }else{
      // Restoring an old completed job must not invalidate GPU/CPU snapshots.
      if(status.status==="complete")state.completedId=status.id;
      displayPipeline(status);
    }
    updateProfile();
  };
  const loadVideos=async()=>{
    const project=projectId(),old=ui.video.value;
    const token=runtime.beginLoad("analysis");
    state.analysisGeneration++;
    void refreshPreparationCount();
    loadHistory();
    if(!project){
      resetLog();
      clear(ui.video);ui.video.append(make("option","","Сначала выберите проект"));
      window.VolleyballEditor?.load("","");
      updateProfile();
      renderGraphSummary();
      return;
    }
    const catalog=window.VolleyballStudioProjectCatalog?
      await window.VolleyballStudioProjectCatalog():await api("/api/projects");
    const rows=Array.isArray(catalog.projects)?catalog.projects:[];
    if(state.tab!=="analysis"||project!==projectId()||
        !runtime.currentLoad("analysis",token))return;
    const current=rows.find(p=>p.id===project);
    const videos=Array.isArray(current?.videos)?
      current.videos.filter(name=>typeof name==="string"):[];
    clear(ui.video);
    if(!videos.length){
      const option=make("option","","Нет видео проекта");option.value="";ui.video.append(option);
    }
    for(const name of videos){
      // Linked originals have opaque internal IDs; show the actual filename.
      const recorded=current?.source_paths?.[name];
      const label=name.startsWith("linked_")&&typeof recorded==="string"?
        recorded.replace(/\\/g,"/").split("/").pop()||name:name;
      const item=make("option","",label);item.value=name;ui.video.append(item);
    }
    const savedVideo=restoreAnalysisSettings(project);
    const selected=$("studio-inference")?.value||"";
    let chainVideo="";
    try{
      const scope=JSON.parse(selected);
      if(Array.isArray(scope)&&scope[1]==="fusion"&&videos.includes(scope[0]))
        chainVideo=scope[0];
    }catch{}
    ui.video.value=chainVideo||(
      state.formProject===project&&videos.includes(old)?old:
      videos.includes(savedVideo)?savedVideo:
      videos[0]||"");
    state.formProject=project;
    void refreshPreparationCount();
    restoreAnalysisSettings(project,ui.video.value);
    window.VolleyballEditor?.load(project,ui.video.value,true);
    updateProfile();
    renderGraphSummary();
    await restorePipeline();
  };
  const requireAnalysisCourts=async(project,options)=>{
    for(const option of options){
      const edit=await get("/api/video-edit",{project_id:project,video:option.value});
      if(!Array.isArray(edit.court)||edit.court.length!==4)
        throw Error("Сохраните разметку четырёх углов площадки: "+(option.textContent||option.value));
    }
  };
  const launchPipeline=async(mode="full")=>{
    if(state.pipelineId||state.starting)return;
    const project=projectId(),video=ui.video.value;
    if(!project||!video){saveMessage("Выберите проект и исходное видео.",true);return;}
    const source=mode==="post"?selectedGpuSource():"";
    let sourceLaunch="";
    if(mode==="post"){
      try{
        const tuple=JSON.parse($("studio-inference")?.value||"");
        if(Array.isArray(tuple)&&tuple[1]==="launch"&&/^[a-f0-9]{32}$/.test(tuple[2]))sourceLaunch=tuple[2];
      }catch{}
    }
    if(mode!=="post"&&window.VolleyballEditor?.hasUnsavedChanges?.(project,video)){
      saveMessage("Сохраните начало и конец отрезка перед запуском анализа.",true);
      return;
    }
    if(mode!=="post"&&window.VolleyballEditor?.isLoading?.(project,video)){
      saveMessage("Настройки отрезка этого видео ещё загружаются.",true);
      return;
    }
    if(mode==="post"&&!source){
      saveMessage("Для постобработки выберите объединённый GPU-анализ в шапке.",true);
      return;
    }
    state.starting=true;updateProfile();
    try{
      const payload={project_id:project,video,mode,client_request_id:requestId()};
      if(mode!=="post")payload.gpu=gpuProfile();
      payload.post=postProfile();
      if(mode==="post")payload.source_analysis_id=source;
      const allVideos=(mode==="full"||mode==="post"&&sourceLaunch)&&Array.from(ui.video.options||[]).filter(option=>option.value).length>1;
      if(allVideos&&sourceLaunch)payload.source_launch_id=sourceLaunch;
      const selectedOptions=Array.from(ui.video.options||[]).filter(option=>option.value&&(allVideos||option.value===video));
      await requireAnalysisCourts(project,selectedOptions);
      if(project!==projectId()||video!==ui.video.value)return;
      if(allVideos){
        saveAnalysisSettings();
        const profiles=Object.create(null);
        try{
          for(const option of Array.from(ui.video.options||[]).filter(item=>item.value)){
            restoreAnalysisSettings(project,option.value);
            profiles[option.value]={...(mode==="post"?{}:{gpu:gpuProfile()}),post:postProfile()};
          }
        }finally{restoreAnalysisSettings(project,video);}
        payload.video_profiles=profiles;
      }
      const response=await startWithRecovery(payload,allVideos);
      if(response.schema!=="volley-studio-pipeline/1"||
          !/^[a-f0-9]{32}$/.test(String(response.id||"")))
        throw Error("Сервер не подтвердил создание анализа");
      recordHistoryRun(project,response.id);
      state.pipelineId=response.id;state.pipelineProject=project;state.pipelineQueue=String(response.queue_id||"");
      if(["queued","running","cancelling"].includes(response.status))
        window.dispatchEvent(new CustomEvent("volley:pipeline-status",{detail:response}));
      state.completionNotice=null;resetLog();ui.logPanel.open=true;
      state.latestPipeline=response;state.lastPipelineStatusAt=Date.now();state.pollErrors=0;
      renderHistory();
      loadHistory();
      ui.progress.value=0;state.stopRequested=false;
      saveMessage(mode==="gpu"?"Запущена 1 фаза: VBallNet → Rally Detector → Touch Detector → детектор игроков → Rally Roster → RTMPose.":
        mode==="post"?"Запущена 2 фаза для выбранного результата 1 фазы.":
        "Запущен полный анализ: VBallNet → "+(window.VolleyballPersonDetector?.label||"детектор игроков + RTMPose")+" → CPU.");
      stopPipelinePolling();
      await pollPipeline();
      if(state.pipelineId)state.pipelineTimer=setInterval(pollPipeline,1800);
    }catch(e){saveMessage(String(e.message||e),true);failure(e);}
    finally{state.starting=false;updateProfile();}
  };
  const cancelPipeline=async()=>{
    if(!state.pipelineId)return;
    if(state.stopRequested)return;
    state.stopRequested=true;updateProfile();
    try{
      await post("/api/studio/pipeline/cancel",{
        project_id:state.pipelineProject,id:state.pipelineId
      });
      saveMessage("Запрошена отмена. Ожидаем остановки текущего GPU/CPU-вызова.");
    }catch(e){state.stopRequested=false;updateProfile();saveMessage(String(e.message||e),true);}
  };
  const resetProfile=()=>{
    for(const input of allProfileFields())applyFieldValue(input,input.dataset.default);
    saveAnalysisSettings();
    updateProfile();
  };
  const renderSidebarPlayers=()=>{
    const sidebar=$("studio-players-sidebar-list");
    if(!sidebar)return;
    clear(sidebar);
    const rows=[...state.players].filter(p=>
      typeof p.id==="string"&&typeof p.name==="string"&&state.projectMemberIds.has(p.id)
    ).sort((a,b)=>String(a.name).localeCompare(String(b.name),"ru"));
    if(!rows.length){
      sidebar.append(make("div","players-sidebar-empty","В проект пока не добавлены игроки."));
      return;
    }
    for(const player of rows){
      const card=make("article","players-side-card");
      const avatar=make("div","players-side-avatar");
      const count=Number.isSafeInteger(player.saved_photo_count)&&
        player.saved_photo_count>=0?player.saved_photo_count:0;
      const refId=player.cover_reference_id;
      const cover=state.trackCovers.get(player.id);
      const saved=typeof refId==="string"&&/^[a-f0-9]{24}$/.test(refId);
      const url=saved?"/api/players/library/photo?"+new URLSearchParams({
        player_id:player.id,reference_id:refId
      }):cover?"/api/players/native/track-photo?"+new URLSearchParams(cover):null;
      if(url){
        const img=make("img");img.loading="eager";img.decoding="async";
        img.alt=(saved?"Сохранённое фото ":"Кадр привязанного Track ID ")+player.name;
        img.title=saved?"Сохранённый фотоэталон":
          "Кадр подтверждённого Track ID, ещё не сохранённый фотоэталон";
        img.src=url;
        img.addEventListener("error",()=>{
          img.remove();avatar.textContent=player.name.slice(0,1).toUpperCase();
        });
        avatar.append(img);
      }else avatar.textContent=player.name.slice(0,1).toUpperCase();
      const meta=make("div","players-side-meta");
      const nameNode=make("strong","",player.name);nameNode.setAttribute("translate","no");
      meta.append(nameNode,
        make("small","",count+" сохранённых фото"+(state.playerTrackCounts?
          " · "+(state.playerTrackCounts[player.id]||0)+" привязанных ID":"")),
        make("span","players-side-membership"+
          (state.projectMemberIds.has(player.id)?" is-linked":""),
          state.projectMemberIds.has(player.id)?"В проекте":"В библиотеке"));
      const remove=make("button","players-side-remove","−");
      remove.type="button";
      remove.setAttribute("aria-label","Удалить "+player.name+" из проекта");
      remove.title="Удалить из проекта (фото останутся в библиотеке)";
      const selectPlayer=make("button","players-side-select");
      selectPlayer.type="button";
      selectPlayer.ariaLabel="Показать привязанные Track ID игрока "+player.name;
      selectPlayer.addEventListener("click",()=>window.dispatchEvent(
        new CustomEvent("volley:player-gallery-select",{
          detail:{project_id:projectId(),player_id:player.id,name:player.name}
        })));
      remove.addEventListener("click",()=>{
        if(window.confirm(uiText("Удалить игрока")+" «"+player.name+"» "+uiText("из проекта? Фото останутся в библиотеке.")))
          window.dispatchEvent(new CustomEvent("volley:remove-project-player",{
            detail:{project_id:projectId(),player_id:player.id}
          }));
      });
      card.append(avatar,meta,remove,selectPlayer);
      sidebar.append(card);
    }
  };
  const renderPlayers=()=>{
    clear(ui.playerList);
    renderSidebarPlayers();
    ui.playerCount.textContent=String(state.players.length)+" записей";
    if(!state.players.length){
      ui.playerList.append(make("div","empty-state","В библиотеке пока нет игроков."));
      return;
    }
    const rows=[...state.players].sort((a,b)=>
      String(a.name||"").localeCompare(String(b.name||""),"ru"));
    for(const player of rows){
      if(typeof player.id!=="string"||typeof player.name!=="string")continue;
      const row=make("article","player-row");
      row.append(make("div","player-avatar",player.name.slice(0,1).toUpperCase()));
      const meta=make("div","player-meta");
      const nameNode=make("strong","",player.name);nameNode.setAttribute("translate","no");
      meta.append(nameNode,
        make("small","","ID "+player.id+" · "+
          (Number.isSafeInteger(player.saved_photo_count)?
            player.saved_photo_count:0)+" сохранённых фото · "+
          (state.projectMemberIds.has(player.id)?"в проекте":"не в проекте")));
      const edit=make("button","secondary","Переименовать");edit.type="button";
      edit.addEventListener("click",()=>{
        edit.disabled=true;
        const form=make("form","player-edit");
        const input=make("input");input.type="text";
        input.maxLength=80;input.required=true;input.value=player.name;
        input.setAttribute("aria-label","Новое имя игрока");
        const save=make("button","primary","Сохранить");save.type="submit";
        const cancel=make("button","secondary","Отмена");cancel.type="button";
        cancel.addEventListener("click",()=>form.remove());
        form.addEventListener("submit",async event=>{
          event.preventDefault();
          if(state.mutating)return;
          state.mutating=true;save.disabled=true;
          try{
            const result=await post("/api/players/library/native",{
              action:"rename",player_id:player.id,
              name:input.value,expected_revision:state.revision
            });
            state.playerGeneration++;state.playersLoading=null;
            state.revision=String(result.revision);
            state.players=Array.isArray(result.players)?result.players:[];
            renderPlayers();announce("Имя игрока сохранено.");
            window.dispatchEvent(new Event("volley:player-library-updated"));
          }catch(e){
            failure(e);
            await loadPlayers().catch(failure);
          }finally{state.mutating=false;}
        });
        form.append(input,save,cancel);row.append(form);input.focus();
      });
      const remove=make("button","secondary player-delete","Удалить");
      remove.type="button";
      remove.title="Исключить из активной библиотеки; исторические фото и привязки сохранятся";
      remove.addEventListener("click",async()=>{
        if(state.mutating)return;
        if(!window.confirm(uiText("Удалить игрока")+" «"+player.name+"» "+uiText("из активной библиотеки? Исторические фото и привязки сохранятся.")))return;
        state.mutating=true;remove.disabled=true;edit.disabled=true;
        try{
          const result=await post("/api/players/library/native",{
            action:"delete",player_id:player.id,
            expected_revision:state.revision
          });
          state.revision=String(result.revision);
          state.players=Array.isArray(result.players)?result.players:[];
          renderPlayers();announce("Игрок исключён из активной библиотеки.");
          window.dispatchEvent(new Event("volley:player-library-updated"));
        }catch(e){
          failure(e);
          await loadPlayers().catch(failure);
        }finally{state.mutating=false;}
      });
      const actions=make("div","player-library-actions");
      actions.append(edit,remove);
      row.append(meta,actions);
      ui.playerList.append(row);
    }
  };
  const loadPlayers=(force=false)=>{
    if(state.playersLoading&&!force)return state.playersLoading;
    const token=++state.playerGeneration;
    if(!state.playersLoaded)
      ui.playerList.replaceChildren(make("div","empty-state","Загрузка библиотеки игроков…"));
    const work=post("/api/players/library/native",{action:"read"}).then(result=>{
      if(token!==state.playerGeneration)return;
      state.players=Array.isArray(result.players)?result.players:[];
      state.revision=String(result.revision||"absent");
      state.playersLoaded=true;
      renderPlayers();
    }).finally(()=>{
      if(state.playersLoading===work)state.playersLoading=null;
    });
    state.playersLoading=work;
    return work;
  };
  ui.playerForm.addEventListener("submit",async event=>{
    event.preventDefault();
    if(state.mutating)return;
    const name=ui.playerName.value.trim();
    if(!name)return;
    state.mutating=true;
    try{
      const result=await post("/api/players/library/native",{
        action:"create",name,expected_revision:state.revision
      });
      state.playerGeneration++;state.playersLoading=null;
      state.players=Array.isArray(result.players)?result.players:[];
      state.revision=String(result.revision);
      ui.playerName.value="";
      renderPlayers();announce("Игрок добавлен в библиотеку студии.");
      window.dispatchEvent(new Event("volley:player-library-updated"));
    }catch(e){
      failure(e);
      await loadPlayers().catch(failure);
    }finally{state.mutating=false;}
  });
  ui.playerRefresh.addEventListener("click",()=>loadPlayers(true).catch(failure));
  for(const field of allProfileFields())field.addEventListener(field.tagName==="SELECT"||field.type==="checkbox"?"change":"input",()=>{
    updateProfile();saveAnalysisSettings();
    renderGraphSummary();
  });
  ui.reset.addEventListener("click",event=>{event.preventDefault();resetProfile();});
  ui.start.addEventListener("click",()=>state.pipelineId?cancelPipeline():launchPipeline());
  ui.gpuOnly.addEventListener("click",()=>launchPipeline("gpu"));
  ui.postOnly.addEventListener("click",()=>launchPipeline("post"));
  ui.video.addEventListener("change",()=>{
    restoreAnalysisSettings(projectId(),ui.video.value);
    saveAnalysisSettings();
    window.VolleyballEditor?.load(projectId(),ui.video.value);
    updateProfile();
    renderGraphSummary();
  });
  updateProfile();
  window.addEventListener("volley:postprocessing-change",event=>{
    if(event.detail?.project_id===projectId())syncCompletionNotice();
  });
  window.addEventListener("volley:chain-change",event=>{
    const detail=event.detail||{};
    if(detail.project_id!==projectId()||state.tab!=="analysis")return;
    // Clearing the last GPU analysis must immediately disable CPU postprocessing.
    if([...ui.video.options].some(option=>option.value===detail.video)&&
        ui.video.value!==detail.video){
      ui.video.value=detail.video;
      restoreAnalysisSettings(projectId(),ui.video.value);
      saveAnalysisSettings();
      window.VolleyballEditor?.load(projectId(),ui.video.value);
      renderGraphSummary();
    }
    updateProfile();
  });
  window.addEventListener("volley:track-photo-covers",event=>{
    const detail=event.detail||{};
    if(detail.project_id!==projectId())return;
    const scope=[detail.project_id,detail.video,detail.replay_id].join("/");
    state.playerTrackCounts=detail.player_track_counts&&typeof detail.player_track_counts==="object"?
      detail.player_track_counts:null;
    if(state.trackCoverScope!==scope){
      state.trackCoverScope=scope;
      state.trackCovers.clear();
    }
    for(const row of Array.isArray(detail.tracks)?detail.tracks:[]){
      if(typeof row.player_id==="string"&&Number.isSafeInteger(row.track_id)&&
        row.track_id>0&&!state.trackCovers.has(row.player_id)){
        state.trackCovers.set(row.player_id,{
          project_id:detail.project_id,video:detail.video,
          replay_id:detail.replay_id,track_id:String(row.track_id)
        });
      }
    }
    renderSidebarPlayers();
  });
  window.addEventListener("volley:roster-updated",event=>{
    const detail=event.detail||{};
    if(detail.project_id!==projectId())return;
    state.projectMemberIds=new Set(Array.isArray(detail.player_ids)?
      detail.player_ids:[]);
    renderSidebarPlayers();
    if(state.playersLoaded)renderPlayers();
  });
  window.addEventListener("volley:player-library-updated",()=>{
    if(!state.mutating)loadPlayers(true).catch(failure);
  });
  window.addEventListener("volley:player-photo-saved",()=>{
    loadPlayers(true).catch(failure);
  });
  window.addEventListener("volley:project-ready",()=>{
    const project=projectId();
    if(state.historyProject!==project){
      state.historyEpoch++;
      state.historyProject=project;
      state.historyRows=[];
      state.historyOffset=0;
      ui.historyMore.classList.add("hidden");
      state.completionNotice=null;
      ui.progress.value=0;
      saveMessage("Готово к новому запуску.");
      state.lastPipelineStatusAt=null;
    }
    if(state.latestPipeline?.project_id!==project)state.latestPipeline=null;
    renderHistory();
    if(state.playersProject!==project){
      state.playersProject=project;
      state.projectMemberIds=new Set();
      state.trackCovers.clear();state.trackCoverScope="";state.playerTrackCounts=null;
      renderSidebarPlayers();
      loadPlayers(true).catch(failure);
    }else if(!state.playersLoaded)loadPlayers().catch(failure);
    resetLog();
    state.analysisGeneration++;
    if(state.tab==="analysis")loadVideos().catch(failure);
  });
  for(const nav of document.querySelectorAll("[data-studio-tab]")){
    nav.addEventListener("click",event=>{
      event.preventDefault();
      const requested=nav.dataset.studioTab;
      runtime.ready.then(()=>{
        switchTab(requested);
        history.replaceState(null,"","#"+runtime.tabs[runtime.get("tab")]);
      }).catch(failure);
    });
  }
  const initialTab=location.hash.slice(1);
  renderTab(runtime.tabs.includes(initialTab)?initialTab:runtime.tabs[0]);
  window.addEventListener("hashchange",()=>{
    runtime.ready.then(()=>switchTab(location.hash.slice(1))).catch(failure);
  });
  runtime.ready.then(()=>switchTab(location.hash.slice(1))).catch(failure);
})();
