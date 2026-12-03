"use strict";
(()=>{
  const pending=new Map(),bypass=new WeakSet(),busy=new WeakMap();
  const original=(project,video)=>"/api/video-source?"+new URLSearchParams({project_id:project,video});
  const request=async(path,options={})=>{
    const response=await window.VolleyballStudioActivity.fetch(path,{
      cache:"no-store",credentials:"same-origin",...options
    });
    const data=await response.json();
    if(!response.ok)throw Error(data.error||data.message||"HTTP "+response.status);
    return data;
  };
  const primary=async(project,video)=>{
    const result=await request("/api/video-primary-preview?"+new URLSearchParams({project_id:project,video}));
    if(result.state!=="ready")return null;
    if(result.project_id!==project||result.video!==video||typeof result.media_url!=="string"||
       !result.media_url.startsWith("/api/video-primary-preview?"))throw Error("Некорректный предпросмотр видео");
    return result.media_url;
  };
  const warmLoads=new WeakMap(),warmLookups=new WeakMap();
  const releaseWarm=video=>{
    warmLookups.delete(video);
    const current=warmLoads.get(video);
    if(!current)return;
    warmLoads.delete(video);
    current.media.pause();
    current.media.removeAttribute("src");
    current.media.load();
  };
  const warm=(video,seek,source=video.getAttribute("src"))=>{
    if(!source||!Number.isFinite(seek)||seek<0){releaseWarm(video);return;}
    const url=new URL(source,location.href);
    if(url.origin!==location.origin||url.pathname!=="/api/video-primary-preview"||
       !/^[a-f0-9]{64}$/.test(url.searchParams.get("media_sha")||"")){
      releaseWarm(video);return;
    }
    for(let i=0;video.getAttribute("src")===source&&i<video.buffered.length;i++)
      if(video.buffered.start(i)<=seek&&video.buffered.end(i)>seek+0.5){
        releaseWarm(video);return;
      }
    const previous=warmLoads.get(video);
    if(previous?.source===source&&previous.seek===seek)return;
    releaseWarm(video);
    const media=document.createElement("video");
    const entry={media,source,seek};
    warmLoads.set(video,entry);
    media.muted=true;media.playsInline=true;media.preload="metadata";
    media.addEventListener("loadedmetadata",()=>{
      if(warmLoads.get(video)!==entry)return;
      media.preload="auto";
      try{media.currentTime=seek;}catch{releaseWarm(video);}
    },{once:true});
    media.addEventListener("error",()=>{
      if(warmLoads.get(video)===entry)releaseWarm(video);
    },{once:true});
    media.src=source;media.load();
  };
  const warmSource=(owner,project,name,seek)=>{
    if(!Number.isFinite(seek)||seek<0)return;
    const key=JSON.stringify([project,name,seek]);
    if(warmLookups.get(owner)?.key===key)return;
    const lookup={key};
    warmLookups.set(owner,lookup);
    primary(project,name).then(source=>{
      if(warmLookups.get(owner)!==lookup)return;
      if(source){warm(owner,seek,source);warmLookups.set(owner,lookup);}
      else warmLookups.delete(owner);
    }).catch(()=>{if(warmLookups.get(owner)===lookup)warmLookups.delete(owner);});
  };
  const handoffs=new WeakMap();
  const releaseHold=video=>{
    const entry=handoffs.get(video);
    if(!entry)return;
    handoffs.delete(video);
    clearTimeout(entry.timer);
    for(const type of ["loadeddata","seeked","playing"])video.removeEventListener(type,entry.ready);
    video.removeEventListener("error",entry.failed);
    entry.layer.remove();
  };
  const holdFrame=(video,project,name,seek)=>{
    if(!video.parentElement)return false;
    const previous=handoffs.get(video),warmed=warmLoads.get(video);
    const decoded=media=>media&&media.readyState>=2&&!media.seeking&&media.videoWidth>0;
    const target=warmed&&new URL(warmed.source,location.href);
    const exact=target&&target.searchParams.get("project_id")===project&&
      target.searchParams.get("video")===name&&Math.abs(warmed.seek-seek)<0.1&&
      decoded(warmed.media)&&Math.abs(warmed.media.currentTime-seek)<0.15;
    const frame=exact?warmed.media:decoded(video)?video:previous?.canvas;
    const width=frame?.videoWidth||frame?.width||0,height=frame?.videoHeight||frame?.height||0;
    const layer=document.createElement("div"),canvas=document.createElement("canvas");
    layer.className="studio-preview-handoff";
    let captured=false;
    if(width>0&&height>0){
      const scale=Math.min(1,1280/width);
      canvas.width=Math.round(width*scale);canvas.height=Math.round(height*scale);
      try{canvas.getContext("2d").drawImage(frame,0,0,canvas.width,canvas.height);captured=true;}catch{}
      if(captured){canvas.setAttribute("aria-hidden","true");layer.append(canvas);}
    }
    const label=document.createElement("span");
    label.textContent="Загрузка розыгрыша…";label.setAttribute("role","status");
    layer.append(label);
    releaseHold(video);
    const oldSource=video.getAttribute("src");
    const isNew=()=>{
      const src=video.getAttribute("src");
      return src&&src!==oldSource&&(!video.currentSrc||
        new URL(src,location.href).href===new URL(video.currentSrc,location.href).href);
    };
    const entry={layer,canvas:captured?canvas:null,ready:()=>{
      if(handoffs.get(video)===entry&&isNew()&&decoded(video))releaseHold(video);
    },failed:()=>{
      if(handoffs.get(video)===entry&&isNew())releaseHold(video);
    }};
    handoffs.set(video,entry);
    video.parentElement.append(layer);
    for(const type of ["loadeddata","seeked","playing"])video.addEventListener(type,entry.ready);
    video.addEventListener("error",entry.failed);
    entry.timer=setTimeout(()=>{
      if(handoffs.get(video)!==entry)return;
      if(entry.canvas){entry.canvas.remove();entry.canvas=null;}
      label.textContent="Ожидание кадра видео…";
    },8000);
    return true;
  };
  const directLoads=new WeakMap();
  const direct=(video,source,{seek=0,autoplay=false,getSeek,getAutoplay}={})=>{
    releaseWarm(video);
    const token=Symbol("primary-load");
    directLoads.set(video,token);
    video.pause();
    video.addEventListener("loadedmetadata",()=>{
      if(directLoads.get(video)!==token||video.getAttribute("src")!==source)return;
      const position=getSeek?.()??seek;
      if(Number.isFinite(position)&&position>=0)
        video.currentTime=Number.isFinite(video.duration)&&video.duration>0?
          Math.min(position,Math.max(0,video.duration-0.05)):position;
      if(getAutoplay?.()??autoplay)video.play().catch(()=>{});
    },{once:true});
    video.src=source;video.load();
  };
  const inspectPrimary=async video=>{
    const src=video.getAttribute("src");
    if(!src)return;
    const url=new URL(src,location.href);
    if(url.origin!==location.origin||!["/api/video-media","/api/video-source"].includes(url.pathname))return;
    const project=url.searchParams.get("project_id"),name=url.searchParams.get("video");
    if(!project||!name)return;
    try{
      const media=await primary(project,name);
      if(media&&video.getAttribute("src")===src)
        direct(video,media,{seek:video.currentTime||0,autoplay:!video.paused});
    }catch(error){console.warn("Предпросмотр после анализа:",error.message);}
  };
  const primaryWatch=typeof MutationObserver==="function"?new MutationObserver(mutations=>{
    for(const row of mutations)if(row.target?.tagName==="VIDEO"&&row.attributeName==="src")inspectPrimary(row.target);
  }):null;
  primaryWatch?.observe(document.documentElement,{subtree:true,attributes:true,attributeFilter:["src"]});
  window.addEventListener("volley:pipeline-complete",()=>{
    for(const video of document.querySelectorAll("video"))inspectPrimary(video);
  });
  const probe=src=>new Promise(resolve=>{
    const video=document.createElement("video");
    video.muted=true;video.playsInline=true;video.preload="auto";
    let timer,done=false;
    const finish=code=>{
      if(done)return;done=true;clearTimeout(timer);
      video.removeEventListener("loadeddata",loaded);
      video.removeEventListener("error",failed);
      video.pause();video.removeAttribute("src");video.load();resolve(code);
    };
    const loaded=()=>{if(video.readyState>=2&&video.videoWidth>0)finish(0);};
    const failed=()=>finish(video.error?.code??null);
    video.addEventListener("loadeddata",loaded);video.addEventListener("error",failed);
    timer=setTimeout(()=>finish(null),10000);
    video.src=src;video.load();
  });
  const compatible=async(project,video,code,onProgress=()=>{})=>{
    let result=await request("/api/project-preparation/retry",{
      method:"POST",headers:{"Content-Type":"application/json"},
      body:JSON.stringify({project_id:project,video,browser_error_code:code})
    });
    for(;;){
      onProgress(result);
      if(result.state==="original")return null;
      if(result.state==="ready"){
        if(typeof result.media_url!=="string"||!result.media_url.startsWith("/api/video-media?"))
          throw Error("Некорректный адрес копии для просмотра");
        return result.media_url;
      }
      if(!["queued","preparing"].includes(result.state))
        throw Error(result.error||"Подготовка копии для просмотра остановлена");
      await new Promise(resolve=>setTimeout(resolve,1000));
      result=await request("/api/project-preparation?"+new URLSearchParams({
        project_id:project,video,purpose:"playback"
      }));
    }
  };
  const resolve=(project,video)=>{
    const src=original(project,video);
    if(pending.has(src))return pending.get(src);
    const work=(async()=>{
      const ready=await primary(project,video).catch(()=>null);
      if(ready)return ready;
      const code=await probe(src);
      if(code===0||code===null)return src;
      return await compatible(project,video,code)||src;
    })().finally(()=>pending.delete(src));
    pending.set(src,work);return work;
  };
  const notify=(video,result)=>window.dispatchEvent(new CustomEvent("volley:playback-status",{
    detail:{...result,video}
  }));
  document.addEventListener("error",event=>{
    const video=event.target;
    if(video?.tagName!=="VIDEO"||bypass.delete(video))return;
    const src=video.getAttribute("src");
    if(!src)return;
    const url=new URL(src,window.location.origin);
    if(url.origin!==window.location.origin||
      !["/api/video-source","/api/video-media"].includes(url.pathname)||
      url.searchParams.get("playback")==="compatible")return;
    if(video.currentSrc&&new URL(video.currentSrc,window.location.origin).href!==url.href)return;
    const project=url.searchParams.get("project_id"),name=url.searchParams.get("video");
    if(!project||!name)return;
    const code=video.error?.code;
    if(!Number.isInteger(code))return;
    event.stopImmediatePropagation();
    if(busy.get(video)===src)return;
    busy.set(video,src);
    const time=Number.isFinite(video.currentTime)?video.currentTime:0,playing=!video.paused;
    const current=()=>video.getAttribute("src")===src;
    const failed=error=>{
      if(!current())return;
      notify(video,{state:"failed",error:String(error?.message||error||"")});
      bypass.add(video);video.dispatchEvent(new Event("error"));
    };
    compatible(project,name,code,result=>{if(current())notify(video,result);}).then(media=>{
      if(!current())return;
      if(!media){failed("Не удалось загрузить оригинальное видео");return;}
      video.addEventListener("loadedmetadata",()=>{
        if(video.getAttribute("src")!==media)return;
        if(time>0)video.currentTime=time;
        if(playing)video.play().catch(()=>{});
      },{once:true});
      video.src=media;video.load();
    }).catch(failed).finally(()=>{if(busy.get(video)===src)busy.delete(video);});
  },true);
  window.VolleyballPlayback={resolve,primary,direct,warm,warmSource,releaseWarm,holdFrame,releaseHold};
})();
