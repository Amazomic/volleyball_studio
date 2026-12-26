# Preparing changes for a stable release

Before the release, review the complete difference from the previous published version using the first command. Keep the English changes in [v1.04.md](v1.04.md) and the matching Russian translation in the other language tree. Use the requested version for the filename and both commands.

```powershell
powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File scripts/release-volley.ps1 -Version 1.04 -Plan
powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File scripts/release-volley.ps1 -Version 1.04
```

Group the visible improvements by feature under `## What's new`. Use Markdown bullets starting with `- `. Describe outcomes in your own words. The script rejects common commit log formats. It publishes only this section on GitHub. Put compatibility, migration requirements and limitations under `## Compatibility`. They remain in the full release record along with downloads, source revisions and checksums.

The last commit touching the English file must be the reviewed tip of `develop`. If it advances, review the new changes before releasing. An external `-NotesFile` must begin with `Reviewed develop: <SHA>` using the full hash from the plan.

Run the second command only for an authorized release. Docker Desktop is required for DEB and Snap. The script reports its status, starts it if necessary and checks Linux container mode. Release checks use `check-all.ps1 -ReleaseCpu` and open the installed models on CPU. The six CUDA and NVDEC hardware checks remain part of the default development suite. The pipeline uses existing Git and GitHub credentials. It verifies the candidate before merging, builds from the published master commit, verifies all nine assets, publishes and deploys Studio. A nonzero exit means some stage failed. Keep the directory printed as `RELEASE_WORK`. Use `-Resume -WorkDirectory <path>` only for an existing verified draft.
