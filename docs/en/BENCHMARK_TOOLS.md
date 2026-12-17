# Native Rust benchmark and maintenance tools

Run commands from the repository root. Build benchmarks in release mode. All video and output paths must be explicit and must refer to development fixtures outside the live project and results directories. Set `ORT_DYLIB_PATH` to an absolute path to the native ONNX Runtime library and make its CUDA dependencies available on the native platform for CUDA benchmarks. FFmpeg and FFprobe must be on PATH. The optional `--models` path selects an external model directory; it defaults to the repository's `models/` directory.

## Detector and pose benchmarks

The three experimental model comparisons share `rust/volley-inference/examples/benchmark_models.rs` and `benchmark_support/mod.rs`. They do not change the production detector or analysis pipeline.

- Native-resolution comparison of RTMDet-Nano and RF-DETR Medium, both with RTMPose-M, on a full-resolution source of at least 1920×1080. Default: 200 samples, stride 12, full frame plus six overlapping tiles. Use `--tile-mode single` for one view. Outputs: two annotated MP4 files and `results.json`.
- Detector pose-point comparison: native 1920×1080 at 60 fps, four RTMDet views versus a single RF-DETR view; shared RTMPose-M, confidence thresholds 0.20/0.36/0.50, eight confident joints and required torso evidence. Default: every frame; use `--frames` or `--sample-stride` to limit the experiment and `--no-video` to suppress video output. Outputs: `metrics.json` and optional annotated MP4 files.
- Pose model comparison: `detect` creates `shared_detections.json` once; `rtmpose`, `rtmpose_l384` and `vitpose` reuse the same proposals and source/start frame. Default: CUDA, 300 frames, start frame 0; `--device cpu` explicitly requests CPU, and `--frames 0` means the complete remaining source. Each pose stage writes an annotated MP4 and a JSON report. Provide external paths for alternate model weights.

```powershell
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- native-resolution --source <video> --out <dir> --rtmdet <nano.onnx>
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- detector-pose-points --source <video> --out <dir> --rtmdet <nano.onnx> --frames 200 --no-video
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- pose-models --stage detect --source <video> --out <dir>
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- pose-models --stage rtmpose --source <video> --out <dir>
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- pose-models --stage rtmpose_l384 --source <video> --out <dir> --rtmpose-l384 <model.onnx>
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- pose-models --stage vitpose --source <video> --out <dir> --vitpose <model.onnx>
```

All GPU comparisons require the corresponding real weights; missing weights fail explicitly. FFmpeg decoding/encoding and Rust pixel-center bilinear sampling replace OpenCV. Timing and rendering are not bit-identical to historical OpenCV reports. Do not interpret joint coverage as accuracy or mAP, or compare timing across different backends without a new controlled measurement.

## CPU tools

```powershell
cargo run --manifest-path rust/Cargo.toml -p volley-core --release --example benchmark_interpolation_quality -- <folder>
cargo run --manifest-path rust/Cargo.toml -p volley-core --release --example audit_native_touch_refs -- <tracked.jsonl> <touch.jsonl>
cargo run --manifest-path rust/Cargo.toml -p volley-core --release --example prune_stale_quick_reel_uploads -- --root <sandbox>/quick_reels --expected-latest-id <id>
```

Interpolation quality reads `stride_1.jsonl`, `stride_2.jsonl`, `stride_5.jsonl` and `stride_10.jsonl`, checks identical detector observations on sample frames and writes `quality.json`. This is a standalone reproduction of the historical benchmark, not a second production interpolation implementation.

The touch audit streams JSONL, reports source SHA-256 digests and violations, and exits nonzero for invalid frame order, absent tracks, or missing ball evidence. Unknown player attribution is reported separately. It never writes evidence.

Quick Reel maintenance is dry-run by default; add `--apply` only for intentional deletion. It is limited to the canonical isolated `~/.cache/volley-rust-sandbox/quick_reels` directory and the explicitly supplied current run ID. It validates metadata, excludes current sources and links/reparse points, and revalidates each candidate before removal. It never removes originals or prepared-video caches. Do not run it concurrently with Quick Reel mutations. Tests use temporary directories only.

## Targeted tests

```powershell
cargo test --manifest-path rust/Cargo.toml -p volley-inference --example benchmark_models --offline --locked
cargo test --manifest-path rust/Cargo.toml -p volley-core --example benchmark_interpolation_quality --example audit_native_touch_refs --example prune_stale_quick_reel_uploads --offline --locked
```
