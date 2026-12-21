# Volleyball Studio UI development policy

## Main principle

Simplify the architecture while preserving behavior, local changes, and user data. Keep functional logic in place and address the cause of the issue.

## UI stability contract

**Reloading the page, switching tabs, and loading data must preserve the layout.** This rule applies to every UI change.

1. **One source for geometry.** On desktop, `.shell` and the sidebar share one `100dvh` without global scaling. Do not apply `zoom` or `transform:scale(...)` to the entire `body`, `html`, or `.shell`. Size components locally. Shared containers must keep their dimensions when the active tab, data count, or request status changes. Do not use values such as `125vh`, change the height through `.shell:has(#view-...)`, or use artificial `clamp(...)` expressions to fill available height.
2. **Same geometry on first paint and after initialization.** CSS for `data-initial-view` and the final `.active` state must use the same geometry. Restore the active tab before asynchronous loading.
3. **Fixed layout and independent scrolling.** Keep the header, navigation, language switcher, and panel containers in place. For nested flex or grid regions that scroll, use `min-height:0`, `min-width:0`, `overflow:auto`, and `scrollbar-gutter:stable` as needed. The parent sets the region height.
4. **Layout independent of data.** Empty, loading, error, and populated states must preserve the main panel heights. Show progress inside the existing regions. Update the changed content and retain scroll position, focus, expanded details, and the selected tab. Changing the data source must preserve the current page.
5. **Responsive layout without shifts.** Check narrow windows and increased zoom. Use shared breakpoints and keep component positions stable within a breakpoint as data arrives. Use the same display geometry on the first frame and after initialization. Avoid switching from `display:block` to `display:flex`.
6. **Caching and assets.** Use the active `rust/volley-app/static/studio.html` and Rust server assets. `studio_web.rs` serves assets with `Cache-Control: no-store`. Verify the served content after updating it. A debug build with `VOLLEY_DEV_UI_ROOT` and a matching `ui-contract.txt` loads HTML, CSS, and JS from disk on refresh. An incompatible contract returns HTTP 503. Release builds ignore this variable. Embedded assets and Rust/WASM require a rebuild and safe rollout that preserves running jobs.

## Global preview controls

The immutable [PV-001](../ANALYSIS_ALGORITHM_POLICY.md#pv-001-глобальное-управление-предпросмотром) contract applies to all preview modes and components. Verify keyboard controls independently of layout.

## UI acceptance checks

- Verify direct navigation to `?view=players`, F5, switching away and back, switching the project or CPU result, and loading the list and photos. The layout must stay stable.
- Verify at least 1440×900, 1920×1080, 800×900, and 480×812. At a fixed viewport size, the header, sidebar, and main container may shift by at most 2 px after data loads.
- Run `node scripts/ci/test_studio_dom_ids.mjs`, `node scripts/ci/test_studio_viewport_layout.mjs`, and `node scripts/ci/test_volley_web_wasm.mjs`. See [testing](../TESTING.md) for the full local suite. Report if the browser test is unavailable and visual verification remains pending.
- Preserve unrelated work in progress. Make local changes through SentinelX where possible and follow the integration procedure for the main development branch.

## Player gallery ordering for unassigned IDs

- In ID mode, ordinary unassigned Track IDs are ordered by their highest valid similarity to a player on the current roster. Order them before pagination on the server and when rendering the cards.
- In the `Группы ID` mode, order cards before pagination by the descending number of visible unassigned IDs, from the largest groups to pairs. For groups of equal size, apply the return queue first, then descending similarity to the first suggested player and numeric Track ID. Missing similarity scores follow known scores.
- Clicking `Добавить игроку` immediately hides the selected cards. The server confirms persistence. If the operation fails, restore the cards and show an error. After successful manual or automatic assignment, reconcile the gallery with the server and remove cards for assigned IDs.
- IDs with a removed manual or conflicting automatic assignment, persisted in `automatic_suppressed_ids`, follow all ordinary unassigned IDs, including those without a similarity score. Groups containing such members follow ordinary groups of the same size. Ordinary IDs retain similarity order. Returned IDs follow a stable queue in removal order, with the most recently returned IDs last. A group with multiple returned IDs takes the position of its most recently returned member. Apply this priority before pagination and when processing the server response, and preserve it on refresh. A confirmed conflict during a new manual assignment displaces prior manual and automatic assignments and moves the returned IDs to the end of the queue. Reject a selection of known conflicting IDs in full. Explain conflicts on the cards.
