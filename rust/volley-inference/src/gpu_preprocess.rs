use mini_cuda::{
    driver::{try_init_driver, DriverApi},
    nvrtc::{nvrtcProgram, nvrtcResult, try_init_nvrtc},
    CUevent, CUfunction, CUmodule, CUresult, CUstream,
};
use ort::value::Tensor;
use std::{
    ffi::{c_void, CString},
    ptr,
    sync::{Mutex, OnceLock},
};

const MAX_NVRTC_LOG_BYTES: usize = 1024 * 1024;

fn nvrtc_log_capacity(bytes: usize) -> Result<usize, String> {
    if !(1..=MAX_NVRTC_LOG_BYTES).contains(&bytes) {
        return Err(format!(
            "NVRTC compilation log size is invalid: {bytes} bytes"
        ));
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug)]
pub struct Nv12View {
    pub ptr: u64,
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
}

impl Nv12View {
    pub fn validate(&self) -> Result<(), String> {
        if self.ptr == 0
            || self.pitch < self.width
            || self.pitch > 65536
            || !(2..=16384).contains(&self.width)
            || !(2..=16384).contains(&self.height)
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
            || self
                .pitch
                .checked_mul(self.height)
                .and_then(|bytes| bytes.checked_mul(3))
                .is_none_or(|bytes| bytes > 1024 * 1024 * 1024)
        {
            return Err("CUDA NV12 frame geometry is invalid".into());
        }
        Ok(())
    }
}

fn cuda(result: CUresult, operation: &str) -> Result<(), String> {
    if result == CUresult::CUDA_SUCCESS {
        Ok(())
    } else {
        Err(format!("{operation}: {result:?}"))
    }
}

pub fn bind_cuda_thread() -> Result<(), String> {
    mini_cuda::bind_primary_ctx_for_device(0)
        .map_err(|error| format!("Bind CUDA pose worker context: {error}"))
}

fn ensure() -> Result<&'static DriverApi, String> {
    mini_cuda::bind_primary_ctx_for_device(0)
        .map_err(|error| format!("Bind CUDA preprocessing context: {error}"))?;
    try_init_driver().ok_or_else(|| "CUDA driver is unavailable".into())
}

pub fn free_memory_mib() -> Result<u32, String> {
    let driver = ensure()?;
    let (mut free, mut total) = (0, 0);
    cuda(
        unsafe { (driver.cuMemGetInfo_v2)(&mut free, &mut total) },
        "Query free CUDA memory",
    )?;
    if total == 0 || free > total {
        return Err("Invalid CUDA memory report".into());
    }
    u32::try_from(free / (1024 * 1024)).map_err(|e| e.to_string())
}

fn compile_ptx() -> Result<Vec<u8>, String> {
    static COMPILED_PTX: OnceLock<Mutex<Option<Vec<u8>>>> = OnceLock::new();
    let mut cached = COMPILED_PTX
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| "NVRTC PTX cache was poisoned")?;
    if let Some(ptx) = cached.as_ref() {
        return Ok(ptx.clone());
    }
    let api = try_init_nvrtc().ok_or("CUDA NVRTC compiler is unavailable")?;
    let source = CString::new(include_str!("gpu_preprocess.cu"))
        .map_err(|error| format!("CUDA preprocessing source: {error}"))?;
    let name = CString::new("volley_zero_copy.cu").unwrap();
    let option = CString::new("--gpu-architecture=compute_80").unwrap();
    let options = [option.as_ptr()];
    let mut prog: nvrtcProgram = ptr::null_mut();
    let result = unsafe {
        (api.nvrtcCreateProgram)(
            &mut prog,
            source.as_ptr(),
            name.as_ptr(),
            0,
            ptr::null(),
            ptr::null(),
        )
    };
    if result != nvrtcResult::NVRTC_SUCCESS {
        return Err(format!(
            "CUDA preprocessing NVRTC initialization: {result:?}"
        ));
    }
    let outcome = (|| {
        let result =
            unsafe { (api.nvrtcCompileProgram)(prog, options.len() as i32, options.as_ptr()) };
        if result != nvrtcResult::NVRTC_SUCCESS {
            let mut bytes = 0usize;
            let size_status = unsafe { (api.nvrtcGetProgramLogSize)(prog, &mut bytes) };
            let diagnostics = if size_status == nvrtcResult::NVRTC_SUCCESS {
                match nvrtc_log_capacity(bytes) {
                    Ok(size) => {
                        let mut log = vec![0u8; size];
                        let read_status =
                            unsafe { (api.nvrtcGetProgramLog)(prog, log.as_mut_ptr().cast()) };
                        if read_status == nvrtcResult::NVRTC_SUCCESS {
                            String::from_utf8_lossy(&log).into_owned()
                        } else {
                            format!("NVRTC compilation log read failed: {read_status:?}")
                        }
                    }
                    Err(error) => error,
                }
            } else {
                format!("NVRTC compilation log size unavailable: {size_status:?}")
            };
            return Err(format!(
                "CUDA preprocessing compilation: {result:?}: {}",
                diagnostics
            ));
        }
        let mut size = 0usize;
        let result = unsafe { (api.nvrtcGetPTXSize)(prog, &mut size) };
        if result != nvrtcResult::NVRTC_SUCCESS || !(1..=8 * 1024 * 1024).contains(&size) {
            return Err("CUDA preprocessing PTX exceeds validated bounds".into());
        }
        let mut bytes = vec![0u8; size];
        let result = unsafe { (api.nvrtcGetPTX)(prog, bytes.as_mut_ptr().cast()) };
        if result != nvrtcResult::NVRTC_SUCCESS {
            return Err(format!("Read CUDA preprocessing PTX: {result:?}"));
        }
        Ok(bytes)
    })();
    let _ = unsafe { (api.nvrtcDestroyProgram)(&mut prog) };
    if let Ok(ptx) = &outcome {
        *cached = Some(ptx.clone());
    }
    outcome
}

