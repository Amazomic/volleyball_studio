# Volleyball Studio — Snap 1.01

Publisher: amazomic. Name: volleyball-studio. Version: 1.01.
The application is MIT-licensed; see the packaged Debian dependency copyright
notices and source-package manifests for third-party components.

The first package is built from the SHA-256 verified Linux DEB 1.01-2:
b5aef8d4d8d242fcc12d52aacac18424f19d53f789ea1bdb78b9b18460cce427.
Its native application payload remains the already verified Linux build
f03642c08ece971f9de0106c101c60573b0eb549. The launcher and GTK packaging are
separate changes. On a Linux amd64 packaging machine with Docker, snapd,
dpkg-deb, Python 3 and PyYAML:

    bash snap/stage-gui.sh /absolute/path/gui
    bash snap/prepare-payload.sh "$PWD" /absolute/path/volleyboll_studio_v1.01_online_installer.deb b5aef8d4d8d242fcc12d52aacac18424f19d53f789ea1bdb78b9b18460cce427 /absolute/path/gui /absolute/path/payload f03642c08ece971f9de0106c101c60573b0eb549
    snap pack /absolute/path/payload /absolute/path/output

The payload preparer validates the DEB identity and hash, then converts
snap/snapcraft.yaml into the metadata of the staged snap. The GUI staging
script records the exact Debian dependency source versions and copyright
files. The DEB archive, staged packages and build outputs must remain
outside the source checkout. The initial candidate was assembled with
snap pack rather than a new Rust build.

Strict confinement uses network, network-bind, home, desktop, desktop-legacy,
x11, wayland and opengl; removable-media is optional and is not
automatically connected. Access to hidden files and arbitrary external paths
is restricted. CUDA requires a compatible NVIDIA driver. Runtime downloads
are verified against the existing SHA-256 lock. All downloaded components,
projects and logs are contained within Snap's managed user directories.
The snapshot exclusions remove the large caches and extracted runtimes
from automatic snapshots. Normal removal retains a snapshot of project
data; snap remove --purge volleyball-studio also skips the snapshot.
Do not uninstall an existing DEB or migrate its project data automatically.
The DEB and Snap data roots are independent.

Run snap/test-native.sh /absolute/path/test-output only against a fresh,
isolated, running strict Snap installation with no projects. It checks
actual nine-frame CUDA inference for both models, montage export, and
the original fixture hash. Test installation/removal and any required
system authorization separately. Validate the package and Store review
before promoting a candidate to stable. The initial native GPU and
montage smoke ran on Ubuntu 26.04, RTX 5070 Ti Laptop GPU, NVIDIA 595.99.02.
No full real-match analysis, removable-media workflow, other distributions,
or all graphical file-picker interactions have been verified.

Hosted develop builds produce a new Linux binary and DEB at the exact checked-out SHA; the Snap payload validator rejects mismatched source metadata. GitHub Actions retains both artifacts and uploads only to latest/edge after the build and packaging checks. The store credential must be restricted to volleyball-studio and latest/edge. CUDA tests still require a physical NVIDIA GPU.

## Automatic updates from develop

The workflow .github/workflows/snap-develop.yml runs on every push to develop
and can be dispatched manually. The Rust/WASM build takes committed source
from exactly GITHUB_SHA; the package carries the full SHA in BUILD-INFO.json
and the visible Snap version is 1.01-dev.<first 12 SHA characters>. The
workflow tests the launcher, upgrade and rollback, validates the DEB and Snap,
retains checksummed artifacts, skips a superseded commit before publication,
and verifies the exact expected edge version using the public Store API.
Only latest/edge is published automatically. Promote the same reviewed revision
to beta/candidate/stable after native acceptance; do not rebuild between channels.

For the initial GitHub setup, the owner must resolve any GitHub Actions
billing/account lock and create a scoped Snap Store credential. On a trusted
desktop, authenticate interactively using Ubuntu One:

    umask 077
    snapcraft export-login --snaps=volleyball-studio --channels=latest/edge \
      --acls=package_access,package_push,package_update,package_release \
      /absolute/private/path/volley-edge.credentials
    gh secret set SNAPCRAFT_STORE_CREDENTIALS --repo Amazomic/volleyball_studio \
      < /absolute/private/path/volley-edge.credentials

Do not commit or print credentials, or reuse an unrestricted publisher login.
Remove the temporary exported credential after confirming the secret is present;
rotate it before expiry. Re-run the workflow after the account lock is resolved.

The launcher keeps project data in $SNAP_USER_COMMON/share/volleyball-studio/data.
Each native application release remains a portable bundle with its own executable
and tools, as required by the Rust portable-bundle contract. Extracted dependencies
are shared under dependencies/<SHA-256 of runtime.lock.tsv>; completed downloads
are cached under $SNAP_USER_COMMON/cache/volleyball-studio/downloads/<archive SHA-256>.
A matching legacy extraction is imported using hard links without moving the
original directories. A changed lock is staged and verified before publication;
unchanged archives are reused by SHA-256. Previous dependency sets and legacy
release directories remain available for rollback. They are excluded from
automatic snapshots; project data is not excluded. No automatic deletion of
previous release directories or dependency sets is performed.

Snap tracks the native application in its application cgroup. The launcher
refuses to open a different build while an older owned server is running;
finish active tasks and close its browser tabs first. Do not force a refresh
while analysis is active. Snap's normal refresh and revert commands manage the
installed package; common project data is not rolled back. Backward compatibility
of data schema changes must be tested separately before stable promotion.

    snap info volleyball-studio
    snap refresh --list
    snap refresh volleyball-studio
    snap revert volleyball-studio

The isolated regression test scripts/ci/test_snap_refresh.sh uses small
synthetic model/runtime archives, a mock HTTP response, and an isolated process.
It must pass before packaging. Native CUDA, actual snapd refresh/revert and
project-schema compatibility require separate real-installation acceptance.
