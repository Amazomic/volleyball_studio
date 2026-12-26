# Windows storage

For Windows development keep task worktrees in .studio/wt, the clean deployment clone in .studio/deploy, projects in .studio/data and libraries in .studio/native-deps. Release builds use .studio/release-work and .studio/release-cache. Git and Docker exclude these directories. Open start-volley-ui.cmd from the main checkout.

The Windows installer stores projects in .volleyball-studio/data under the installation directory. Updates preserve local data. Interactive upgrades from an older version can move existing projects on the same drive. Copy any projects you want to keep outside the installation before uninstalling. Uninstall deletes local projects, uploads, caches and logs. Silent uninstall skips the warning. Original videos and exports outside the installation are preserved.