fn pose_visibility_metadata(
    masks: &[Option<Vec<[f64; 4]>>],
    width: usize,
    height: usize,
) -> Result<(Vec<i32>, Vec<[i32; 4]>), String> {
    let edge = |value: f64, size: usize| {
        let (mut left, mut right) = (0, size);
        while left < right {
            let middle = (left + right) / 2;
            if (middle as f64 + 0.5) / (size as f64) < value {
                left = middle + 1;
            } else {
                right = middle;
            }
        }
        left as i32
    };
    let mut offsets = Vec::with_capacity(masks.len() * 2);
    let mut rectangles = Vec::new();
    for mask in masks {
        if let Some(parts) = mask {
            offsets.push(rectangles.len() as i32);
            for &r in parts {
                if !r.iter().all(|v| v.is_finite()) || rectangles.len() >= 65536 {
                    return Err("Invalid RTMPose visibility metadata".into());
                }
                rectangles.push([
                    edge(r[0], width),
                    edge(r[1], height),
                    edge(r[2], width),
                    edge(r[3], height),
                ]);
            }
            offsets.push(rectangles.len() as i32);
        } else {
            offsets.extend([-1, -1]);
        }
    }
    Ok((offsets, rectangles))
}
pub struct GpuPreprocessor {
    module: CUmodule,
    ball: CUfunction,
    person: CUfunction,
    pose: CUfunction,
    reid_crop: CUfunction,
    canonical: CUfunction,
    stream: CUstream,
    ready: CUevent,
    pose_scratch: GpuBuffer,
}

impl GpuPreprocessor {
    pub fn new() -> Result<Self, String> {
        let driver = ensure()?;
        let ptx = compile_ptx()?;
        let mut module = ptr::null_mut();
        cuda(
            unsafe { (driver.cuModuleLoadData)(&mut module, ptx.as_ptr().cast()) },
            "Load CUDA preprocessing module",
        )?;
        let load = |name: &str| -> Result<CUfunction, String> {
            let mut function = ptr::null_mut();
            let symbol = CString::new(name).unwrap();
            cuda(
                unsafe { (driver.cuModuleGetFunction)(&mut function, module, symbol.as_ptr()) },
                "Load CUDA preprocessing kernel",
            )?;
            Ok(function)
        };
        let result = (|| {
            let mut stream = ptr::null_mut();
            cuda(
                unsafe { (driver.cuStreamCreate)(&mut stream, 1) },
                "Create CUDA preprocessing stream",
            )?;
            let mut ready = ptr::null_mut();
            if let Err(error) = cuda(
                unsafe { (driver.cuEventCreate)(&mut ready, 2) },
                "Create CUDA preprocessing event",
            ) {
                let _ = unsafe { (driver.cuStreamDestroy_v2)(stream) };
                return Err(error);
            }
            let assembled = (|| {
                Ok(Self {
                    module,
                    ball: load("ball_gray")?,
                    person: load("rfdetr_image")?,
                    pose: load("pose_crop")?,
                    reid_crop: load("reid_crop_bgr")?,
                    canonical: load("canonical_nv12")?,
                    stream,
                    ready,
                    pose_scratch: GpuBuffer::allocate(8 * 4 * std::mem::size_of::<f32>())?,
                })
            })();
            if assembled.is_err() {
                let _ = unsafe { (driver.cuEventDestroy_v2)(ready) };
                let _ = unsafe { (driver.cuStreamDestroy_v2)(stream) };
            }
            assembled
        })();
        if result.is_err() {
            let _ = unsafe { (driver.cuModuleUnload)(module) };
        }
        result
    }

    fn launch(
        &self,
        function: CUfunction,
        width: u32,
        height: u32,
        batches: u32,
        args: &mut [*mut c_void],
    ) -> Result<(), String> {
        let driver = ensure()?;
        cuda(
            unsafe {
                (driver.cuLaunchKernel)(
                    function,
                    width.div_ceil(16),
                    height.div_ceil(16),
                    batches,
                    16,
                    16,
                    1,
                    0,
                    self.stream,
                    args.as_mut_ptr(),
                    ptr::null_mut(),
                )
            },
            "Launch CUDA preprocessing",
        )
    }

    pub fn finish(&self) -> Result<(), String> {
        let driver = ensure()?;
        cuda(
            unsafe { (driver.cuEventRecord)(self.ready, self.stream) },
            "Record CUDA preprocessing completion",
        )?;
        cuda(
            unsafe { (driver.cuEventSynchronize)(self.ready) },
            "Wait for CUDA preprocessing before consuming or unmapping NVDEC pixels",
        )
    }

    pub fn canonical_frame(
        &self,
        frame: Nv12View,
        bit_depth: u8,
        chroma: u8,
        rotation: i32,
        full_range: bool,
    ) -> Result<(GpuBuffer, usize, usize), String> {
        if !matches!(bit_depth, 8 | 10 | 12)
            || !matches!(chroma, 1..=3)
            || !matches!(rotation, 0 | 90 | 180 | 270)
            || frame.ptr == 0
            || frame.width < 2
            || frame.height < 2
            || (frame.width | frame.height) & 1 != 0
            || frame.pitch < frame.width * if bit_depth > 8 { 2 } else { 1 }
        {
            return Err("CUDA source surface or orientation is invalid".into());
        }
        let (ow, oh) = if rotation == 90 || rotation == 270 {
            (frame.height, frame.width)
        } else {
            (frame.width, frame.height)
        };
        let len = ow
            .checked_mul(oh)
            .and_then(|v| v.checked_mul(3))
            .map(|v| v / 2)
            .ok_or("CUDA canonical surface too large")?;
        let output = GpuBuffer::allocate(len)?;
        let mut src = frame.ptr;
        let mut pitch = frame.pitch as i32;
        let mut sw = frame.width as i32;
        let mut sh = frame.height as i32;
        let mut dst = output.ptr;
        let mut ow_arg = ow as i32;
        let mut oh_arg = oh as i32;
        let mut orientation = rotation;
        let mut depth = i32::from(bit_depth);
        let mut chroma = i32::from(chroma);
        let mut range = i32::from(full_range);
        let mut args: [*mut c_void; 11] = [
            (&mut src as *mut u64).cast(),
            (&mut pitch as *mut i32).cast(),
            (&mut sw as *mut i32).cast(),
            (&mut sh as *mut i32).cast(),
            (&mut dst as *mut u64).cast(),
            (&mut ow_arg as *mut i32).cast(),
            (&mut oh_arg as *mut i32).cast(),
            (&mut orientation as *mut i32).cast(),
            (&mut depth as *mut i32).cast(),
            (&mut chroma as *mut i32).cast(),
            (&mut range as *mut i32).cast(),
        ];
        self.launch(self.canonical, ow as u32, oh as u32, 1, &mut args)?;
        self.finish()?;
        Ok((output, ow, oh))
    }

