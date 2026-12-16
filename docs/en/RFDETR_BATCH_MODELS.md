# RF-DETR Medium batch models

The Windows source launcher installs the exact previously verified RF-DETR Medium Batch 4 (FP32) and Batch 8 (FP16, FP32 inputs/outputs) ONNX artifacts using the Rust model installer. No Python, NumPy, ONNX graph conversion or pip installation is required for these models.

From the repository root:

```powershell
cargo run --manifest-path rust/Cargo.toml -p volley-model-tools --release --offline --locked -- --rfdetr-batches
```

The installer reuses valid existing models. If either is missing or fails SHA-256 verification, it downloads the existing [v1.03 model archive](https://github.com/Amazomic/volleyball_studio/releases/download/v1.03/Volleyball-Studio-v1.03-models.zip) once, verifies its SHA-256, extracts only the required entries and verifies each ONNX file before atomically replacing its destination. The source RF-DETR model and inference configuration are unchanged.

For an offline installation from an existing copy of the exact archive, append `--archive PATH`. The same checksum checks apply. The archive is approximately 447 MB; curl is required for HTTPS downloads. An invalid archive or ONNX file fails installation without replacing previously existing models.

| Artifact | SHA-256 |
| --- | --- |
| Model archive | `ca58bad201927d0dfc7f427c40baa9ac1f36d72eaa45df0a6d9102b7224bf35d` |
| `rf-detr-medium-batch4.onnx` | `9055ef9b1b76b79412069590654baf913cd173972be4ff4686c1535bb021e1f6` |
| `rf-detr-medium-batch8-fp16.onnx` | `f6b2a35ee7f157d7f7d7a0d93f5a16e5e32dd05975ab05553464257456057b6e` |

The previous graph generation implementation remains in Git history. This installation change does not publish or modify a Studio release.
