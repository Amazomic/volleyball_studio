# Production release contract

Mandatory for every stable release, pre-release, hotfix and replacement of published assets. This policy supplements [AGENTS.md](../AGENTS.md) and [delivery policy](AGENT_DELIVERY_POLICY.md); it does not authorize changes to master or publishing without the owner's instruction.

## 0. Single local release entry point

Every owner-authorized version is delivered using [scripts/release-volley.ps1](../scripts/release-volley.ps1). The agent must not manually assemble or publish the release as an alternate workflow. Run the following on HOME-PC with Windows PowerShell, Python 3.11+, Git, authenticated gh, Rust/Node, and Docker Desktop (Linux containers with GPU access). Inno Setup is discovered or fetched using a pinned checksum and verified publisher signature. No GitHub Actions are dispatched.

    powershell -ExecutionPolicy Bypass -File scripts/release-volley.ps1 -Version 1.03 -Plan
    powershell -ExecutionPolicy Bypass -File scripts/release-volley.ps1 -Version 1.03 -NotesFile C:/release-notes/v1.03.md

The first command reads the actual latest stable GitHub release in Amazomic/volleyball_studio and reports the full previous-to-develop delta, commit log and changed files. The agent reviews net user-visible changes, compatibility and known limitations. The notes file is English Markdown; its first line must be Reviewed develop: followed by the full SHA printed by Plan, then sections What's new and Compatibility. The script refuses stale notes or a divergent master and records the reviewed notes before merging. Notes are not raw commit subjects. The version is the next user-requested version, never inferred from date or another repository.

The second command uses an isolated source clone and ignored .studio/release-work and .studio/release-cache directories; runs check-all; merges the reviewed develop into master and atomically pushes both branches before building platform artifacts; builds Windows EXE, Linux DEB and Snap from that frozen master commit. Windows upgrades retain local projects and the launch mutex. Interactive upgrades can move previous project data into the installation folder. Uninstall removes the private application directory after the shutdown guard passes. The stable predecessor supplies hash-verified model/CUDA/runtime inputs only; application binaries are always rebuilt. Changed tracked models or a changed model archive pin block reuse until explicitly refreshed. It exercises Windows clean installation, upgrade, guarded uninstall, online range/resume and verified cache; Linux clean installation, upgrade, GPU inference and export, uninstall/data preservation; Snap metadata, packaging and refresh/rollback guards. It requires all gate receipts, checks nine exact asset names and SHA-256 values, creates an annotated tag and GitHub draft, verifies uploaded digests, publishes stable Latest, probes the actual public download ranges and reads back the release. A failed gate does not create a tag or publish. A failed post-publication range check attempts to return the release to draft and reports failure. Published tags are never moved. After publication it records evidence in develop and calls `start-volley-ui.cmd /deploy` for the latest `origin/develop`. If Studio is busy, check `/status` for the deferred launch and verify the live SHA before claiming deployment.

Use -Rehearse with a clean task checkout and reviewed notes to run the same local build/test stages against an isolated candidate without pushing branches, creating tags, uploading assets or publishing. The rehearsal is not a release and cannot be used as evidence of a published master build. Use -WorkDirectory for a new attempt; preserve previous evidence and failed drafts instead of overwriting them. -CacheDirectory reuses verified baseline downloads and wheel hashes. -Compiler and -DeploymentRoot may override discovered paths; the default deployment root is the project's existing clean Windows deployment clone. Work is retained under .studio/release-work, with evidence.json, installer test logs and checksums. The source clone is not the live Studio. Existing user installations/shortcuts are protected: installer tests require a clean test account. The Snap package is uploaded to GitHub; strict native Snap runtime/Store promotion and real-match quality are separate checks, explicitly disclosed rather than claimed.

## 1. Track changes during development

- Every accepted user-visible increment must have a clear commit subject and commit details or a task record describing the outcome, affected area, evidence and limitations.
- Record breaking changes, required reanalysis/data migration, installation or update behavior, dependency/model changes and known regressions explicitly. Internal refactors and verification-only commits are not features.
- The release coordinator owns one versioned record at `docs/releases/<tag>.md`. Create it on develop before preparing the release. Preserve previous records; corrections must be dated and distinguish original release contents from later asset revisions.

## 2. Establish the exact release delta

