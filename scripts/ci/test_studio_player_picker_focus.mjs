import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";
import assert from "node:assert/strict";

const source=readFileSync(new URL("../../rust/volley-app/static/studio_tracks.js",import.meta.url),"utf8");
let active=null;
const card=id=>{
  const item={dataset:{trackCardKey:"single:"+id},parentNode:null};
  const select={value:"player",closest:()=>item};
  item.querySelector=()=>select;
  item.remove=()=>{
    if(item.parentNode){
      item.parentNode.children.splice(item.parentNode.children.indexOf(item),1);
      item.parentNode=null;
      if(active===select)active=null;
    }
  };
  return item;
};
const list={children:[],append(...items){for(const item of items)this.insertBefore(item,null);},
  insertBefore(item,anchor){
    item.remove();
    this.children.splice(anchor?this.children.indexOf(anchor):this.children.length,0,item);
    item.parentNode=this;
  }};
const first=card(1),second=card(2),third=card(3);
list.append(first,second,third);
active=second.querySelector();
const context={document:{get activeElement(){return active;}},clear:container=>{for(const child of [...container.children])child.remove();}};
const start=source.indexOf("  const reconcileTrackCards=");
const end=source.indexOf("  const renderRows=",start);
if(start>=0)runInNewContext(source.slice(start,end)+"\nthis.reconcile=reconcileTrackCards;",context);
const reconcile=context.reconcile||((container,cards)=>{context.clear(container);container.append(...cards);});
reconcile(list,[card(2),card(3),card(4)]);
assert.equal(active,second.querySelector(),"Background refresh must not detach the open player picker");
assert.equal(list.children[0],second,"The focused card retains its DOM identity");
assert.deepEqual(list.children.map(c=>c.dataset.trackCardKey),["single:2","single:3","single:4"]);
reconcile(list,[card(4),card(2),card(3)]);
assert.equal(active,second.querySelector(),"Reordering other cards must not move the focused node");
assert.equal(list.children[1],second);
reconcile(list,[card(4),card(3)]);
assert.equal(list.children.includes(second),false,"An assigned or removed ID must disappear even if focused");
assert.match(source,/reconcileTrackCards\(ui\.list,/);
assert.match(source,/reconcileTrackCards\(galleryItems,/);
console.log("Player picker stays connected through asynchronous gallery updates: OK");
