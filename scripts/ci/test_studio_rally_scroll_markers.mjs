import assert from "node:assert/strict";
import {readFileSync} from "node:fs";

const js=readFileSync(new URL("../../rust/volley-app/static/studio.js",import.meta.url),"utf8");
const html=readFileSync(new URL("../../rust/volley-app/static/studio.html",import.meta.url),"utf8");
const css=readFileSync(new URL("../../rust/volley-app/static/studio.css",import.meta.url),"utf8");
const filter=html.match(/<select id="studio-filter"[^>]*>([\s\S]*?)<\/select>/);
assert.ok(filter,"Rally filter exists");
assert.deepEqual(Array.from(filter[1].matchAll(/<option value="([^"]+)"/g),m=>m[1]),["all","duration_desc","touches_desc","marked"]);
assert.ok(!html.includes('id="studio-rally-video-markers"'),"No separate marker rail");
assert.ok(!html.includes('class="rally-scroll-region"'),"Keep the original scroll container");
assert.doesNotMatch(js,/renderRallyVideoMarkers|refreshRallyVideoMarkers|--rally-video-track/);
assert.doesNotMatch(css,/--rally-video-track|--rally-scroll-marker-color/);
assert.match(css,/\.rally-grid::-webkit-scrollbar-track\{[^}]*background-color:[^}]+\}/);
assert.match(css,/#studio-preview-view \.rally-grid\{[^}]*overflow-y:auto;[^}]*scrollbar-gutter:stable/);
console.log("PASS: rally filters and plain native scrollbar.");
