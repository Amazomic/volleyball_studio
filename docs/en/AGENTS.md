# Volleyball Studio — agent contract

**Agents must never start a full analysis**, including through scripts or tests. The user runs it personally when needed. Use available saved results and targeted checks. If verification requires a full analysis, report what remains unverified.

Keep shared rules here and details in linked documents. Follow the requested scope.

**Mandatory contract for all agents:** [docs/AGENT_DELIVERY_POLICY.md](../../docs/AGENT_DELIVERY_POLICY.md). Every task must be performed on a new local branch in a separate worktree, verified, merged into `develop` by the integrator, pushed **only** to `origin/develop`, and deployed to the running Studio with verification of the exact build SHA. Do not modify, merge or push `master` without explicit user instruction, including for releases. A reply of **"Выполнил"** is permitted only after a verified rebuild and deployment, with a link to Studio. All parallel agents work only on their own task branches.

**Mandatory release tracking:** [docs/RELEASE_POLICY.md](../../docs/RELEASE_POLICY.md). Every release must compare the exact candidate with the previous published version, record key user-visible changes in docs/releases/<tag>.md, verify platform artifacts and publish matching GitHub notes. The policy also applies to pre-releases, hotfixes and asset replacements; it does not authorize release publication or master changes.

**Mandatory release entry point:** use scripts/release-volley.ps1 for every authorized release. Run -Plan, review the exact previous-to-develop delta, prepare the English notes bound to the reviewed SHA, then run the same script for the requested version. Do not manually merge/tag/upload or substitute portable/pre-release artifacts; never use GitHub Actions for this workflow.

## Windows-native execution (mandatory)

- On HOME-PC, compilation, tests, GPU inference and execution of Volleyball Studio must run **natively on Windows 11**: PowerShell/CMD, Windows Rust target `x86_64-pc-windows-msvc`, Windows FFmpeg, ONNX Runtime/CUDA DLLs and Windows paths. Do not use WSL/Ubuntu, `wsl.exe` or Linux ELF binaries for these operations without new explicit permission from the user.
- Docker Desktop may use WSL2 as its internal mechanism, but **not** as the execution environment for Studio itself. WSL is permitted for diagnostics and maintenance of the previously created Linux disk, provided this does not interrupt the running Studio or user jobs.
- Use `start-volley-ui.cmd` for launch, deployment and restart. It builds a Windows `.exe` and uses protected HTTP shutdown only for a verified idle PID. Do not use temporary Linux/WSL dependencies or the old `scripts/volley-rust.sh` as a fallback. If port `8875` is still served by the previous WSL Studio, do not stop it until the data, CUDA/ORT and startup of the new Studio have been verified; report the blocker without claiming a completed Windows deployment.

## Start with the task

1. Run `git status --short --branch`, `git log -5 --oneline`, `git rev-parse HEAD`, `git worktree list --porcelain`; create a fresh local task branch and isolated worktree from current `origin/develop` before editing. Preserve existing changes/untracked files; commit only your paths. Recheck status before committing.
2. State result, acceptance check, owner and write paths briefly. Small tasks need no separate plan/specification/handoff. Persist a plan when dependencies, parallel work or continuation require it.
3. Select the relevant domain in `docs/RUST_CANONICAL_OWNERS.json`; inspect its implementation, callers, source-specific schemas and tests. Extend the owner, never copy an adjacent implementation.
4. Clarify ambiguities affecting results, compatibility, identity or acceptable quality. Choose routine implementation details yourself; continue independent work while awaiting answers.

## Spend context on evidence

- Find paths (`rg --files` or `git ls-files`), scope symbols with `rg -n`, read bounded excerpts. Batch independent reads. Narrow truncated queries; do not repeat full dumps.
- Exclude local data, weights, media, build outputs and `*.bak*`. Open historical reports only to resolve specific uncertainty.
- Current evidence is code, schemas and fresh checks. Documents state contracts; historical diagnoses, stage counts, owner status and earlier PASS reports do not prove readiness.
- Return relevant matches, totals and failures. Keep large logs outside the repository; cite paths/excerpts. Reuse findings until files, HEAD or assumptions change.

Project-local skills use the canonical discovery root `.agents/skills/`. For a matching task, read `.agents/skills/<skill-name>/SKILL.md` before work and load only its relevant `references/` files. Follow `AGENTS.md` and the delivery policy alongside the skill.

Load only applicable references and sections:

| Task | Reference |
| --- | --- |
| Documentation navigation or missing route | `docs/README.md` |
| Architecture or migration boundary | `docs/RUST_ARCHITECTURE.md`, `docs/RUST_REWRITE_SCOPE.md` |
| Checks and their prerequisites | `docs/TESTING.md`; executable commands in `scripts/check-all.ps1` |
| UI / WASM | `docs/UI_LAYOUT_POLICY.md`; `rust/volley-web/README.md` for WASM builds |
| Analysis quality, performance, personalized montage | Relevant sections of `docs/AGENT_IMPROVEMENT_CHECKLIST.md`; `docs/quality/README.md` for evaluation |
| Launch, dependencies, applying changes | `rust/README.md`, `docs/RUST_DEPLOYMENT.md` |
| Actual concurrent work | `docs/AGENT_PARALLEL_WORKFLOW.md` and its task/run templates |
| Historical migration record | `docs/RUST_ROADMAP.json`; generate `docs/RUST_ROADMAP.md`, never edit it manually |

## Preserve the architecture and data

- Do not use Python for Studio development, execution, testing, diagnostics, builds or automation. Implement new and migrated tools in Rust; use existing native shells for system integration. Retain remaining legacy Python tools only until their agreed migration; execution is allowed solely through pre-existing mandatory workflows until a verified replacement is available. Do not extend them, use them for new tasks, or remove working functionality without a verified replacement.
- Rust runtime migration is established; do not treat historical migration inventories as a new porting backlog. For further compute ports, profile first, preserve equivalent behavior and keep only measured improvements. Migration acceptance is closed (85/85, owner decision 2026-11-27); current product quality and production readiness remain independent. Only executable Studio: `rust/Cargo.toml`. No Python servers/orchestrators, compatibility subprocess engines, JavaScript business state or second Rust-owned implementation. DOM/media integration may use JavaScript/CSS; decisions belong to Rust/Rust-WASM. Retain FFmpeg, ORT/CUDA and weights. The old Python application stays in the protected checkpoint; legacy data adapters are not alternate runtime implementations.
- Project → immutable GPU evidence → versioned CPU replay → confirmed player links → previews/statistics → original-video montage. CPU changes reuse saved evidence; run new inference only if required observations are absent, with an explicit new evidence version.
- Preserve source SHA, exact cache schemas, revisions, atomic writes, conflict checks and original/analysis time mapping. Version compatibility changes; never relabel old artifacts or overwrite accepted evidence.
- When a change can alter analysis results, bump each directly affected algorithm version in its owner or in `algorithms()` in `rust/volley-app/src/studio_pipeline/stage_files.rs`. Register new result inputs and dependencies there or in the stage graph in `rust/volley-app/build.rs`. The graph invalidates downstream stages automatically. Keep versions unchanged for logging, cache access, tests and refactoring that preserve results. Source paths are informational. Preserve the historical fingerprints in `stage_files/legacy.json` and test both reuse and invalidation.
- Volleyball scoring and game-action changes must follow [docs/RALLY_METADATA.md](../../docs/RALLY_METADATA.md) and its format-specific FIVB rules; one completed rally awards one point, never infer an unobserved fault.
- Ball Stabilizer exclusively owns ball trajectory validation, recovery and interpolation limits. All downstream game detectors and scoring consume the same canonical coordinates without rejecting points or events by interpolation provenance, count, ratio or run length. Keep provenance for diagnostics and immutable evidence; actual missing positions, geometry, motion and player evidence remain valid criteria.
- Provisional Track IDs and ReID similarity are not athlete identities. Keep observations, interpolation, algorithmic hypotheses and manual confirmations distinct. Never invent authoritative Touch/rally/game actions.
- Never use user `project/`, `results/`, originals, personal photos or active jobs as development fixtures. Runtime writes/test data stay in isolated roots outside the repository; legacy data is read-only.
- No new comments in code/configuration/settings; explain decisions in documentation. No unrelated cleanup, dependencies or abstractions without a task-specific need.

## Mandatory analysis algorithm invariants

- The [Policy on immutable analysis algorithm invariants](../../docs/ANALYSIS_ALGORITHM_POLICY.md) is mandatory for all agents. Do not change the agreed game semantics, processing scope or filtering criteria when making unrelated fixes. Change invariants only with the explicit agreement of the project owner; preserve and run regression checks.
- TD-001: Touch Detector runs inside Rally Detector before final rally boundaries are determined and is the sole source of ball contact detection across the entire canonical trajectory. Other detectors filter and classify detected contacts. After rally boundaries are determined, the gameplay contact list is formed for subsequent stages; floor and net contacts are counted separately from player contacts.

## Verify the changed behavior

