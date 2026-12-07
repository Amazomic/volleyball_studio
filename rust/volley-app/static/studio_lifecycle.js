"use strict";
(()=>{
  if(!window.crypto?.randomUUID)return;
  const endpoint="/api/studio/browser-session";
  let id=window.crypto.randomUUID(),closed=false,busy=false,tabs=1,pendingId=null;
  const ping=async()=>{
    if(closed||pendingId===id)return;
    const current=id;
    pendingId=current;
    try{
      const response=await window.fetch(endpoint,{
        method:"POST",headers:{"Content-Type":"application/json"},
        credentials:"same-origin",cache:"no-store",
        body:JSON.stringify({id:current,event:"open"})
      });
      if(!response.ok)return;
      const status=await response.json();
      if(closed||id!==current)return;
      tabs=Number.isInteger(status.tabs)?status.tabs:1;
      busy=Array.isArray(status.active_jobs)&&status.active_jobs.length>0;
    }catch{}finally{if(pendingId===current)pendingId=null;}
  };
  window.addEventListener("beforeunload",event=>{
    if(tabs<=1&&(busy||window.VolleyballStudioActivity?.hasActiveTasks?.())){
      event.preventDefault();
      event.returnValue="";
    }
  });
  window.addEventListener("pagehide",()=>{
    if(closed)return;
    closed=true;
    const body=JSON.stringify({id,event:"close"});
    let sent=false;
    try{sent=window.navigator.sendBeacon(endpoint,new Blob([body],{type:"application/json"}));}catch{}
    if(!sent)void window.fetch(endpoint,{
      method:"POST",headers:{"Content-Type":"application/json"},body,
      credentials:"same-origin",keepalive:true
    }).catch(()=>{});
  });
  window.addEventListener("pageshow",()=>{
    if(closed){id=window.crypto.randomUUID();closed=false;pendingId=null;tabs=1;}
    void ping();
  });
  document.addEventListener("visibilitychange",()=>{if(!document.hidden)void ping();});
  setInterval(ping,3000);
  void ping();
})();