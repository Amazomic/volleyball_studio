// Node is only a local CI tool; the Rust application has no Node runtime dependency.
import {readFileSync,writeFileSync} from "node:fs";
import {dirname,join,resolve} from "node:path";
import {fileURLToPath} from "node:url";
const root=resolve(dirname(fileURLToPath(import.meta.url)),"../..");
const roadmapFile=join(root,"docs/RUST_ROADMAP.json");
const outputFile=join(root,"docs/RUST_ROADMAP.md");
const data=JSON.parse(readFileSync(roadmapFile,"utf8"));
const fail=message=>{throw Error(message);};
const q=String.fromCharCode(96);
function check(roadmap){
  if(roadmap.schema!=="volley-rust-stage-roadmap/1" ||
    !Number.isSafeInteger(roadmap.plannedTotal) ||
    roadmap.plannedTotal<=0 || !Array.isArray(roadmap.stages) ||
    roadmap.plannedTotal!==roadmap.stages.length) {
    fail("Invalid total stage count or schema");
  }
  const last=roadmap.plannedTotal;
  if(last!==85 || roadmap.lastRecorded!==last || roadmap.nextStage!==null) {
    fail("Closed migration must remain 85/85 with no next stage");
  }
  const titles=new Set();
  for(let i=0;i<roadmap.stages.length;i++){
    const item=roadmap.stages[i],n=i+1;
    if(item.number!==n || typeof item.title!=="string" || !item.title.trim() ||
      typeof item.area!=="string" || !item.area.trim() ||
      typeof item.acceptance!=="string" || !item.acceptance.trim()) {
      fail("Missing or duplicate roadmap stage "+n);
    }
    if(titles.has(item.title))fail("Duplicate stage title: "+item.title);
    titles.add(item.title);
    const expected=n<=6?"foundation":"recorded";
    if(item.status!==expected)fail("Incorrect completion status at stage "+n);
    if(n===84 && n<=last &&
      !["NO_GO","GO_CANDIDATE","ACCEPTED"].includes(item.acceptanceVerdict)){
      fail("Stage84 real match verdict is required");
    }
    if(n===85 && n<=last && item.acceptanceVerdict!=="OWNER_ACCEPTED_ARCHITECTURE"){
      fail("Stage85 explicit architecture acceptance is required");
    }
  }
  if(!roadmap.estimateNote?.includes("ориентир")){
    fail("Roadmap denominator must be explicitly provisional");
  }
  return last;
}
function render(roadmap){
  const last=roadmap.lastRecorded,total=roadmap.plannedTotal;
  const recorded=roadmap.stages.filter(s=>s.status==="recorded").length;
  const planned=roadmap.stages.filter(s=>s.status==="planned").length;
  const result=[
    "# Дорожная карта Rust-миграции Volleyball Studio",
    "",
    "Источник данных: "+q+"docs/RUST_ROADMAP.json"+q+". Команда генерации: "+
      q+"node scripts/ci/check_rust_roadmap.mjs --write"+q+
      "; проверка: "+q+"node scripts/ci/check_rust_roadmap.mjs --check --self-test"+q+".",
    "",
    "## Общий прогресс",
    "",
    "**Последний записанный этап: "+last+" / "+total+". "+
      (roadmap.nextStage===null?"Миграция закрыта.":"Следующий: "+roadmap.nextStage+" / "+total+".")+"**",
    "",
    "Исторически зафиксировано: "+recorded+" практических этапов и 6 начальных архитектурных разделов. "+
      "Осталось по текущему плану: "+planned+".",
    "",
    "**Важно:** счётчик описывает покрытие дорожной карты, "+
      "а НЕ процент готовности продукта. У старых этапов могли остаться "+
      "неподключённые адаптеры и незавершённая функциональность.",
    "",
    roadmap.estimateNote,
    "",
    "Историческая приёмка миграции закрыта по решению владельца. Старый NO-GO остаётся результатом своего измерения; готовность к production и качество текущей архитектуры оцениваются отдельно. Новые задачи не увеличивают счётчик миграции.",
    "",
    "## Все 85 этапов",
    "",
    "Статусы: **Основа** = архитектурная запись, **Записан** = результат/"+
      "частичный шаг, зафиксированный исторически.",
    ""
  ];
  let lastArea=null;
  for(const item of roadmap.stages){
    if(item.area!==lastArea){
      if(lastArea!==null)result.push("");
      result.push("### "+item.area,"",
        "| Этап | Состояние | Задача / критерий |",
        "|---:|---|---|");
      lastArea=item.area;
    }
    const label=item.status==="foundation"?"Основа":
      item.status==="recorded"?(item.acceptanceVerdict==="NO_GO"?
        "Записан (исторический NO-GO)":item.acceptanceVerdict==="OWNER_ACCEPTED_ARCHITECTURE"?
        "Записан (архитектура принята владельцем)":"Записан"):"План";
    const details=item.status==="planned"?
      item.title+". Критерий: "+item.acceptance:item.title;
    result.push("| "+item.number+" / "+total+" | "+label+" | "+
      details.replaceAll("|","\\|")+" |");
  }
  result.push("",
    "## Неизменяемые правила процесса",
    "",
    "- Перед каждым этапом проверять Git-историю, владельцев функций и уже написанный код.",
    "- Нельзя создавать второго владельца ReID, привязок, золотых отметок или монтажа.",
    "- Новые/старые форматы поддерживаются адаптерами, а не двумя бизнес-реализациями.",
    "- Новые изменения проходят действующий контракт доставки, а не этапы завершённой миграции.",
    "- The Python baseline is preserved only by the immutable Git checkpoint. Active application, launcher and UI are Rust-only; original recordings and user caches remain untouched.",
    "- Закрытие миграции не подтверждает качество модели или готовность к production; проверяйте текущую архитектуру на реальных матчах.",
    "");
  return result.join("\n");
}
try {
  const last=check(data);
  const readme=readFileSync(join(root,"docs","README.md"),"utf8");
  const summary="План разработки: "+last+"/"+data.plannedTotal+
    (data.nextStage===null?"; миграция завершена":"; следующий "+data.nextStage+"/"+data.plannedTotal);
  if(!readme.includes(summary))fail("docs/README.md roadmap progress label is outdated: "+summary);
  const generated=render(data);
  if(process.argv.includes("--self-test")){
    const rejects=(mutated,label)=>{
      try{check(mutated);}catch{return;}
      fail("Stage guard missed "+label);
    };
    rejects({...data,plannedTotal:84},"denominator mismatch");
    rejects({...data,lastRecorded:last-1},"stale current stage");
    const gap=structuredClone(data);gap.stages.splice(11,1);
    rejects(gap,"missing stage");
    const duplicate=structuredClone(data);duplicate.stages[12].number=12;
    rejects(duplicate,"duplicate number");
    const falseCompletion=structuredClone(data);
    falseCompletion.nextStage=data.plannedTotal+1;
    rejects(falseCompletion,"next stage after closure");
    const missingDecision=structuredClone(data);
    delete missingDecision.stages[84].acceptanceVerdict;
    rejects(missingDecision,"stage85 omitted owner decision");
    const falsePending=structuredClone(data);
    falsePending.stages[84].status="planned";
    rejects(falsePending,"stage85 falsely pending");
    const duplicateTitle=structuredClone(data);
    duplicateTitle.stages[12].title=duplicateTitle.stages[11].title;
    rejects(duplicateTitle,"duplicate title");
    if(last>=84){
      const missingVerdict=structuredClone(data);
      delete missingVerdict.stages[83].acceptanceVerdict;
      rejects(missingVerdict,"stage84 omitted acceptance verdict");
    }
  }
  if(process.argv.includes("--write")){
    writeFileSync(outputFile,generated,"utf8");
  }else{
    let content;
    try{content=readFileSync(outputFile,"utf8");}
    catch{fail("Missing generated roadmap Markdown; run --write");}
    if(content.replace(/\r\n/g,"\n")!==generated){
      fail("Stale README stage map: run node scripts/ci/check_rust_roadmap.mjs --write");
    }
  }
  process.stdout.write("Rust roadmap OK: "+last+"/"+data.plannedTotal+
    (data.nextStage===null?" recorded; migration closed":" recorded; next "+data.nextStage+"/"+data.plannedTotal)+
    (process.argv.includes("--self-test")?" (negative checks passed)":"")+"\n");
}catch(error){
  process.stderr.write("Rust roadmap FAILED: "+error.message+"\n");
  process.exitCode=1;
}