1. Fetch tags and remote heads. Inspect GitHub Releases (including drafts/pre-releases as appropriate) and store channels. Select the immediately preceding **published** version on the intended release line; never infer it from lexical tag sorting, migration/backup tags or current develop. For a stable release compare with the previous stable release and, if relevant, also show changes since the latest beta. For a first stable release use the previous published beta or documented initial baseline. If historical releases were removed, use a verified historical record/tag and disclose this.
2. Resolve both tags/refs to full commit SHAs. Confirm the baseline is an ancestor of the candidate; if not, inspect divergence and document the intended comparison rather than silently selecting another tag.
3. Review the complete range, not just recent commits:

   ```sh
   git fetch origin --tags
   git rev-parse "<previous-tag>^{commit}"
   git rev-parse "<candidate-ref>^{commit}"
   git merge-base --is-ancestor <base-sha> <candidate-sha>
   git log --no-merges --format="%h %s" <base-sha>..<candidate-sha>
   git diff --stat <base-sha> <candidate-sha>
   git diff --name-status <base-sha> <candidate-sha>
   ```

4. Cross-check merge resolutions, reverts, actual code and commit history. Group net user-visible outcomes; omit reverted work, duplicates, test-only and internal housekeeping unless they affect users. Do not list features that exist only in develop or in a different platform build.
5. Freeze the reviewed candidate after the release record is integrated. Avoid self-referential SHA fields: the source record can identify its previous tag and reviewed feature range, while the actual final tagged source SHA is recorded in build provenance and verified at publication. If the candidate advances, repeat the comparison and review.

## 3. Prepare the versioned release record and public notes

Required content (omit empty feature categories):

- Version, intended channel, previous release tag and baseline SHA; comparison link or exact reviewed range.
- **What's new** first: key user-visible features, improvements and fixes, grouped by match analysis, player identification/statistics, review/UI, montage/export and installation/update as applicable. Describe outcomes in plain English for public GitHub notes; do not paste raw commit logs, developer task history or long installation reports.
- Compatibility, breaking changes, whether previous analysis must be recalculated, migration/backup steps, known limitations and workarounds. Say explicitly when no such changes were found; do not promise compatibility without evidence.
- Short platform-specific download/install/update instructions with exact published filenames and supported OS/architecture. Distinguish tested targets from intended targets.
- Verification/provenance: source SHA per native payload and installer, versions/revisions, checksums, test evidence, signature status and platform/channel availability. Keep detailed logs in linked evidence rather than the public summary.
- Full changelog link for the verified previous-to-current comparison. Record any platform lag or separately updated installer assets explicitly. Do not describe a Snap edge build as a stable release.

The public GitHub description is the user-facing projection of this record, not an installer build log. Use the same reviewed changes and limitations; update the record and description together when published assets change. Public notes must retain previous important changes when adding a dated hotfix.

## 4. Release gate and publication

- No new release or asset replacement until the owner authorizes it. Follow the normal isolated task/integration workflow; do not merge/push master or create tags merely to prepare documentation.
- All releases, including pre-releases and hotfixes, originate exclusively from master. Integrate the reviewed develop candidate into master and publish that merge to origin/master before building release artifacts. Freeze the exact origin/master commit; build all platform payloads from that commit, verify their provenance, then create the release tag on that commit and publish. Never publish release artifacts or tags directly from develop or a task branch.
- Run applicable full gates in [TESTING.md](TESTING.md), then build each platform from the frozen source, with version and artifact provenance. Verify SHA-256, signing status, clean installation, upgrade from previous supported version, uninstall/data preservation, launch, model/runtime acquisition, inference and export as applicable. Record actual results and NOT TESTED items separately. Do not assert production readiness or real-match accuracy from synthetic tests.
- Require successful applicable CI checks and artifact checks for the intended channel. When GitHub Actions are disabled or the owner instructs not to use them, run the applicable gates locally and record the results; do not enable or dispatch GitHub Actions. Failed or missing checks block a production-ready release; an explicitly authorized limited/beta publication must disclose the exception and unavailable checks. Do not silently substitute stale binaries.
- Prepare a GitHub draft, attach verified assets, check tag/version/source agreement, checksums, release notes and download links. Publish only after review. Promote Snap channels only after verification of the exact revision; edge is not production stable. A partial-platform release must label the missing/older platform.
- After publication, read back the release and verify tag, body, assets, sizes/checksums and channel/revision where applicable. Record the exact published result. Never move a published tag or silently overwrite an asset; prefer a new version for runtime changes and document an explicitly authorized installer-only revision with new checksum and source provenance. If publication fails, stop and report the blocker; do not claim a successful release.

## 5. Existing release baseline

See [v1.01](releases/v1.01.md) for the initial tracked stable release. Historical beta records remain in this directory. The next release must compare against the appropriate published baseline and distinguish any installer-only or platform-specific changes from the application delta.
