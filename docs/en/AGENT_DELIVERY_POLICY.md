# Delivery contract for task branches, develop and live Studio

Applies to every Volleyball Studio task and agent, including individual and parallel work on code, UI and documentation. See [AGENTS.md](AGENTS.md), [coordination](../AGENT_PARALLEL_WORKFLOW.md) and [deployment](../RUST_DEPLOYMENT.md).

## 1. Isolated development

1. Before writing, check `git status --short --branch`, `git log -5 --oneline`, `git worktree list --porcelain`, `git rev-parse HEAD`, local and remote branches and other work in progress. Preserve other files.
2. Create a fresh local `codex/<run-id>/<task-id>` branch from current `origin/develop` in a separate absolute worktree. Only edit, test and commit there. Never work directly in `develop`, `master` or the deployment checkout, even for small tasks.
3. Give each agent a separate worktree and branch, `base_sha`, `write_paths` and isolated build, test and runtime data. One coordinator assigns overlapping paths and shared entry points.
4. Keep unfinished changes out of `develop`. Task branches stay local unless the user requests publication or a PR.

The [production release contract](../RELEASE_POLICY.md) is mandatory before publishing a version or replacing release assets. Track the net changes from the previous published version and verify the actual platform payloads. Normal develop integration grants no release or master authorization.

## 2. Sequential integration

1. Run regression checks and the appropriate risk level from [testing](../TESTING.md). Review the diff and create a short commit. Read-only audits need no branch, commit or deployment.
2. One integrator accepts commits sequentially in a separate clean worktree from current `origin/develop`. Before merge or cherry-pick verify the base SHA, ownership, compatibility, completeness and tests. Never run concurrent integrations or pushes.
3. Recheck remote HEAD before publication. If it advanced, integrate on the new base and repeat affected checks. Never use `reset --hard`, `clean`, shared `stash`, force push or overwrite user work.
4. Publish only accepted and tested changes through a fast-forward push to `origin/develop` and immediately start deployment.
5. Never commit, merge or push to `master` without direct user instruction, even for releases or documentation.
6. Leave work in another agent's `develop` checkout intact. Integrate in isolation after checking concurrent changes or retain the task branch until safe.

## 3. Required rebuild and launch after push

On HOME-PC use Windows-native compilation, tests, GPU inference, launch and deployment. Never use `wsl.exe` or Linux ELF binaries. Use `start-volley-ui.cmd` for launch, deployment and restart. The controller verifies the live PID, `.exe` path and jobs and uses tokenized HTTP shutdown. Leave unknown and legacy WSL processes running. Until data, CUDA/ORT and startup are verified, do not switch the live service or claim a Windows deployment.

After push run `.\start-volley-ui.cmd /deploy "<absolute-clean-develop-clone>"` from the task checkout targeting the main repository's `.studio/deploy`. The launcher verifies the latest `origin/develop` and waits for completion when idle. If Studio is busy or another launch is running, it automatically defers the update. Before the final answer, check `/status` in the deployment clone and report the current state in chat, including live and published SHA, PID, `shutdown_safe` and active jobs. For `QUEUED`, confirm the active worker and give its PID, reason and log path. Report missing evidence explicitly.

If necessary, a worker waits without a timeout for the named Windows mutex and idle Studio. The launcher then runs `fetch` and synchronizes clean `develop` with latest `origin/develop`. It can skip a live matching build. If the branch advances during `/build`, select the latest version before switching. Use protected `/stop` and `/daemon` only for verified Studio. The log records results and errors.

The deployment clone records PID, start time and launch stages in `.studio-runtime/launches/<id>.log`. `ACTIVE` means the PID and start time match a running process. `LAST` shows the previous result. If the worker has already exited after `QUEUED`, check the log and the version actually running. Never terminate unrelated processes.

1. Use a separate clean Git clone with local `develop` and `HEAD` at the exact published SHA, Windows-readable Git metadata, complete models and dependencies. Never launch from `master`, a task branch, a detached HEAD, stale `develop` or a shared checkout with uncommitted changes.
2. Build the Rust release from that SHA, including current static resources and WASM per launcher rules, even for documentation-only changes claimed as deployed.
3. Before stopping verify process ownership and `/internal/rewrite-status` with `shutdown_safe=true` and `active_jobs=[]`. Never claim success on blocked shutdown, unknown ownership, busy jobs, unavailable deployment or build failure.
4. Use the standard launcher. Verify `GET /studio` = 200, `/internal/rewrite-status` = 200, PID ownership, the build SHA displayed in HTML against `origin/develop` and the affected scenario. A new commit requires another build and verification.
5. A push, passing tests or a binary alone cannot prove deployment. When verification is blocked, report «Не завершено» with SHA, cause and next safe action.

### Resolving deployment issues

- Resolve launch errors within authorization. Distinguish publication from deployment.
- If the main `develop` checkout is stale, dirty or busy, find or create a separate clean deployment clone, fetch current `origin/develop` and verify branch and SHA. Preserve other work without `reset --hard`, `stash` or `clean`.
- On an unknown service, another checkout or occupied port, use read-only inspection of `/internal/rewrite-status`, PID, command line, WSL processes and working directory to determine ownership. Never stop or edit an unidentified service. Use only a guarded restart for verified Studio with `shutdown_safe=true` and no active jobs.
- Build and verify before switching. Check the exact live HTML SHA and scenario after launch. Fix failures within scope and retry safely. If blocked, record diagnostics and the concrete blocker without handing routine updates to the user.

## 4. Reporting and cleanup

- Report the verified live version, pending update or error in chat. If the update is pending, report the published SHA and «Не завершено». Only after successful HTTP verification, report «Выполнил», the exact SHA, checks and [live Studio](http://127.0.0.1:8875/studio).
- After integration, push and verified launch or confirmed deferral, each agent removes its completed local task branch and clean worktree. The integrator also removes its temporary integration branch and worktree. Verify cleanliness, no dependent processes and inclusion in `origin/develop` or documented cherry-pick equivalence. Use `git worktree remove <path>` without `--force` and `git branch -d <branch>`. Confirm with `git branch --list` and `git worktree list`. Report blocked deletion without claiming completion. Remove a public task branch only after verifying equivalence and ownership. Preserve unrelated or unfinished work.
- Before integrating older branches, inspect ancestry, `git log --cherry-pick` or patch-id and actual code. A cherry-pick can already be in `develop` under a different SHA.
- Record checks in commit details or a unique task record before the final commit. A later commit changes the SHA. The launch log records launch status.

Task branch → tests → commit → integration → checks → push to `develop` → `start-volley-ui.cmd /deploy` → verify launch or deferral → cleanup → check `/status` and report in chat → reply.
