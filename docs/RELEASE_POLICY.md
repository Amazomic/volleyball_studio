# Production release contract

Mandatory for every stable release, pre-release, hotfix and replacement of published assets. This policy supplements [AGENTS.md](../AGENTS.md) and [delivery policy](AGENT_DELIVERY_POLICY.md); it does not authorize changes to master or publishing without the owner's instruction.

## 1. Track changes during development

- Every accepted user-visible increment must have a clear commit subject and an entry in [RUST_MIGRATION.md](RUST_MIGRATION.md) describing the outcome, affected area, evidence and limitations. The integrator owns this journal; do not maintain a second mutable development changelog.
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

4. Cross-check merge resolutions, reverts, actual code and the migration journal. Group net user-visible outcomes; omit reverted work, duplicates, test-only and internal housekeeping unless they affect users. Do not list features that exist only in develop or in a different platform build.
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
