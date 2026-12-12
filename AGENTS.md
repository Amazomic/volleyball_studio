# Volleyball Studio — agent contract

Keep shared rules here and details in linked documents. Follow the requested scope.

**Обязательный для всех агентов контракт:** [docs/AGENT_DELIVERY_POLICY.md](docs/AGENT_DELIVERY_POLICY.md). Каждая задача делается в новой локальной ветке и отдельном worktree, затем проверяется, сливается интегратором в `develop`, пушится **только** в `origin/develop` и применяется к работающей Studio с проверкой точного SHA сборки. `master` не изменять, не сливать и не пушить без прямого указания пользователя — включая релизы. Ответ **«Выполнил»** возможен только после проверенной пересборки и развёртывания со ссылкой на Studio. Все параллельные агенты работают только в своих task-ветках.

**Mandatory release tracking:** [docs/RELEASE_POLICY.md](docs/RELEASE_POLICY.md). Every release must compare the exact candidate with the previous published version, record key user-visible changes in docs/releases/<tag>.md, verify platform artifacts and publish matching GitHub notes. The policy also applies to pre-releases, hotfixes and asset replacements; it does not authorize release publication or master changes.

**Mandatory release entry point:** use scripts/release-volley.ps1 for every authorized release. Run -Plan, review the exact previous-to-develop delta, prepare the English notes bound to the reviewed SHA, then run the same script for the requested version. Do not manually merge/tag/upload or substitute portable/pre-release artifacts; never use GitHub Actions for this workflow.

## Windows-native execution (mandatory)

- На HOME-PC сборка, тесты, инференс GPU и запуск Volleyball Studio выполняются **нативно в Windows 11**: PowerShell/CMD, Windows Rust target `x86_64-pc-windows-msvc`, Windows FFmpeg, ONNX Runtime/CUDA DLL и пути Windows. Не использовать WSL/Ubuntu, `wsl.exe` или Linux ELF для этих операций без нового прямого разрешения пользователя.
- Docker Desktop может пользоваться WSL2 как внутренним механизмом Docker, но **не** как средой запуска самой Studio. WSL разрешён для диагностики и обслуживания ранее созданного Linux-диска, если это не прерывает рабочую Studio и пользовательские задания.
- Штатный `start-volley-ui.cmd` вызывает Windows-native `scripts/start-volley-rust-dev.ps1`: собирает Windows `.exe`, запускает и останавливает только верифицированный PID с защищённым HTTP-завершением; финальное развёртывание выполняет `scripts/deploy-volley-queue.ps1`. Временные Linux/WSL-зависимости и старый `scripts/volley-rust.sh` не использовать как fallback. Если порт `8875` по-прежнему обслуживается прежней WSL Studio, не останавливать её, пока данные, CUDA/ORT и запуск новой Studio не проверены; сообщать о блокировке, не заявляя завершённый Windows-deploy.

## Start with the task

1. Run `git status --short --branch`, `git log -5 --oneline`, `git rev-parse HEAD`, `git worktree list --porcelain`; create a fresh local task branch and isolated worktree from current `origin/develop` before editing. Preserve existing changes/untracked files; commit only your paths. Recheck status before committing.
2. State result, acceptance check, owner and write paths briefly. Small tasks need no separate plan/specification/handoff. Persist a plan when dependencies, parallel work or continuation require it.
3. Select the relevant domain in `docs/RUST_CANONICAL_OWNERS.json`; inspect its implementation, callers, source-specific schemas and tests. Extend the owner, never copy an adjacent implementation.
4. Clarify ambiguities affecting results, compatibility, identity or acceptable quality. Choose routine implementation details yourself; continue independent work while awaiting answers.

## Spend context on evidence

- Find paths (`rg --files` or `git ls-files`), scope symbols with `rg -n`, read bounded excerpts. Batch independent reads. Narrow truncated queries; do not repeat full dumps.
- Exclude local data, weights, media, build outputs and `*.bak*`. Read `docs/RUST_MIGRATION.md` by topic or short tail, never in full. Open historical reports only to resolve specific uncertainty.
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

