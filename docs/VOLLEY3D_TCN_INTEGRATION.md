# Experimental Volley3D-style TCN for CPU Touch postprocessing

> **Status: unfinished and unavailable in the current Studio workflow.** This
> document records an experiment, not a supported analysis algorithm. The TCN
> selector is not exposed in Studio, and TCN scores are not consumed by the
> CPU Touch stream. The Rust loader and feature helpers are incomplete
> infrastructure; they do not make this algorithm operational.

Reference: https://arxiv.org/abs/2610.38358, supplementary B.5 (2026).
This project does not include the paper authors' model weights or claim their
reported F1.

No official trained checkpoint is bundled. The repository's standalone
Python trainer and reviewed-label exporter have been removed. There is no
supported in-repository workflow for producing a TCN checkpoint.

## Experimental model contract

Expected model file: models/volley3d_touch_tcn.onnx.

- ONNX input: trajectory, float32 [1,4,17].
- ONNX output: probabilities, float32 [1,1,17] after sigmoid.
- Experimental architecture: Conv1D(4->128,k5), BN/ReLU/Dropout(0.5),
  residual TCN blocks with 128 channels/dilation 2 and 256 channels/dilation 4
  (two convolutions per block, k5), then Conv1D(256->1,k1) and sigmoid.

These shapes describe the unfinished adapter only. They do not imply that
model predictions participate in published CPU Touch events. Do not select
or rely on trajectory_tcn for production analysis.