- Reproduce behavior failures and add regression coverage before implementation. Verify observable results and consumers, not only source text. Trace settings through input → Rust → saved profile/result → UI/export as applicable.
- Select the verification scope in [docs/TESTING.md](../../docs/TESTING.md). Run targeted regression checks first; do not repeat successful checks without relevant changes. Verification in a task worktree is distinct from final deployment of a published SHA.
- Record base SHA/prepared diff, commands, exit results and limits. Confirm baseline failures with the same command on an isolated base or reproducible evidence for that SHA. Never hide failures through skips, weaker assertions or changed goldens; list exclusions separately.
- GPU/model, independent real-match quality and exported-video checks are separate. Mark applicable omissions NOT TESTED; unit/static tests cannot replace them. Performance claims need comparable inputs/configuration and before/after measurements.

## Coordinate and finish

- Build-cache inventory and retention: follow [docs/BUILD_CACHE_POLICY.md](../../docs/BUILD_CACHE_POLICY.md). Inspect your own target, not every other agent cache at each task boundary.

- Parallel work is optional. Each writer needs a separate worktree/branch, fixed SHA, write paths and isolated runtime/build outputs. Send focused briefs, not full histories. One coordinator assigns ownership/resources; one integrator owns shared entries, integrates reviewed commits sequentially and applies the result. Never run concurrent writers in one checkout.
- Review the diff. Record the problem, base SHA, changed paths, checks and limits in Git commit details or the unique task handoff.
- Commit: one short Russian sentence on the task branch. A single integrator merges accepted changes to `develop` and pushes only `origin/develop`. Never modify or push `master` without direct user instruction, even for a ready release or its documentation. Never rewrite the protected Python checkpoint. Stage only your paths; no repository backup copies. Do not retain retired experiment implementations or timestamped source backups in the project; use Git history or an external verified archive. Keep required data adapters, model installation and current training/benchmark tools.
- Delivery and cleanup are mandatory for accepted changes; [docs/AGENT_DELIVERY_POLICY.md](../../docs/AGENT_DELIVERY_POLICY.md) is the authoritative contract. Read-only diagnostics do not create a commit or deploy.
- After push run `.\start-volley-ui.cmd /deploy "<absolute-clean-develop-clone>"` from the task checkout targeting the main repository's `.studio/deploy`. The launcher verifies the latest `origin/develop` and waits for completion when idle. If Studio is busy or another launch is running, it automatically defers the update. Before the final answer, check `/status` in the deployment clone and report the current state in chat, including live and published SHA, PID, `shutdown_safe` and active jobs. For `QUEUED`, confirm the active worker and give its PID, reason and log path. Report missing evidence explicitly.
- Verify asset mode in `studio_web.rs`: debug with `VOLLEY_DEV_UI_ROOT` and matching `static/ui-contract.txt` reads disk resources; release/embedded assets and Rust/WASM require rebuilding. Bump the contract for dependent API/WASM ABI changes.
- On HOME-PC use Windows-native processes. Launch and verify only through the delivery contract; do not manually stop unidentified or busy processes.
- After successful merge, push and verified launch or confirmed deferral, **always remove your own completed local task branch and its clean worktree; the integrator must also remove its temporary branch/worktree**, verifying deletion before reporting completion. Begin a successful deployment response with «Выполнил» and link to the **verified live Studio built from exactly the final origin/develop commit**. If restart/build/HTTP validation is blocked, say «Не завершено» with blocker and SHA; do not pretend it is deployed. Report checks, limits and application status briefly. For continuation, keep goal, base/current SHA, paths, decisions, checks and next action in the existing task record; do not copy the conversation.

## Bilingual documentation (mandatory)

- Maintain the complete Russian and English documentation trees in [docs/ru/](../../docs/ru/) and [docs/en/](../../docs/en/). Every human-readable document must have a corresponding document with the same relative path in the other language; update both versions in the same task and commit.
- Preserve technical meaning, requirements, identifiers, commands, literal values, examples, source references and history when translating. Do not mix Russian and English prose within either language edition; established component names, API identifiers, commands and literal UI/data strings are not translated.
- Keep existing canonical paths required by tooling, skill discovery, the generated roadmap and the protected analysis algorithm policy. Where these paths remain in use, synchronize their content with both language editions; generated artifacts must still be generated by their existing owner. The root AGENTS.md is the primary English agent contract. Keep its full text synchronized with docs/en/AGENTS.md and the equivalent Russian translation in docs/ru/AGENTS.md; relative link destinations may differ.
- Translation, reorganization and synchronization do not authorize any change to the protected analysis algorithm policy or its invariants. Obtain the owner's explicit separate approval before changing that file or the normative meaning of any translated provision. If a translation disagrees with the approved original, the approved original prevails.
- Before committing documentation, check matching file sets, relative links, preserved code examples and semantic equivalence. Do not publish a machine translation as an approved contract until it has been reviewed.
