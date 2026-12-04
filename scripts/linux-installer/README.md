# Linux x86_64 online DEB (v1.01)

Install or update with the graphical package manager or sudo apt install ./volleyball-studio_1.01_amd64.deb. The package revision is 1.01-1. Debian 12+, Ubuntu 24.04+ and Mint 22+ are intended targets (glibc >= 2.36). No AppImage, FUSE or disk mounting is required.

Launch Volleyball Studio from the applications menu as a normal user. The system Zenity dependency provides a progress window immediately: preparing files, downloaded MiB and percentage, SHA-256 verification, extraction, server startup, CUDA checks. The browser opens when ready. First launch requires approximately 2.47 GB of downloads from GitHub and pinned PyPI URLs. Downloads resume from cache on retry; no Python or Rust installation is required. FFmpeg and FFprobe are bundled. The compatible NVIDIA driver remains a system dependency.

Projects stay under ${XDG_DATA_HOME:-$HOME/.local/share}/volleyball-studio/data and verified downloads under ${XDG_CACHE_HOME:-$HOME/.cache}/volleyball-studio/v1.01. The existing native binary and runtime cache can be reused by an installer-only update. Removing the DEB preserves user data. The final browser tab triggers the existing cooperative shutdown lifecycle.

Build: scripts/linux-installer/Dockerfile pins the Rust bookworm image digest; build-release.sh builds DEB candidates. scripts/ci/test_linux_installer.sh checks GPU inference and export in a disposable Linux GPU environment. The draft release-linux.yml is intentionally outside .github/workflows until a repository owner grants workflow scope. GitHub-hosted CI produces candidates, not GPU-certified releases.

Windows assets are unaffected. BUILD-INFO.json identifies the native binary's exact source SHA. Installer-only revisions may reuse a previously verified binary.