- Rust runtime migration is established; do not treat historical migration inventories as a new porting backlog. For further compute ports, profile first, preserve equivalent behavior and keep only measured improvements. Migration acceptance is closed (85/85, owner decision 2026-11-27); current product quality and production readiness remain independent. Only executable Studio: `rust/Cargo.toml`. No Python servers/orchestrators, compatibility subprocess engines, JavaScript business state or second Rust-owned implementation. DOM/media integration may use JavaScript/CSS; decisions belong to Rust/Rust-WASM. Retain FFmpeg, ORT/CUDA and weights. The old Python application stays in the protected checkpoint; optional Python development tools and legacy data adapters are not alternate runtime implementations.
- Project → immutable GPU evidence → versioned CPU replay → confirmed player links → previews/statistics → original-video montage. CPU changes reuse saved evidence; run new inference only if required observations are absent, with an explicit new evidence version.
- Preserve source SHA, exact cache schemas, revisions, atomic writes, conflict checks and original/analysis time mapping. Version compatibility changes; never relabel old artifacts or overwrite accepted evidence.
- Volleyball scoring and game-action changes must follow [docs/RALLY_METADATA.md](docs/RALLY_METADATA.md) and its format-specific FIVB rules; one completed rally awards one point, never infer an unobserved fault.
- Ball Stabilizer exclusively owns ball trajectory validation, recovery and interpolation limits. All downstream game detectors and scoring consume the same canonical coordinates without rejecting points or events by interpolation provenance, count, ratio or run length. Keep provenance for diagnostics and immutable evidence; actual missing positions, geometry, motion and player evidence remain valid criteria.
- Provisional Track IDs and ReID similarity are not athlete identities. Keep observations, interpolation, algorithmic hypotheses and manual confirmations distinct. Never invent authoritative Touch/rally/game actions.
- Never use user `project/`, `results/`, originals, personal photos or active jobs as development fixtures. Runtime writes/test data stay in isolated roots outside the repository; legacy data is read-only.
- No new comments in code/configuration/settings; explain decisions in documentation. No unrelated cleanup, dependencies or abstractions without a task-specific need.

## Mandatory analysis algorithm invariants

- [Положение о неизменяемых инвариантах алгоритмов анализа](docs/ANALYSIS_ALGORITHM_POLICY.md) обязательно для всех агентов. Не менять согласованную игровую семантику, область обработки и критерии фильтрации при несвязанных исправлениях. Изменять инварианты только по прямому согласованию с владельцем проекта; сохранять и выполнять регрессионные проверки.
- TD-001: после определения границ розыгрышей Touch Detector должен учитывать только события внутри этих границ. Предварительные изломы, используемые для определения самих границ, не должны попадать в итоговый счётчик касаний.

## Verify the changed behavior

- Reproduce behavior failures and add regression coverage before implementation. Verify observable results and consumers, not only source text. Trace settings through input → Rust → saved profile/result → UI/export as applicable.
- Select the verification scope in [docs/TESTING.md](docs/TESTING.md). Run targeted regression checks first; do not repeat successful checks without relevant changes. Verification in a task worktree is distinct from final deployment of a published SHA.
- Record base SHA/prepared diff, commands, exit results and limits. Confirm baseline failures with the same command on an isolated base or reproducible evidence for that SHA. Never hide failures through skips, weaker assertions or changed goldens; list exclusions separately.
- GPU/model, independent real-match quality and exported-video checks are separate. Mark applicable omissions NOT TESTED; unit/static tests cannot replace them. Performance claims need comparable inputs/configuration and before/after measurements.

## Coordinate and finish

- Build-cache inventory and retention: follow [docs/BUILD_CACHE_POLICY.md](docs/BUILD_CACHE_POLICY.md). Inspect your own target, not every other agent cache at each task boundary.

- Parallel work is optional. Each writer needs a separate worktree/branch, fixed SHA, write paths and isolated runtime/build outputs. Send focused briefs, not full histories. One coordinator assigns ownership/resources; one integrator owns shared entries, integrates reviewed commits sequentially and applies the result. Never run concurrent writers in one checkout.
- Review the diff. Record the problem, base SHA, changed paths, checks and limits in Git commit details or the unique task handoff. Keep the migration diary historical; do not append routine changes to it.
- Commit: one short Russian sentence on the task branch. A single integrator merges accepted changes to `develop` and pushes only `origin/develop`. Never modify or push `master` without direct user instruction, even for a ready release or its documentation. Never rewrite the protected Python checkpoint. Stage only your paths; no repository backup copies. Do not retain retired experiment implementations or timestamped source backups in the project; use Git history or an external verified archive. Keep required data adapters, model installation and current training/benchmark tools.
- Delivery and cleanup are mandatory for accepted changes; [docs/AGENT_DELIVERY_POLICY.md](docs/AGENT_DELIVERY_POLICY.md) is the authoritative contract. Read-only diagnostics do not create a commit or deploy.
- Final deployment uses only `scripts/deploy-volley-queue.ps1 -DeploymentRoot <absolute-clean-develop-clone>` per the delivery contract.
- Verify asset mode in `studio_web.rs`: debug with `VOLLEY_DEV_UI_ROOT` and matching `static/ui-contract.txt` reads disk resources; release/embedded assets and Rust/WASM require rebuilding. Bump the contract for dependent API/WASM ABI changes.
- On HOME-PC use Windows-native processes. Launch and verify only through the delivery contract; do not manually stop unidentified or busy processes.
- After successful merge, push and deployment, **always remove your own completed local task branch and its clean worktree; the integrator must also remove its temporary branch/worktree**, verifying deletion before reporting completion. Begin a completed task response with «Выполнил» and link to the **verified live Studio built from exactly the final origin/develop commit**. If restart/build/HTTP validation is blocked, say «Не завершено» with blocker and SHA; do not pretend it is deployed. Report checks, limits and application status briefly. For continuation, keep goal, base/current SHA, paths, decisions, checks and next action in the existing task record; do not copy the conversation.