    pub fn ball_input(
        &self,
        frame: Nv12View,
        tensor: &Tensor<f32>,
        slot: usize,
    ) -> Result<(), String> {
        frame.validate()?;
        if slot >= 9
            || tensor.dtype().tensor_shape().map(|v| v.as_ref()) != Some(&[1, 9, 288, 512][..])
        {
            return Err("VBallNet CUDA input shape or frame slot is invalid".into());
        }
        let mut src = frame.ptr;
        let mut pitch = frame.pitch as i32;
        let mut width = frame.width as i32;
        let mut height = frame.height as i32;
        let mut dst = tensor.data_ptr() as u64;
        let mut slot = slot as i32;
        let mut args: [*mut c_void; 6] = [
            (&mut src as *mut u64).cast(),
            (&mut pitch as *mut i32).cast(),
            (&mut width as *mut i32).cast(),
            (&mut height as *mut i32).cast(),
            (&mut dst as *mut u64).cast(),
            (&mut slot as *mut i32).cast(),
        ];
        self.launch(self.ball, 512, 288, 1, &mut args)
    }

    pub fn person_input(
        &self,
        frame: Nv12View,
        tensor: &Tensor<f32>,
        matrix: u8,
    ) -> Result<(), String> {
        self.person_input_slot(frame, tensor, matrix, 0)
    }

    pub fn person_input_slot(
        &self,
        frame: Nv12View,
        tensor: &Tensor<f32>,
        matrix: u8,
        slot: usize,
    ) -> Result<(), String> {
        frame.validate()?;
        let side = match tensor.dtype().tensor_shape().map(|v| v.as_ref()) {
            Some([batch @ (1 | 4 | 8), 3, 576, 576]) if slot < *batch as usize => 576,
            Some([1, 3, 704, 704]) if slot == 0 => 704,
            _ => return Err("RF-DETR CUDA input shape is invalid".into()),
        };
        let mut src = frame.ptr;
        let mut pitch = frame.pitch as i32;
        let mut width = frame.width as i32;
        let mut height = frame.height as i32;
        let mut dst =
            tensor.data_ptr() as u64 + (slot * 3 * side as usize * side as usize * 4) as u64;
        let mut matrix = i32::from(matrix);
        let mut side_arg = side as i32;
        let mut args: [*mut c_void; 7] = [
            (&mut src as *mut u64).cast(),
            (&mut pitch as *mut i32).cast(),
            (&mut width as *mut i32).cast(),
            (&mut height as *mut i32).cast(),
            (&mut dst as *mut u64).cast(),
            (&mut matrix as *mut i32).cast(),
            (&mut side_arg as *mut i32).cast(),
        ];
        self.launch(self.person, side, side, 1, &mut args)
    }

    pub fn pad_person_input(&self, tensor: &Tensor<f32>, count: usize) -> Result<(), String> {
        let (batch, side) = match tensor.dtype().tensor_shape().map(|s| s.as_ref()) {
            Some([batch @ (1 | 4 | 8), 3, 576, 576]) => (*batch as usize, 576usize),
            Some([1, 3, 704, 704]) => (1, 704),
            _ => return Err("RF-DETR padding input shape is invalid".into()),
        };
        if count == 0 || count > batch {
            return Err("Invalid RF-DETR batch padding".into());
        }
        let driver = ensure()?;
        let bytes = 3 * side * side * 4;
        let ptr = tensor.data_ptr() as u64;
        for i in count..batch {
            cuda(
                unsafe {
                    (driver.cuMemcpy)(
                        ptr + (i * bytes) as u64,
                        ptr + ((count - 1) * bytes) as u64,
                        bytes,
                    )
                },
                "Pad RF-DETR input",
            )?;
        }
        if count < batch {
            cuda(
                unsafe { (driver.cuStreamSynchronize)(ptr::null_mut()) },
                "Complete RF-DETR padding",
            )?;
        }
        Ok(())
    }

    pub fn pose_input(
        &self,
        frame: Nv12View,
        tensor: &Tensor<f32>,
        boxes: &[[f64; 4]],
        matrix: u8,
    ) -> Result<(), String> {
        self.pose_input_visible(frame, tensor, boxes, matrix, &vec![None; boxes.len()])
    }

