# Code signing policy

**Proposed policy; application not yet submitted and SignPath Foundation approval not obtained.** Release v1.01 is unsigned. Proposed provider: [SignPath.io](https://about.signpath.io/) and certificate provider [SignPath Foundation](https://signpath.org/). This does not imply acceptance.

## Maintainers

The project owner [Amazomic](https://github.com/Amazomic) is the initial author, reviewer and proposed release approver. Contributions by non-committers require review. All maintainers must enable MFA for GitHub and SignPath before activation. Each signing request requires explicit approval in SignPath; automation may submit but never approve requests.

## Build and scope

The [GitHub Actions workflow](../.github/workflows/windows-installer.yml) is configured to build the v1.01 installer on a GitHub-hosted Windows runner from checked-out source. It pins the compiler hash and action commits. Signing uses the uploaded workflow artifact ID and trusted origin information.

Only the installer is in the initial proposed signing scope. The external archives contain a locally built Studio executable, models and vendor libraries, pinned by SHA-256. A signature on the installer is not a signature on those payload binaries. A trusted hosted Rust build and reproducible packaging pipeline are needed before signing Studio itself. Do not sign third-party binaries with the project certificate.

CUDA/cuDNN are proprietary components; the distribution also contains ONNX Runtime, OpenVINO, FFmpeg, Microsoft runtime libraries and third-party model weights. Inno Setup 6.7.4 has non-commercial compiler terms. Ask the Foundation to review eligibility of the distribution and external payloads and verify applicable redistribution rights. Do not activate signing unless accepted under the [Foundation terms](https://signpath.org/terms). The project currently has limited external reputation, which may affect acceptance.

## Privacy and installation

Studio performs match-video analysis locally. The installer does not upload match videos or analysis data. Installation may download named, checksum-pinned public release archives from GitHub; these requests are subject to [GitHub's privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement). The installer presents the installation workflow, creates requested shortcuts and registers uninstall. The Windows installer stores projects under .volleyball-studio/data in the installation folder. Interactive removal warns before deleting local projects. Silent removal deletes the same private data. External originals and exports stay in place.

## Activation checklist

1. Apply at https://signpath.org/apply.html as the project owner. Obtain approval of the project and its dependencies.
2. Confirm MFA and configure trusted GitHub build origin, reviewed master branch, manual approval and an artifact configuration limited to the installer EXE. Enforce product name Volleyball Studio and version 1.01.
3. Validate the hosted unsigned build in develop using .github/workflows/windows-installer.yml. Only after explicit release approval should the reviewed signing workflow be merged to master.
4. Configure SIGNPATH_API_TOKEN as an Actions secret, plus repository variables SIGNPATH_ORGANIZATION_ID, SIGNPATH_PROJECT_SLUG, SIGNPATH_POLICY_SLUG and SIGNPATH_ARTIFACT_CONFIG_SLUG using approved values. Set SIGNPATH_ENABLED to true only after approval.
5. On the reviewed master branch, run the workflow with request_signing enabled. Approve the signing request manually, verify Authenticode and product metadata, test the exact signed installer, and publish it with updated checksums and release notes.

Signing is not active and no signing credentials or certificates are configured. The develop workflow builds unsigned installer candidates only; requesting production signatures remains blocked until Foundation approval and an explicitly reviewed master release. A valid signature establishes publisher identity but does not guarantee immediate Microsoft SmartScreen reputation.
