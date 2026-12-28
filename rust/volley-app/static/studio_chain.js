"use strict";
((root)=>{
  let engine=null;
  const plural=new Intl.PluralRules("ru");
  const stamp=seconds=>Number.isFinite(Number(seconds))&&Number(seconds)>0?
    new Date(Number(seconds)*1000).toLocaleString("ru-RU",{
      day:"2-digit",month:"2-digit",year:"2-digit",hour:"2-digit",minute:"2-digit"
    }):"";
  const key=(video,kind,run)=>JSON.stringify([video,kind,run]);
  const latestRun=(rows,preferred="")=>{
    if(rows.some(row=>row.rally_run_id===preferred))return preferred;
    return [...rows].sort((a,b)=>
      (Number(b.created_at)||0)-(Number(a.created_at)||0)||
      String(b.rally_run_id||"").localeCompare(String(a.rally_run_id||"")))[0]?.rally_run_id||"";
  };
  const call=(operation,value)=>{
    if(!engine&&root?.VolleyballUi?.isReady())engine=root.VolleyballUi.engine;
    if(!engine)throw Error("Rust/WASM module is not ready");
    const bytes=new TextEncoder().encode(JSON.stringify(value));
    const ptr=engine.volley_data_reserve(bytes.length);
    if(!ptr)throw Error("Данные превышают лимит Rust/WASM");
    new Uint8Array(engine.memory.buffer,ptr,bytes.length).set(bytes);
    if(engine.volley_domain_call(operation)!==1)throw Error("Rust/WASM отклонил данные");
    return JSON.parse(new TextDecoder().decode(new Uint8Array(engine.memory.buffer,
      engine.volley_data_output_ptr(),engine.volley_data_output_len())));
  };
  const build=(videos,overviews,runs,launches=[])=>{
    const result=call(1,{videos,overviews:Object.fromEntries(overviews||[]),runs,launches});
    const labels=new Map();
    for(const entry of result.analyses){
      const noun={one:"розыгрыш",few:"розыгрыша",many:"розыгрышей"}[plural.select(entry.count)]||"розыгрышей";
      entry.label=(stamp(entry.created_at)||"Без даты")+" · "+entry.count+" "+noun;
      if(!labels.has(entry.analysis))labels.set(entry.analysis,entry.label);
    }
    for(const choice of result.choices)choice.label=labels.get(choice.value);
    result.byAnalysis=new Map(Object.entries(result.byAnalysis));
    result.runToAnalysis=new Map(Object.entries(result.runToAnalysis));
    return result;
  };
  const api={build,key,stamp,latestRun,call,setRuntime:exports=>{engine=exports;}};
  if(root)root.VolleyStudioChain=api;
  if(typeof module==="object"&&module.exports)module.exports=api;
})(typeof window!=="undefined"?window:null);