    pub fn pose_input_visible(
        &self,
        frame: Nv12View,
        tensor: &Tensor<f32>,
        boxes: &[[f64; 4]],
        matrix: u8,
        visibility: &[Option<Vec<[f64; 4]>>],
    ) -> Result<(), String> {
        if visibility.len() != boxes.len() {
            return Err("RTMPose CUDA visibility batch mismatch".into());
        }
        frame.validate()?;
        if boxes.is_empty()
            || boxes.len() > 8
            || tensor.dtype().tensor_shape().map(|v| v.as_ref())
                != Some(&[boxes.len() as i64, 3, 256, 192][..])
        {
            return Err("RTMPose CUDA tensor or player count is invalid".into());
        }
        let rectangles = crate::pose::cuda_crop_geometry(boxes, frame.width, frame.height)?;
        let values: Vec<f32> = rectangles.into_iter().flatten().collect();
        let coords = &self.pose_scratch;
        let driver = ensure()?;
        cuda(
            unsafe {
                (driver.cuMemcpyHtoD_v2)(
                    coords.ptr,
                    values.as_ptr().cast(),
                    values.len() * std::mem::size_of::<f32>(),
                )
            },
            "Upload GPU-only RTMPose geometry",
        )?;
        let (offsets, rectangles) =
            pose_visibility_metadata(visibility, frame.width, frame.height)?;
        let mask_offsets = GpuBuffer::allocate(offsets.len() * 4)?;
        let mask_rectangles = GpuBuffer::allocate((rectangles.len() * 16).max(16))?;
        cuda(
            unsafe {
                (driver.cuMemcpyHtoD_v2)(
                    mask_offsets.ptr,
                    offsets.as_ptr().cast(),
                    offsets.len() * 4,
                )
            },
            "Upload RTMPose visibility offsets",
        )?;
        if !rectangles.is_empty() {
            cuda(
                unsafe {
                    (driver.cuMemcpyHtoD_v2)(
                        mask_rectangles.ptr,
                        rectangles.as_ptr().cast(),
                        rectangles.len() * 16,
                    )
                },
                "Upload RTMPose visibility rectangles",
            )?;
        }
        let mut offsets_ptr = mask_offsets.ptr;
        let mut masks_ptr = mask_rectangles.ptr;
        let mut src = frame.ptr;
        let mut pitch = frame.pitch as i32;
        let mut width = frame.width as i32;
        let mut height = frame.height as i32;
        let mut rects = coords.ptr;
        let mut output = tensor.data_ptr() as u64;
        let mut matrix = i32::from(matrix);
        let mut args: [*mut c_void; 9] = [
            (&mut src as *mut u64).cast(),
            (&mut pitch as *mut i32).cast(),
            (&mut width as *mut i32).cast(),
            (&mut height as *mut i32).cast(),
            (&mut rects as *mut u64).cast(),
            (&mut output as *mut u64).cast(),
            (&mut matrix as *mut i32).cast(),
            (&mut offsets_ptr as *mut u64).cast(),
            (&mut masks_ptr as *mut u64).cast(),
        ];
        self.launch(self.pose, 192, 256, boxes.len() as u32, &mut args)?;
        self.finish()
    }
    pub fn reid_crop_bgr(
        &self,
        frame: Nv12View,
        crop: [u32; 4],
        matrix: u8,
    ) -> Result<Vec<u8>, String> {
        frame.validate()?;
        let [x, y, w, h] = crop;
        if w == 0
            || h == 0
            || x as usize + w as usize > frame.width
            || y as usize + h as usize > frame.height
        {
            return Err("Invalid CUDA ReID crop".into());
        }
        let bytes = 128 * 256 * 3;
        let buffer = GpuBuffer::allocate(bytes)?;
        let mut src = frame.ptr;
        let mut pitch = frame.pitch as i32;
        let mut width = frame.width as i32;
        let mut height = frame.height as i32;
        let mut dst = buffer.ptr;
        let mut matrix = i32::from(matrix);
        let [mut x, mut y, mut w, mut h] = crop.map(|v| v as i32);
        let mut args: [*mut c_void; 10] = [
            (&mut src as *mut u64).cast(),
            (&mut pitch as *mut i32).cast(),
            (&mut width as *mut i32).cast(),
            (&mut height as *mut i32).cast(),
            (&mut x as *mut i32).cast(),
            (&mut y as *mut i32).cast(),
            (&mut w as *mut i32).cast(),
            (&mut h as *mut i32).cast(),
            (&mut dst as *mut u64).cast(),
            (&mut matrix as *mut i32).cast(),
        ];
        self.launch(self.reid_crop, 128, 256, 1, &mut args)?;
        self.finish()?;
        let driver = ensure()?;
        let mut output = vec![0u8; bytes];
        cuda(
            unsafe { (driver.cuMemcpyDtoH_v2)(output.as_mut_ptr().cast(), buffer.ptr, bytes) },
            "Read resized ReID crop only",
        )?;
        Ok(output)
    }
}

impl Drop for GpuPreprocessor {
    fn drop(&mut self) {
        if let Ok(driver) = ensure() {
            let _ = unsafe { (driver.cuEventDestroy_v2)(self.ready) };
            let _ = unsafe { (driver.cuStreamDestroy_v2)(self.stream) };
            let _ = unsafe { (driver.cuModuleUnload)(self.module) };
        }
    }
}

#[derive(Debug)]
pub struct GpuBuffer {
    pub ptr: u64,
    len: usize,
}

impl GpuBuffer {
    pub fn allocate(len: usize) -> Result<Self, String> {
        if len == 0 || len > 512 * 1024 * 1024 {
            return Err("CUDA GPU buffer size is outside validated bounds".into());
        }
        let driver = ensure()?;
        let mut ptr = 0_u64;
        cuda(
            unsafe { (driver.cuMemAlloc_v2)(&mut ptr, len) },
            "Allocate CUDA buffer",
        )?;
        Ok(Self { ptr, len })
    }

    pub fn copy_frame(frame: Nv12View) -> Result<Self, String> {
        frame.validate()?;
        let len = frame.pitch * frame.height * 3 / 2;
        let buffer = Self::allocate(len)?;
        let driver = ensure()?;
        cuda(
            unsafe { (driver.cuMemcpy)(buffer.ptr, frame.ptr, len) },
            "Retain NVDEC frame in VRAM",
        )?;
        Ok(buffer)
    }

    pub fn view(&self, pitch: usize, width: usize, height: usize) -> Result<Nv12View, String> {
        let frame = Nv12View {
            ptr: self.ptr,
            pitch,
            width,
            height,
        };
        frame.validate()?;
        if self.len < pitch * height * 3 / 2 {
            return Err("Saved NVDEC frame is incomplete".into());
        }
        Ok(frame)
    }
}

