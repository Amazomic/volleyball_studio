"use strict";
// Independent Quick Reel. Only the server chooses original paths and source IDs.
(() => {
  const el=id=>document.getElementById(id);
  const ui={
    drop:el("studio-quick-drop"),
    files:el("studio-quick-files"),sources:el("studio-quick-sources"),
    music:el("studio-quick-music"),musicDrop:el("studio-quick-music-drop"),musicName:el("studio-quick-music-name"),
    start:el("studio-quick-start"),
    cancel:el("studio-quick-cancel"),
    progress:el("studio-quick-progress"),percent:el("studio-quick-percent"),
    status:el("studio-quick-status"),
    videos:el("studio-quick-videos"),download:el("studio-quick-download"),
    elapsed:el("studio-quick-elapsed"),preview:el("studio-quick-preview"),result:el("studio-quick-result"),
    error:el("studio-quick-error"),launch:el("studio-quick-open")
  };
  const s={sources:[],musicFile:null,jobId:"",active:false,busy:false,polling:false,
    timer:null,cancelRequested:false,transfer:null,elapsedBase:null,elapsedAt:0,elapsedRunning:false,previewUrl:""};
  const valid=id=>typeof id==="string"&&/^[a-f0-9]{32}$/.test(id);
  const make=(tag,text)=>{const n=document.createElement(tag);n.textContent=String(text);return n;};
  const api=async(url,options={})=>{
    const response=await window.VolleyballStudioActivity.fetch(url,{cache:"no-store",credentials:"same-origin",...options});
    const data=await response.json().catch(()=>({}));
    if(!response.ok)throw Error(typeof data.error==="string"?data.error:"HTTP "+response.status);
    return data;
  };
  const post=(url,data)=>api(url,{method:"POST",headers:{"Content-Type":"application/json"},
    body:JSON.stringify(data)});
  const msg=error=>error instanceof Error?error.message:String(error);
  const note=(text,error=false)=>{
    ui.status.textContent=text;ui.error.textContent=error?text:"";
    ui.error.classList.toggle("hidden",!error);
  };
  const stop=()=>{if(s.timer!==null)clearInterval(s.timer);s.timer=null;};
  const controls=()=>{
    const blocked=s.busy||s.active;
    ui.start.disabled=blocked||!s.sources.length||!s.musicFile;
    for(const list of [ui.sources,ui.musicName]){
      for(const button of list.querySelectorAll(".quick-source-remove"))button.disabled=blocked;
    }
    ui.files.disabled=blocked;ui.music.disabled=blocked;
    ui.drop.setAttribute("aria-disabled",blocked?"true":"false");
    ui.musicDrop.setAttribute("aria-disabled",blocked?"true":"false");
    ui.cancel.classList.toggle("hidden",!s.active&&!s.transfer);
    ui.cancel.disabled=s.cancelRequested;
  };
  const fileRow=(name,size,removeLabel,onRemove)=>{
    const li=document.createElement("li"),row=document.createElement("div");
    row.className="quick-source-row";
    const label=make("span",name+" · "+size);
    label.setAttribute("title",name);
    const button=make("button","×");
    button.type="button";button.className="quick-source-remove";
    button.setAttribute("aria-label",removeLabel);
    button.setAttribute("title",removeLabel);
    button.addEventListener("click",onRemove);
    row.append(label,button);li.append(row);
    return li;
  };
  const renderSources=()=>{
    ui.sources.replaceChildren();
    for(const item of s.sources){
      ui.sources.append(fileRow(item.name,Number(item.size_gb||0).toFixed(2)+" ГБ","Удалить видео",()=>removeSource(item.id)));
    }
    controls();
  };
  const addSources=items=>{
    if(!Array.isArray(items)||items.some(row=>!valid(row.id)||
      typeof row.name!=="string"||typeof row.size_gb!=="number"))
      throw Error("Некорректные данные выбранных видео");
    if(s.sources.length+items.length>30)throw Error("Максимум 30 видео");
    const ids=new Set(s.sources.map(row=>row.id));
    for(const row of items){if(ids.has(row.id))throw Error("Повторный ID видео");ids.add(row.id);}
    s.sources.push(...items);renderSources();
    if(items.length)note("Выбрано "+s.sources.length+" видео. Добавьте музыку и запустите рилс.");
  };
  const openFilePicker=async()=>{
    if(s.busy||s.active)return;
    s.busy=true;controls();
    try{
      const result=await post("/api/quick-reel/native/pick",{});
      addSources(result.videos);
    }catch(error){note("Выбор видео: "+msg(error),true);}
    finally{s.busy=false;controls();}
  };
  const mediaKindMatches=(type,kind)=>!String(type||"").toLowerCase().startsWith(kind==="video"?"audio/":"video/");
  const supportedFile=(file,kind)=>mediaKindMatches(file.type,kind)&&(kind==="video"?/\.(mp4|mov|mkv|avi|webm|m4v|mts)$/i:/\.(mp3|wav|m4a|flac|aac|ogg|opus)$/i).test(file.name);
  const dragOver=(event,zone,kind)=>{
    event.preventDefault();
    const transfer=event.dataTransfer,items=Array.from(transfer?.items||[]);
    const allowed=!s.active&&!s.busy&&(!items.length||items.every(item=>item.kind==="file"&&mediaKindMatches(item.type,kind)));
    if(transfer)transfer.dropEffect=allowed?"copy":"none";
    zone.classList.toggle("drag-over",allowed);
  };
  const browserFiles=async(list)=>{
    if(s.busy||s.active)return;
    const files=[...list].filter(Boolean);
    if(!files.length)return;
    if(files.some(file=>!supportedFile(file,"video"))){note("В этот блок можно добавлять только видео: MP4, MOV, MKV, AVI, WEBM, M4V, MTS.",true);return;}
    if(s.sources.length+files.length>30){note("Максимум 30 видео.",true);return;}
    if(files.some(file=>file.size<=0||file.size>window.VolleyballUpload.maxVideoBytes)){
      note("Размер видео: от 1 байта до 32 ГиБ.",true);
      return;
    }
    s.busy=true;controls();
    try{
      for(let index=0;index<files.length;index++){
        const file=files[index];
        note("Копирование видео "+(index+1)+"/"+files.length+": "+file.name);
        s.transfer=window.VolleyballUpload.start("/api/quick-reel/native/upload",file,{
          progress:percent=>{
            note("Загрузка "+(index+1)+"/"+files.length+": "+file.name+" · "+(percent===null?"…":percent+"%"));
            if(percent!==null){ui.progress.value=percent;ui.percent.textContent=percent+"%";}
          }
        });
        controls();
        const result=await s.transfer.promise;
        s.transfer=null;
        addSources(result.videos);
      }
      note("Видео добавлены в изолированное хранилище. Исходники не изменены.");
    }catch(e){note("Загрузка видео: "+msg(e),true);}
    finally{s.transfer=null;s.busy=false;ui.files.value="";controls();}
  };
  const selectMusic=list=>{
    if(s.busy||s.active)return;
    const files=[...list].filter(Boolean);
    if(!files.length)return;
    if(files.length!==1){note("Выберите один аудиофайл.",true);return;}
    const file=files[0];
    if(!supportedFile(file,"audio")){
      note("В этот блок можно добавлять только аудио: MP3, WAV, M4A, FLAC, AAC, OGG, OPUS.",true);return;
    }
    if(!file.size||file.size>90*1024*1024){note("Музыка: от 1 байта до 90 МиБ",true);return;}
    s.musicFile=file;
    const size=file.size>=1e6?(file.size/1e6).toFixed(2)+" МБ":file.size>=1e3?(file.size/1e3).toFixed(2)+" КБ":file.size+" Б";
    ui.musicName.replaceChildren(fileRow(file.name,size,"Удалить музыку",removeMusic));
    note("Музыка выбрана.");
    controls();
  };
  const uploadMusic=async()=>{
    const file=s.musicFile;
    if(!file)throw Error("Для Quick Reel нужна музыка");
    if(!file.size||file.size>90*1024*1024)throw Error("Музыка: от 1 байта до 90 МиБ");
    const form=new FormData();form.append("file",file,file.name);
    const result=await api("/api/montage/native/audio",{method:"POST",body:form});
    if(!/^track_[a-f0-9]{32}\.(mp3|m4a|wav|flac|aac|ogg|opus)$/.test(result.audio_file||""))
      throw Error("Некорректное подтверждение загруженной музыки");
    return result.audio_file;
  };

  const updateElapsed=()=>{
    const seconds=s.elapsedBase===null?null:Math.floor(s.elapsedBase+(s.elapsedRunning?Math.max(0,Date.now()-s.elapsedAt)/1000:0));
    ui.elapsed.textContent=seconds===null?"—":[Math.floor(seconds/3600),Math.floor(seconds/60)%60,seconds%60].map(n=>String(n).padStart(2,"0")).join(":");
  };
  const showResult=url=>{
    if(s.previewUrl!==url){
      if(s.previewUrl){ui.preview.pause();ui.preview.removeAttribute("src");ui.preview.load();}
      if(url)ui.preview.src=url;
      s.previewUrl=url;
    }
    ui.result.classList.toggle("hidden",!url);
    ui.download.classList.toggle("hidden",!url);
    if(url)ui.download.href=url;
    else ui.download.removeAttribute("href");
  };
  const renderStatus=result=>{
    const progress=Math.max(0,Math.min(100,Number(result.progress)||0));
    ui.progress.value=progress;ui.percent.textContent=progress.toFixed(1)+"%";
    const stage=String(result.stage||"Ожидание запуска");
    ui.videos.replaceChildren();
    for(const item of Array.isArray(result.videos)?result.videos:[]){
      const fraction=Number(item.gpu_percent??item.progress);
      const amount=Number.isFinite(fraction)?" · "+Math.max(0,Math.min(100,fraction)).toFixed(0)+"%":"";
      ui.videos.append(make("li",String(item.video||"Видео")+": "+
        String(item.model||item.state||"ожидание")+amount));
    }
    const status=String(result.status||"idle");
    s.elapsedRunning=status==="queued"||status==="running";
    s.elapsedBase=typeof result.elapsed_sec==="number"&&Number.isFinite(result.elapsed_sec)&&result.elapsed_sec>=0?result.elapsed_sec:status==="idle"||status==="queued"?0:null;
    s.elapsedAt=Date.now();updateElapsed();
    const summary=status==="complete"?"готово":
      status==="running"?(progress.toFixed(0)+"% · "+stage):
      status==="queued"?"в очереди":status==="failed"?"ошибка":
      status==="cancelled"?"отменён":status==="interrupted"?"прерван":"ожидание";
    ui.launch.dataset.reelState=status;
    const label=status==="idle"?"Создать быстрый рилс":
      "Быстрый рилс: "+summary+". Открыть";
    ui.launch.setAttribute("aria-label",label);
    ui.launch.setAttribute("title",label);
    if(status==="queued"||status==="running"){
      window.VolleyballTasks?.set("quick",{label:"Быстрый рилс",stage,progress});
    }else window.VolleyballTasks?.clear("quick");
    if(status==="complete"){
      if(valid(result.id)&&result.output?.file==="quick_reel.mp4"&&
        result.output?.native_original_clips_verified===true&&
        result.output?.mp4_quality?.has_audio===true){
        showResult("/api/quick-reel/native/media?"+new URLSearchParams({id:result.id}).toString());
        if(s.jobId!==result.id||s.active)window.dispatchEvent(new CustomEvent("volley:quick-reel-complete"));
        const shortage=Number(result.output?.shortage_sec??0);
        note(shortage>0.04
          ? `Quick Reel готов. Розыгрышей не хватило на всю музыку (${shortage.toFixed(1)} с). Скачайте MP4.`
          : "Quick Reel готов. Скачайте проверенный MP4.");
      }else{showResult("");note("Готовый MP4 не прошёл проверку качества.",true);}
    }else{
      showResult("");
      if(status==="failed"||status==="interrupted")
        note(stage+". "+String(result.error||"Обработка не завершена"),true);
      else if(status==="cancelled")note("Quick Reel отменён. MP4 не опубликован.");
      else note(status==="idle"?"Выберите видео и музыку.":stage+
        (s.cancelRequested?" · отмена запрошена":""));
    }
    s.jobId=valid(result.id)?result.id:"";
    s.active=status==="queued"||status==="running";
    if(!s.active)s.cancelRequested=false;
    controls();
    if(s.active)ensurePolling();
    if(!s.active)stop();
  };
  const ensurePolling=()=>{
    if(s.timer===null)s.timer=setInterval(()=>{
      updateElapsed();
      return poll().catch(e=>note("Ошибка обновления: "+msg(e),true));
    },1000);
  };
  const poll=async()=>{
    if(s.polling)return;
    s.polling=true;controls();
    try{
      const requested=s.active?s.jobId:"";
      const path="/api/quick-reel/native/status"+
        (requested?"?"+new URLSearchParams({id:requested}):"");
      const result=await api(path);
      if(requested&&result.id!==requested)throw Error("Статус другого рилса");
      renderStatus(result);
    }catch(error){ensurePolling();throw error;}
    finally{s.polling=false;controls();}
  };
  const start=async()=>{
    if(s.busy||s.active||!s.sources.length||!s.musicFile)return;
    s.busy=true;controls();note("Загрузка музыки и запуск свежего GPU/CPU анализа…");
    window.VolleyballTasks?.set("quick",{label:"Быстрый рилс",
      stage:"Подготовка и загрузка музыки",progress:null});
    try{
      const audio_file=await uploadMusic();
      const result=await post("/api/quick-reel/native/start",{
        selection_ids:s.sources.map(row=>row.id),audio_file
      });
      if(!valid(result.id)||result.status!=="queued")
        throw Error("Сервер не подтвердил запуск");
      s.jobId=result.id;s.cancelRequested=false;
      renderStatus({id:result.id,status:"queued",stage_index:0,
        stage:"Ожидание подготовки",progress:0});
      await poll();
    }catch(e){window.VolleyballTasks?.clear("quick");
      note("Запуск Quick Reel: "+msg(e),true);}
    finally{s.busy=false;controls();}
  };
  const cancel=async()=>{
    if(s.transfer){s.transfer.abort();return;}
    if(!s.active||!valid(s.jobId)||s.cancelRequested)return;
    s.cancelRequested=true;controls();
    try{
      const result=await post("/api/quick-reel/native/cancel",{id:s.jobId});
      if(result.id!==s.jobId||result.cancel_requested!==true)
        throw Error("Сервер не подтвердил отмену");
      note("Отмена запрошена. Останавливается активный GPU/FFmpeg-процесс.");
      await poll();
    }catch(e){s.cancelRequested=false;note("Отмена: "+msg(e),true);}
    finally{controls();}
  };
  ui.drop.addEventListener("click",openFilePicker);
  ui.drop.addEventListener("keydown",e=>{
    if(e.key==="Enter"||e.key===" "){e.preventDefault();openFilePicker();}
  });
  ui.drop.addEventListener("dragover",e=>dragOver(e,ui.drop,"video"));
  ui.drop.addEventListener("dragleave",()=>ui.drop.classList.remove("drag-over"));
  ui.drop.addEventListener("drop",e=>{
    e.preventDefault();ui.drop.classList.remove("drag-over");
    browserFiles(e.dataTransfer?.files||[]).catch(error=>note(msg(error),true));
  });
  ui.files.addEventListener("change",()=>{
    const files=Array.from(ui.files.files||[]);ui.files.value="";
    browserFiles(files).catch(error=>note(msg(error),true));
  });
  const removeSource=async id=>{
    if(s.busy||s.active||!s.sources.some(row=>row.id===id))return;
    s.busy=true;controls();
    try{
      const result=await post("/api/quick-reel/native/release",{selection_ids:[id]});
      if(result.released!==1)throw Error("Не все временные файлы освобождены");
      s.sources=s.sources.filter(row=>row.id!==id);renderSources();
      note(s.sources.length?"Выбрано "+s.sources.length+" видео. Добавьте музыку и запустите рилс.":"Выберите видео и музыку.");
    }catch(error){note("Удаление видео: "+msg(error),true);}
    finally{s.busy=false;controls();}
  };
  const removeMusic=()=>{
    if(s.busy||s.active||!s.musicFile)return;
    s.musicFile=null;ui.music.value="";ui.musicName.replaceChildren();
    note("Выберите музыку для рилса.");
    controls();
  };
  const openMusicPicker=()=>{if(!s.busy&&!s.active)ui.music.click();};
  ui.musicDrop.addEventListener("click",openMusicPicker);
  ui.musicDrop.addEventListener("keydown",e=>{
    if(e.key==="Enter"||e.key===" "){e.preventDefault();openMusicPicker();}
  });
  ui.musicDrop.addEventListener("dragover",e=>dragOver(e,ui.musicDrop,"audio"));
  ui.musicDrop.addEventListener("dragleave",()=>ui.musicDrop.classList.remove("drag-over"));
  ui.musicDrop.addEventListener("drop",e=>{
    e.preventDefault();ui.musicDrop.classList.remove("drag-over");
    selectMusic(e.dataTransfer?.files||[]);
  });
  ui.music.addEventListener("change",()=>{
    selectMusic(ui.music.files||[]);
    ui.music.value="";
  });
  ui.start.addEventListener("click",start);
  ui.cancel.addEventListener("click",cancel);
  ui.launch.addEventListener("click",()=>{if(!s.active)poll().catch(e=>note(msg(e),true));});
  renderSources();
  poll().catch(e=>note("Quick Reel недоступен: "+msg(e),true));
})();