# Windows storage

For Windows development keep task worktrees in .studio/wt, the clean deployment clone in .studio/deploy, projects in .studio/data and libraries in .studio/native-deps. Release builds use .studio/release-work and .studio/release-cache. Git and Docker exclude these directories. Open start-volley-ui.cmd from the main checkout.

Run `start-volley-ui.cmd` from the main checkout. It checks the latest `origin/develop` in the clean `.studio/deploy` clone and opens a browser after successful launch. `start-volley-ui.cmd /deploy` updates Studio without opening a browser. `/restart` requests a restart even if the SHA matches.

When the update must wait for a job or another launch, the command returns `QUEUED`, the reason, the worker PID and a log path under `.studio/deploy/.studio-runtime/launches/`. The worker rechecks `origin/develop` once Studio is free. Run `start-volley-ui.cmd /status` to check progress. `ACTIVE` shows the current step and launcher PID. `LAST` shows the last result. A separate line gives the running Studio PID and SHA, `shutdown_safe` and job count. The deferred request lasts for the lifetime of the worker.

The Windows installer stores projects in .volleyball-studio/data under the installation directory. Updates preserve local data. Interactive upgrades from an older version can move existing projects on the same drive. Copy any projects you want to keep outside the installation before uninstalling. Uninstall deletes local projects, uploads, caches and logs. Silent uninstall skips the warning. Original videos and exports outside the installation are preserved.