impl Drop for GpuBuffer {
    fn drop(&mut self) {
        if let Ok(driver) = ensure() {
            let _ = unsafe { (driver.cuMemFree_v2)(self.ptr) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires RTMPose model and NVIDIA ONNX runtime"]
    fn rtmpose_cuda_masked_input_runs_real_model() -> Result<(), String> {
        let root = std::env::var_os("VOLLEY_AB_MODEL_ROOT").ok_or("Set VOLLEY_AB_MODEL_ROOT")?;
        let mut engine =
            crate::pose::PoseEngine::load(std::path::Path::new(&root), crate::Device::Cuda, 2, 0)?;
        let gpu = GpuPreprocessor::new()?;
        let driver = ensure()?;
        let (width, height) = (320, 240);
        let mut source = vec![126u8; width * height * 3 / 2];
        source[width * height..].fill(128);
        let buffer = GpuBuffer::allocate(source.len())?;
        cuda(
            unsafe { (driver.cuMemcpyHtoD_v2)(buffer.ptr, source.as_ptr().cast(), source.len()) },
            "Upload test NV12",
        )?;
        let view = buffer.view(width, width, height)?;
        let boxes = [[0.35, 0.25, 0.65, 0.75]; 3];
        let masks = [None, Some(vec![[0.0, 0.0, 0.5, 1.0]]), Some(vec![])];
        let input = engine.allocate_cuda_pose_input(boxes.len())?;
        gpu.pose_input_visible(view, &input, &boxes, 0, &masks)?;
        let pixels = 192 * 256;
        let mut values = vec![0f32; boxes.len() * 3 * pixels];
        cuda(
            unsafe {
                (driver.cuMemcpyDtoH_v2)(
                    values.as_mut_ptr().cast(),
                    input.data_ptr() as u64,
                    values.len() * 4,
                )
            },
            "Inspect only synthetic test tensor",
        )?;
        let mid = 128 * 192;
        assert!(values[3 * pixels + mid + 32].abs() > 0.01);
        assert!(values[3 * pixels + mid + 160].abs() < 0.00001);
        assert!(values[6 * pixels..].iter().all(|v| v.abs() < 0.00001));
        let points = engine.infer_cuda_pose_input(&input, width, height, &boxes)?;
        assert_eq!(points.len(), boxes.len());
        assert!(points
            .iter()
            .flatten()
            .all(|p| p.x.is_finite() && p.y.is_finite() && p.score.is_finite()));
        let resized = gpu.reid_crop_bgr(view, [20, 30, 200, 150], 0)?;
        assert!(resized.iter().all(|v| v.abs_diff(128) <= 1));
        Ok(())
    }

    #[test]
    fn pose_visibility_metadata_preserves_pixel_center_and_empty_mask() {
        let masks = [None, Some(vec![[0.25, 0.25, 0.75, 0.75]]), Some(vec![])];
        let (offsets, rectangles) = pose_visibility_metadata(&masks, 4, 4).unwrap();
        assert_eq!(offsets, [-1, -1, 0, 1, 1, 1]);
        assert_eq!(rectangles, [[1, 1, 3, 3]]);
    }

    #[test]
    fn nvrtc_log_capacity_never_truncates_native_write_buffer() {
        assert!(nvrtc_log_capacity(0).is_err());
        assert_eq!(nvrtc_log_capacity(16 * 1024 + 1), Ok(16 * 1024 + 1));
        assert_eq!(
            nvrtc_log_capacity(MAX_NVRTC_LOG_BYTES),
            Ok(MAX_NVRTC_LOG_BYTES)
        );
        assert!(nvrtc_log_capacity(MAX_NVRTC_LOG_BYTES + 1).is_err());
    }
    #[test]
    #[ignore = "requires both RF-DETR weights and local CUDA runtime"]
    fn rfdetr_direct_native_resolution_preserves_vertical_detail() -> Result<(), String> {
        use crate::person::{DetectorVariant, PersonEngine};
        let root = std::env::var_os("VOLLEY_AB_MODEL_ROOT").ok_or("Set VOLLEY_AB_MODEL_ROOT")?;
        let gpu = GpuPreprocessor::new()?;
        let driver = ensure()?;
        for (variant, side, memory_mb, batch_size) in [
            (DetectorVariant::RfDetrMedium, 576usize, 2048, 1),
            (DetectorVariant::RfDetrMedium, 576usize, 3072, 4),
            (DetectorVariant::RfDetrMedium, 576usize, 0, 8),
            (DetectorVariant::RfDetrLarge, 704usize, 0, 1),
        ] {
            let width = side * 2;
            let height = side * 4;
            let pitch = width + 128;
            let mut nv12 = vec![128u8; pitch * height * 3 / 2];
            let luma = |y: usize| {
                if (y / 4).is_multiple_of(2) {
                    40u8
                } else {
                    216u8
                }
            };
            for y in 0..height {
                nv12[y * pitch..y * pitch + width].fill(luma(y));
            }
            let source = GpuBuffer::allocate(nv12.len())?;
            cuda(
                unsafe { (driver.cuMemcpyHtoD_v2)(source.ptr, nv12.as_ptr().cast(), nv12.len()) },
                "Upload synthetic native-resolution RF-DETR frame",
            )?;
            let mut model = PersonEngine::load_for_primary_gpu_evidence(
                std::path::Path::new(&root),
                2,
                memory_mb,
                variant,
            )?;
            assert_eq!(model.batch_size(), batch_size);
            let input = model.allocate_cuda_input()?;
            for slot in 0..batch_size {
                gpu.person_input_slot(source.view(pitch, width, height)?, &input, 1, slot)?;
            }
            gpu.finish()?;
            let mut values = vec![0f32; 3 * side * side];
            cuda(
                unsafe {
                    (driver.cuMemcpyDtoH_v2)(
                        values.as_mut_ptr().cast(),
                        input.data_ptr() as u64 + ((batch_size - 1) * values.len() * 4) as u64,
                        values.len() * 4,
                    )
                },
                "Read synthetic RF-DETR tensor",
            )?;
            let mut max_error = 0f32;
            for y in 1..side - 1 {
                let sy = (y as f32 + 0.5) * 4.0 - 0.5;
                let mut sum = 0f32;
                let mut weight = 0f32;
                for at in (sy - 4.0).floor() as usize..=(sy + 4.0).ceil() as usize {
                    let w = (1.0 - (at as f32 - sy).abs() / 4.0).max(0.0);
                    sum += f32::from(luma(at)) * w;
                    weight += w;
                }
                let expected_rgb = ((sum / weight - 16.0) * 1.164_383_5).round();
                let actual_rgb = (values[y * side + side / 2] * 0.229 + 0.485) * 255.0;
                max_error = max_error.max((actual_rgb - expected_rgb).abs());
            }
            eprintln!(
                "{} batch={batch_size} native detail max RGB error={max_error}",
                variant.label()
            );
            assert!(
                max_error <= 1.0,
                "native detail lost through an intermediate resize"
            );
            let mut binding = model.create_cuda_detector_binding()?;
            let detections = model.detect_cuda_batch_bound(&input, &mut binding, batch_size)?;
            assert_eq!(detections.len(), batch_size);
            assert!(detections.iter().flatten().all(|d| d.score.is_finite()));
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires both RF-DETR weights and local CUDA runtime"]
    fn both_rfdetr_variants_run_host_and_cuda_preprocessing() -> Result<(), String> {
        use crate::person::{DetectorVariant, PersonEngine};
        let root = std::env::var_os("VOLLEY_AB_MODEL_ROOT").ok_or("Set VOLLEY_AB_MODEL_ROOT")?;
        let gpu = GpuPreprocessor::new()?;
        let driver = ensure()?;
        let nv12 = [16u8; 16].into_iter().chain([128u8; 8]).collect::<Vec<_>>();
        let source = GpuBuffer::allocate(nv12.len())?;
        cuda(
            unsafe { (driver.cuMemcpyHtoD_v2)(source.ptr, nv12.as_ptr().cast(), nv12.len()) },
            "Upload synthetic RF-DETR frame",
        )?;
        let rgb = vec![0; 640 * 360 * 3];
        for variant in [DetectorVariant::RfDetrMedium, DetectorVariant::RfDetrLarge] {
            let mut model = PersonEngine::load_for_gpu_evidence_with_detector(
                std::path::Path::new(&root),
                crate::Device::Cuda,
                2,
                0,
                variant,
            )?;
            let input = model.allocate_cuda_input()?;
            gpu.person_input(
                Nv12View {
                    ptr: source.ptr,
                    pitch: 4,
                    width: 4,
                    height: 4,
                },
                &input,
                1,
            )?;
            gpu.finish()?;
            let host = model.detect(&rgb)?;
            let device = model.detect_cuda_input(&input)?;
            assert!(host.is_empty() && device.is_empty(), "{}", variant.label());
            println!("{}: host and CUDA inputs accepted", variant.label());
        }
        Ok(())
    }

    #[test]
    fn cuda_p016_rotation_preserves_expected_luma_in_device_memory() {
        if mini_cuda::driver::try_init_driver().is_none()
            || mini_cuda::nvrtc::try_init_nvrtc().is_none()
        {
            return;
        }
        let gpu = GpuPreprocessor::new().unwrap();
        let driver = ensure().unwrap();
        for rotation in [0, 90, 180, 270] {
            let mut pixels = [0u8; 48];
            for y in 0..4 {
                for x in 0..4 {
                    let value = ((32 + y * 4 + x) as u16) << 8;
                    let offset = y * 8 + x * 2;
                    pixels[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
                }
            }
            for pair in pixels[32..].as_chunks_mut::<2>().0 {
                pair.copy_from_slice(&(128u16 << 8).to_le_bytes());
            }
            let input = GpuBuffer::allocate(pixels.len()).unwrap();
            cuda(
                unsafe {
                    (driver.cuMemcpyHtoD_v2)(input.ptr, pixels.as_ptr().cast(), pixels.len())
                },
                "P016 sample upload",
            )
            .unwrap();
            let (out, width, height) = gpu
                .canonical_frame(
                    Nv12View {
                        ptr: input.ptr,
                        pitch: 8,
                        width: 4,
                        height: 4,
                    },
                    10,
                    1,
                    rotation,
                    false,
                )
                .unwrap();
            assert_eq!((width, height), (4, 4));
            let mut data = vec![0u8; 24];
            cuda(
                unsafe { (driver.cuMemcpyDtoH_v2)(data.as_mut_ptr().cast(), out.ptr, data.len()) },
                "P016 canonical download",
            )
            .unwrap();
            for y in 0..4 {
                for x in 0..4 {
                    let (sx, sy) = match rotation {
                        90 => (3 - y, x),
                        180 => (3 - x, 3 - y),
                        270 => (y, 3 - x),
                        _ => (x, y),
                    };
                    assert_eq!(data[y * 4 + x], (32 + sy * 4 + sx) as u8);
                }
            }
            assert!(data[16..].iter().all(|value| *value == 128));
        }
    }

    #[test]
    fn cuda_nv16_p216_and_yuv444_convert_to_nv12_without_host_pixels() {
        if mini_cuda::driver::try_init_driver().is_none()
            || mini_cuda::nvrtc::try_init_nvrtc().is_none()
        {
            return;
        }
        let gpu = GpuPreprocessor::new().unwrap();
        let driver = ensure().unwrap();
        for chroma in [2, 3] {
            let mut pixels = if chroma == 2 {
                vec![0u8; 64]
            } else {
                vec![0u8; 48]
            };
            let pitch = if chroma == 2 { 8 } else { 4 };
            let depth = if chroma == 2 { 10 } else { 8 };
            if chroma == 2 {
                for row in 0..4 {
                    for x in 0..4 {
                        pixels[row * 8 + x * 2..row * 8 + x * 2 + 2].copy_from_slice(
                            &((32u16 + row as u16 * 4 + x as u16) << 8).to_le_bytes(),
                        );
                        let chroma_value = if x % 2 == 0 { 64 + row } else { 180 + row };
                        pixels[32 + row * 8 + x * 2..32 + row * 8 + x * 2 + 2]
                            .copy_from_slice(&((chroma_value as u16) << 8).to_le_bytes());
                    }
                }
            } else {
                pixels[..16].fill(64);
                pixels[16..32].fill(80);
                pixels[32..].fill(190);
            }
            let source = GpuBuffer::allocate(pixels.len()).unwrap();
            cuda(
                unsafe {
                    (driver.cuMemcpyHtoD_v2)(source.ptr, pixels.as_ptr().cast(), pixels.len())
                },
                "YUV444 or P216 upload",
            )
            .unwrap();
            let (out, w, h) = gpu
                .canonical_frame(
                    Nv12View {
                        ptr: source.ptr,
                        pitch,
                        width: 4,
                        height: 4,
                    },
                    depth,
                    chroma,
                    0,
                    false,
                )
                .unwrap();
            assert_eq!((w, h), (4, 4));
            let mut result = [0u8; 24];
            cuda(
                unsafe {
                    (driver.cuMemcpyDtoH_v2)(result.as_mut_ptr().cast(), out.ptr, result.len())
                },
                "Canonical multi-chroma download",
            )
            .unwrap();
            if chroma == 2 {
                assert_eq!(&result[16..20], &[64, 180, 64, 180]);
                assert_eq!(&result[20..24], &[66, 182, 66, 182]);
            } else {
                assert_eq!(&result[16..], &[80, 190, 80, 190, 80, 190, 80, 190]);
            }
        }
    }

    #[test]
    fn cuda_nv12_preprocessing_runs_on_device() {
        if mini_cuda::driver::try_init_driver().is_none()
            || mini_cuda::nvrtc::try_init_nvrtc().is_none()
        {
            return;
        }
        let converter = GpuPreprocessor::new().unwrap();
        let yuv = GpuBuffer::allocate(512 * 288 * 3 / 2).unwrap();
        let input = vec![128u8; 512 * 288 * 3 / 2];
        let driver = ensure().unwrap();
        cuda(
            unsafe { (driver.cuMemcpyHtoD_v2)(yuv.ptr, input.as_ptr().cast(), input.len()) },
            "Test NV12 upload",
        )
        .unwrap();
        let output = GpuBuffer::allocate(9 * 512 * 288 * 4).unwrap();
        let mut src = yuv.ptr;
        let mut pitch = 512i32;
        let mut width = 512i32;
        let mut height = 288i32;
        let mut dst = output.ptr;
        let mut slot = 0i32;
        let mut args: [*mut c_void; 6] = [
            (&mut src as *mut u64).cast(),
            (&mut pitch as *mut i32).cast(),
            (&mut width as *mut i32).cast(),
            (&mut height as *mut i32).cast(),
            (&mut dst as *mut u64).cast(),
            (&mut slot as *mut i32).cast(),
        ];
        converter
            .launch(converter.ball, 512, 288, 1, &mut args)
            .unwrap();
        converter.finish().unwrap();
        let mut sample = [0f32; 8];
        cuda(
            unsafe {
                (driver.cuMemcpyDtoH_v2)(
                    sample.as_mut_ptr().cast(),
                    output.ptr,
                    std::mem::size_of_val(&sample),
                )
            },
            "Test NV12 output download",
        )
        .unwrap();
        for &value in &sample {
            assert!((value - ((128f32 - 16f32) / 219f32)).abs() < 0.002);
        }
    }

    #[test]
    fn gpu_nv12_shape_validation_rejects_invalid_buffers() {
        assert!(Nv12View {
            ptr: 0,
            pitch: 512,
            width: 512,
            height: 288
        }
        .validate()
        .is_err());
        assert!(Nv12View {
            ptr: 1,
            pitch: 64,
            width: 512,
            height: 288
        }
        .validate()
        .is_err());
        assert!(Nv12View {
            ptr: 1,
            pitch: 512,
            width: 512,
            height: 288
        }
        .validate()
        .is_ok());
    }
}

#[cfg(test)]
mod ffmpeg_parity_tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn gpu_person_and_ball_resizes_match_ffmpeg_reference() {
        if mini_cuda::driver::try_init_driver().is_none()
            || mini_cuda::nvrtc::try_init_nvrtc().is_none()
            || Command::new("ffmpeg").arg("-version").output().is_err()
        {
            return;
        }
        for (src_width, src_height) in [(640usize, 360usize), (1920usize, 1080usize)] {
            let mut nv12 = vec![128u8; src_width * src_height * 3 / 2];
            for y in 0..src_height {
                for x in 0..src_width {
                    nv12[y * src_width + x] = (32 + ((x / 5 + y / 3) % 160)) as u8;
                }
            }
            for (idx, val) in nv12[src_width * src_height..].iter_mut().enumerate() {
                *val = if idx % 2 == 0 { 90 } else { 180 };
            }
            let path = std::env::temp_dir().join(format!(
                "volley-gpu-ffmpeg-parity-{}-{}.nv12",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::write(&path, &nv12).unwrap();
            let reference = |filter: &str, format: &str| {
                let output = Command::new("ffmpeg")
                    .args([
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-f",
                        "rawvideo",
                        "-pix_fmt",
                        "nv12",
                        "-video_size",
                        &format!("{src_width}x{src_height}"),
                        "-framerate",
                        "30",
                        "-i",
                    ])
                    .arg(&path)
                    .args([
                        "-frames:v",
                        "1",
                        "-vf",
                        filter,
                        "-pix_fmt",
                        format,
                        "-f",
                        "rawvideo",
                        "pipe:1",
                    ])
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                output.stdout
            };
            let side = 576usize;
            let rgb_ref = reference("scale=576:576:flags=bilinear,format=rgb24", "rgb24");
            let gray_ref = reference("scale=512:288:flags=bilinear,format=gray", "gray");
            let native_ref = reference("format=rgb24", "rgb24");
            let _ = std::fs::remove_file(&path);
            assert_eq!(rgb_ref.len(), side * side * 3);
            assert_eq!(gray_ref.len(), 512 * 288);

            let driver = ensure().unwrap();
            let src = GpuBuffer::allocate(nv12.len()).unwrap();
            cuda(
                unsafe { (driver.cuMemcpyHtoD_v2)(src.ptr, nv12.as_ptr().cast(), nv12.len()) },
                "parity nv12 upload",
            )
            .unwrap();
            let processing = GpuPreprocessor::new().unwrap();
            let mut src_ptr = src.ptr;
            let mut pitch = src_width as i32;
            let mut width = src_width as i32;
            let mut height = src_height as i32;
            let mut bt709 = 0i32;
            let person_gpu = GpuBuffer::allocate(rgb_ref.len() * 4).unwrap();
            let mut person_ptr = person_gpu.ptr;
            let mut side_arg = side as i32;
            let mut params: [*mut c_void; 7] = [
                (&mut src_ptr as *mut u64).cast(),
                (&mut pitch as *mut i32).cast(),
                (&mut width as *mut i32).cast(),
                (&mut height as *mut i32).cast(),
                (&mut person_ptr as *mut u64).cast(),
                (&mut bt709 as *mut i32).cast(),
                (&mut side_arg as *mut i32).cast(),
            ];
            processing
                .launch(processing.person, side as u32, side as u32, 1, &mut params)
                .unwrap();
            processing.finish().unwrap();
            let mut person_actual = vec![0f32; rgb_ref.len()];
            cuda(
                unsafe {
                    (driver.cuMemcpyDtoH_v2)(
                        person_actual.as_mut_ptr().cast(),
                        person_gpu.ptr,
                        person_actual.len() * 4,
                    )
                },
                "parity RF-DETR tensor download",
            )
            .unwrap();
            let means = [0.485, 0.456, 0.406];
            let stds = [0.229, 0.224, 0.225];
            let errors: Vec<usize> = rgb_ref
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let channel = i % 3;
                    let actual = person_actual[channel * side * side + i / 3];
                    let rgb = ((actual * stds[channel] + means[channel]) * 255.0).round() as i16;
                    (*a as i16 - rgb).unsigned_abs() as usize
                })
                .collect();
            let max_rgb = errors.iter().copied().max().unwrap_or(0);
            let larger = errors.iter().filter(|&&e| e > 2).count();
            eprintln!(
                "NV12-RGB FFmpeg/GPU: maximum byte error={max_rgb}, >2 byte errors={larger}/{}",
                errors.len()
            );
            assert!(max_rgb <= 6, "GPU RGB conversion differs from FFmpeg");

            let ball = GpuBuffer::allocate(9 * 512 * 288 * 4).unwrap();
            let mut ball_ptr = ball.ptr;
            let mut slot = 0i32;
            let mut params: [*mut c_void; 6] = [
                (&mut src_ptr as *mut u64).cast(),
                (&mut pitch as *mut i32).cast(),
                (&mut width as *mut i32).cast(),
                (&mut height as *mut i32).cast(),
                (&mut ball_ptr as *mut u64).cast(),
                (&mut slot as *mut i32).cast(),
            ];
            processing
                .launch(processing.ball, 512, 288, 1, &mut params)
                .unwrap();
            processing.finish().unwrap();
            let mut actual_gray = vec![0f32; 512 * 288];
            cuda(
                unsafe {
                    (driver.cuMemcpyDtoH_v2)(
                        actual_gray.as_mut_ptr().cast(),
                        ball.ptr,
                        actual_gray.len() * 4,
                    )
                },
                "parity ball download",
            )
            .unwrap();
            let error: Vec<f32> = actual_gray
                .iter()
                .zip(gray_ref)
                .map(|(a, b)| (a - (b as f32 / 255.0)).abs())
                .collect();
            let max_gray = error.iter().copied().fold(0f32, f32::max);
            let count = error.iter().filter(|&&e| e > 0.025).count();
            eprintln!(
                "NV12-gray FFmpeg/GPU: maximum float error={max_gray}, >0.025 errors={count}/{}",
                error.len()
            );
            assert!(max_gray < 0.08, "GPU ball resize diverges from FFmpeg");
            assert_eq!(native_ref.len(), src_width * src_height * 3);
            let boxes = [[0.2f64, 0.1, 0.42, 0.75]];
            let rect = crate::pose::cuda_crop_geometry(&boxes, src_width, src_height).unwrap();
            let geometry = GpuBuffer::allocate(16).unwrap();
            cuda(
                unsafe { (driver.cuMemcpyHtoD_v2)(geometry.ptr, rect.as_ptr().cast(), 16) },
                "parity pose geometry",
            )
            .unwrap();
            let pose_data = GpuBuffer::allocate(3 * 256 * 192 * 4).unwrap();
            let mut coords = geometry.ptr;
            let mut pose_ptr = pose_data.ptr;
            let mut no_mask = 0u64;
            let mut params: [*mut c_void; 9] = [
                (&mut src_ptr as *mut u64).cast(),
                (&mut pitch as *mut i32).cast(),
                (&mut width as *mut i32).cast(),
                (&mut height as *mut i32).cast(),
                (&mut coords as *mut u64).cast(),
                (&mut pose_ptr as *mut u64).cast(),
                (&mut bt709 as *mut i32).cast(),
                (&mut no_mask as *mut u64).cast(),
                (&mut no_mask as *mut u64).cast(),
            ];
            processing
                .launch(processing.pose, 192, 256, 1, &mut params)
                .unwrap();
            processing.finish().unwrap();
            let mut pose_actual = vec![0f32; 3 * 256 * 192];
            cuda(
                unsafe {
                    (driver.cuMemcpyDtoH_v2)(
                        pose_actual.as_mut_ptr().cast(),
                        pose_data.ptr,
                        pose_actual.len() * 4,
                    )
                },
                "parity pose crop",
            )
            .unwrap();
            let mut pose_error = 0f32;
            let pixel = |x: isize, y: isize, channel: usize| -> f32 {
                if x < 0 || y < 0 || x >= src_width as isize || y >= src_height as isize {
                    0.0
                } else {
                    native_ref[(y as usize * src_width + x as usize) * 3 + channel] as f32
                }
            };
            let means = [123.675, 116.28, 103.53];
            let stds = [58.395, 57.12, 57.375];
            let [cx, cy, cw, ch] = rect[0];
            for channel in 0..3 {
                for (x, y) in [(0, 0), (1, 1), (27, 36), (91, 131), (111, 244), (191, 255)] {
                    let px = cx + ((x as f32 + 0.5) / 192.0 - 0.5) * cw - 0.5;
                    let py = cy + ((y as f32 + 0.5) / 256.0 - 0.5) * ch - 0.5;
                    let x0 = px.floor() as isize;
                    let y0 = py.floor() as isize;
                    let wx = px - x0 as f32;
                    let wy = py - y0 as f32;
                    let a = pixel(x0, y0, channel) * (1.0 - wx) + pixel(x0 + 1, y0, channel) * wx;
                    let b = pixel(x0, y0 + 1, channel) * (1.0 - wx)
                        + pixel(x0 + 1, y0 + 1, channel) * wx;
                    let expected = ((1.0 - wy) * a + wy * b - means[channel]) / stds[channel];
                    let actual = pose_actual[(channel * 256 + y) * 192 + x];
                    pose_error = pose_error.max((actual - expected).abs());
                }
            }
            eprintln!(
                "NV12-RTMPose FFmpeg/GPU: max normalized crop error={pose_error}, source={}x{}",
                src_width, src_height,
            );
            assert!(
                pose_error < 0.08,
                "GPU RTMPose crop differs from original FFmpeg RGB"
            );
        }
    }
}
