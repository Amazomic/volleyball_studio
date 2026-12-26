# RTMPose in Volleyball Studio

Current Rust contract, checked against `70159494` (2026-11-27). [Architecture](../RUST_ARCHITECTURE.md) · [Index](../README.md).

RTMPose-M Body7 (ONNX, 256 × 192, 17 COCO joints) estimates player poses on a CUDA GPU. VBallNet, Ball Stabilizer, Rally Detector and Touch Detector preliminarily determine play intervals and touch candidates. RF-DETR Medium measures player boxes in the selected intervals; tracking and box stabilization provide regions for RTMPose. Crops come from the original video resolution, not the downscaled RF-DETR input. Rally processing may overlap; saved results are checked against the source and version.

## Observation frequency

| Setting | Default | At 30 FPS |
|---|---:|---:|
| RF-DETR: frame stride | 1 | 30 measurements/s |
| RTMPose near a touch candidate | 1 | 30 measurements/s |
| RTMPose for other players and outside the touch window | 10 | 3 measurements/s |

Poses are enabled by default. Individual run settings may differ. Skeleton interpolation is not a new model measurement. A missing observation does not mean the player is absent; a Track ID is not a confirmed athlete identity.

## Consumers and storage

Versioned pose evidence (`native_gpu_pose_runs/<id>/`) is saved with checksums and provenance. Touch Attribution associates stabilized-trajectory candidates with tracks, geometry and poses and refines the touch type. An uncertain type remains unknown; automated results are not manual confirmation. Preview shows saved and permitted interpolated skeletons. CPU replay does not run GPU inference when compatible evidence is available.

Owners: [profile and orchestration](../../rust/volley-app/src/studio_pipeline.rs), [pose sampling](../../rust/volley-app/src/cpu_retrack/pose_refinement.rs), [early pass](../../rust/volley-app/src/cpu_retrack/pose_refinement/early.rs).

## Installation and verification

Weight installer: `cargo run --manifest-path rust/Cargo.toml -p volley-model-tools --release --locked` from the repository root. The Rust installer uses curl for HTTPS downloads, verifies the archive and ONNX SHA-256 checksums, replaces the model atomically and does not download an already verified file again. Python is not required for this installation. The GPU requires compatible ONNX Runtime CUDA. See [deployment](../RUST_DEPLOYMENT.md).

Quality for distant and occluded players, touch-type precision/recall, pose coverage and VRAM require independent evaluation on annotated matches. Historical results are available in Git and the migration log but do not replace current evaluation.
