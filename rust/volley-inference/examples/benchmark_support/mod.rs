use ort::{
    execution_providers::{CPUExecutionProvider, CUDAExecutionProvider, ExecutionProvider},
    session::Session,
    value::Tensor,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};
use volley_inference::Device;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub type Rect = [usize; 4];
pub type Box4 = [f64; 4];
pub type Joints = [[f64; 3]; 17];

pub struct Args {
    values: BTreeMap<String, String>,
    flags: Vec<String>,
}
impl Args {
    pub fn parse(options: &[&str], flags: &[&str]) -> Result<Self> {
        let mut values = BTreeMap::new();
        let mut selected = Vec::new();
        let mut args = std::env::args().skip(2);
        while let Some(a) = args.next() {
            if flags.contains(&a.as_str()) {
                if selected.contains(&a) {
                    return Err(format!("Duplicate {a}").into());
                }
                selected.push(a);
            } else if options.contains(&a.as_str()) {
                let v = args
                    .next()
                    .ok_or_else(|| format!("Missing value for {a}"))?;
                if v.starts_with("--") || values.insert(a.clone(), v).is_some() {
                    return Err(format!("Invalid or duplicate {a}").into());
                }
            } else {
                return Err(format!("Unknown option {a}").into());
            }
        }
        Ok(Self {
            values,
            flags: selected,
        })
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }
    pub fn require(&self, key: &str) -> Result<&str> {
        self.get(key)
            .ok_or_else(|| format!("{key} required").into())
    }
    pub fn number(&self, key: &str, default: usize) -> Result<usize> {
        Ok(self
            .get(key)
            .map(str::parse)
            .transpose()?
            .unwrap_or(default))
    }
    pub fn has(&self, key: &str) -> bool {
        self.flags.iter().any(|a| a == key)
    }
    pub fn models(&self) -> PathBuf {
        self.get("--models")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models"))
    }
    pub fn output(&self) -> Result<PathBuf> {
        let p = PathBuf::from(self.require("--out")?);
        fs::create_dir_all(&p)?;
        Ok(p)
    }
}
pub fn device(s: &str) -> Result<Device> {
    match s {
        "cpu" => Ok(Device::Cpu),
        "cuda" => Ok(Device::Cuda),
        _ => Err("Expected cuda or cpu".into()),
    }
}
pub fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1024 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub fn save(path: &Path, report: &Value) -> Result<()> {
    fs::write(path, serde_json::to_string_pretty(report)?)?;
    Ok(())
}
pub fn rounded(v: f64, places: i32) -> f64 {
    let p = 10f64.powi(places);
    (v * p).round_ties_even() / p
}
pub fn median(v: &[usize]) -> f64 {
    if v.is_empty() {
        return 0.;
    }
    let mut v = v.to_vec();
    v.sort_unstable();
    let n = v.len();
    (v[(n - 1) / 2] as f64 + v[n / 2] as f64) / 2.
}
pub fn rate(n: usize, seconds: f64) -> f64 {
    n as f64 / seconds.max(1e-9)
}
pub fn session(path: &Path, device: Device) -> Result<Session> {
    if !path.is_file() {
        return Err(format!("Model not found: {}", path.display()).into());
    }
    let ort_path = std::env::var_os("ORT_DYLIB_PATH")
        .map(PathBuf::from)
        .ok_or("Set ORT_DYLIB_PATH to the native ONNX Runtime library")?;
    if !ort_path.is_absolute() || !ort_path.is_file() {
        return Err("Invalid ORT_DYLIB_PATH".into());
    }
    ort::init().commit()?;
    let builder = Session::builder()?;
    let builder = if device == Device::Cuda {
        let cuda = CUDAExecutionProvider::default().with_device_id(0);
        if !cuda.is_available()? {
            return Err("CUDA provider unavailable; no CPU fallback".into());
        }
        builder.with_execution_providers([cuda.build().error_on_failure()])?
    } else {
        builder.with_execution_providers([CPUExecutionProvider::default().build()])?
    };
    Ok(builder.commit_from_file(path)?)
}
#[derive(Clone, Copy, Debug)]
pub struct Video {
    pub width: usize,
    pub height: usize,
    pub fps: f64,
    pub frames: usize,
}
impl Video {
    pub fn probe(path: &Path) -> Result<Self> {
        let probe = |count: bool| -> Result<Value> {
            let mut cmd = Command::new("ffprobe");
            cmd.args(["-v", "error", "-select_streams", "v:0"]);
            if count {
                cmd.arg("-count_frames");
            }
            let output = cmd
                .args([
                    "-show_entries",
                    "stream=width,height,avg_frame_rate,nb_frames,nb_read_frames",
                    "-of",
                    "json",
                ])
                .arg(path)
                .output()?;
            if !output.status.success() {
                return Err(format!(
                    "ffprobe failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
            let v: Value = serde_json::from_slice(&output.stdout)?;
            v["streams"]
                .get(0)
                .cloned()
                .ok_or_else(|| "No video stream".into())
        };
        let v = probe(false)?;
        let width = v["width"].as_u64().ok_or("Missing width")? as usize;
        let height = v["height"].as_u64().ok_or("Missing height")? as usize;
        let (num, den) = v["avg_frame_rate"]
            .as_str()
            .and_then(|s| s.split_once('/'))
            .ok_or("Missing source FPS")?;
        let fps = num.parse::<f64>()? / den.parse::<f64>()?;
        let frames = match v["nb_frames"]
            .as_str()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n > 0)
        {
            Some(n) => n,
            None => probe(true)?["nb_read_frames"]
                .as_str()
                .ok_or("Missing frame count")?
                .parse()?,
        };
        if !(2..=8192).contains(&width)
            || !(2..=8192).contains(&height)
            || !fps.is_finite()
            || fps <= 0.
            || frames == 0
        {
            return Err("Invalid source geometry, FPS or frame count".into());
        }
        Ok(Self {
            width,
            height,
            fps,
            frames,
        })
    }
    pub fn full(self) -> Rect {
        [0, 0, self.width, self.height]
    }
}
pub struct Reader {
    child: Child,
    stdout: ChildStdout,
    left: usize,
    bytes: usize,
}
impl Reader {
    pub fn open(path: &Path, v: Video, start: usize, stride: usize, count: usize) -> Result<Self> {
        if stride == 0 || count == 0 || start >= v.frames {
            return Err("Invalid frame range".into());
        }
        let filter = format!("select=gte(n\\,{start})*not(mod(n-{start}\\,{stride}))");
        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-noautorotate",
                "-i",
            ])
            .arg(path)
            .args([
                "-map",
                "0:v:0",
                "-vf",
                &filter,
                "-fps_mode",
                "passthrough",
                "-frames:v",
                &count.to_string(),
                "-an",
                "-sn",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().ok_or("Missing decoder stdout")?;
        Ok(Self {
            child,
            stdout,
            left: count,
            bytes: v.width * v.height * 3,
        })
    }
    pub fn next(&mut self, frame: &mut Vec<u8>) -> Result<bool> {
        if self.left == 0 {
            return Ok(false);
        }
        frame.resize(self.bytes, 0);
        self.stdout.read_exact(frame)?;
        self.left -= 1;
        Ok(true)
    }
    pub fn finish(mut self) -> Result<()> {
        if self.left != 0 {
            return Err("Video terminated before selected frame count".into());
        }
        if !self.child.wait()?.success() {
            return Err("FFmpeg decoding failed".into());
        }
        Ok(())
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
pub struct Writer {
    child: Child,
    stdin: Option<ChildStdin>,
    bytes: usize,
}
impl Writer {
    pub fn open(path: &Path, source: &Path, v: Video, fps: f64) -> Result<Self> {
        if path.exists() && path.canonicalize()? == source.canonicalize()? {
            return Err("Refusing to overwrite original source".into());
        }
        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "rawvideo",
                "-pixel_format",
                "rgb24",
                "-video_size",
                &format!("{}x{}", v.width, v.height),
                "-framerate",
                &fps.to_string(),
                "-i",
                "pipe:0",
                "-an",
                "-c:v",
                "mpeg4",
                "-q:v",
                "3",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        Ok(Self {
            child,
            stdin,
            bytes: v.width * v.height * 3,
        })
    }
    pub fn write(&mut self, frame: &[u8]) -> Result<()> {
        if frame.len() != self.bytes {
            return Err("Invalid writer frame length".into());
        }
        self.stdin
            .as_mut()
            .ok_or("Writer closed")?
            .write_all(frame)?;
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        self.stdin.take();
        if !self.child.wait()?.success() {
            return Err("FFmpeg encoding failed".into());
        }
        Ok(())
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn pixel(frame: &[u8], v: Video, x: isize, y: isize, c: usize) -> f32 {
    if x < 0 || y < 0 || x >= v.width as isize || y >= v.height as isize {
        return 0.;
    }
    frame[(y as usize * v.width + x as usize) * 3 + c] as f32
}
fn bilinear(frame: &[u8], v: Video, x: f64, y: f64, c: usize) -> f32 {
    let (a, b) = (x.floor() as isize, y.floor() as isize);
    let (dx, dy) = ((x - a as f64) as f32, (y - b as f64) as f32);
    ((pixel(frame, v, a, b, c) * (1. - dx) + pixel(frame, v, a + 1, b, c) * dx) * (1. - dy)
        + (pixel(frame, v, a, b + 1, c) * (1. - dx) + pixel(frame, v, a + 1, b + 1, c) * dx) * dy)
        .round_ties_even()
}
fn resize(frame: &[u8], v: Video, r: Rect, w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let sx = (r[0] as f64 + (x as f64 + 0.5) * (r[2] - r[0]) as f64 / w as f64 - 0.5)
                .clamp(r[0] as f64, (r[2] - 1) as f64);
            let sy = (r[1] as f64 + (y as f64 + 0.5) * (r[3] - r[1]) as f64 / h as f64 - 0.5)
                .clamp(r[1] as f64, (r[3] - 1) as f64);
            for c in 0..3 {
                out[(y * w + x) * 3 + c] = bilinear(frame, v, sx, sy, c) as u8;
            }
        }
    }
    out
}
pub fn tiles(v: Video) -> Vec<Rect> {
    let w = (v.width as f64 * 0.52).round_ties_even() as usize;
    let h = (v.height as f64 * 0.64).round_ties_even() as usize;
    let mut views = vec![v.full()];
    for y in [0, v.height - h] {
        for i in 0..3 {
            let x = ((v.width - w) as f64 * i as f64 / 2.).round_ties_even() as usize;
            let r = [x, y, x + w, y + h];
            if !views.contains(&r) {
                views.push(r);
            }
        }
    }
    views
}
pub fn four_views(v: Video) -> Vec<Rect> {
    let y = |a: f64| (v.height as f64 * a / 360.).round_ties_even() as usize;
    vec![
        v.full(),
        [0, y(55.), v.width / 2, y(300.)],
        [v.width / 2, y(55.), v.width, y(300.)],
        [v.width / 4, y(40.), 3 * v.width / 4, y(285.)],
    ]
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Detection {
    #[serde(rename = "box")]
    pub bbox: Box4,
    pub score: f64,
}
pub fn iou(a: Box4, b: Box4) -> f64 {
    let inter =
        (a[2].min(b[2]) - a[0].max(b[0])).max(0.) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.);
    let area = |r: Box4| (r[2] - r[0]).max(0.) * (r[3] - r[1]).max(0.);
    inter / (area(a) + area(b) - inter).max(1e-9)
}
fn nms(mut items: Vec<Detection>, v: Video, max: usize, inclusive: bool) -> Vec<Detection> {
    items.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Detection> = Vec::new();
    for mut d in items {
        if kept.len() == max {
            break;
        }
        for (i, p) in d.bbox.iter_mut().enumerate() {
            *p = p.clamp(
                0.,
                if i % 2 == 0 {
                    (v.width - usize::from(!inclusive)) as f64
                } else {
                    (v.height - usize::from(!inclusive)) as f64
                },
            );
        }
        if d.bbox[2] - d.bbox[0] < 8.
            || d.bbox[3] - d.bbox[1] < 20.
            || kept.iter().any(|p| iou(d.bbox, p.bbox) > 0.55)
        {
            continue;
        }
        kept.push(d);
    }
    kept
}
#[derive(Clone, Copy)]
pub enum Detector {
    Nano,
    Rf,
}
pub struct DetectorModel {
    session: Session,
    kind: Detector,
}
impl DetectorModel {
    pub fn load(path: &Path, kind: Detector, d: Device) -> Result<Self> {
        Ok(Self {
            session: session(path, d)?,
            kind,
        })
    }
    pub fn detect(
        &mut self,
        frame: &[u8],
        v: Video,
        views: &[Rect],
        thresholds: &[f64],
        max: usize,
        legacy_pose_detector: bool,
    ) -> Result<Vec<Detection>> {
        if views.len() != thresholds.len() {
            return Err("Mismatched view thresholds".into());
        }
        let mut items = Vec::new();
        for (&r, &threshold) in views.iter().zip(thresholds) {
            let (w, h) = (r[2] - r[0], r[3] - r[1]);
            let (side, scale) = match self.kind {
                Detector::Nano => (320, (320. / w as f64).min(320. / h as f64)),
                Detector::Rf => (576, 1.),
            };
            let mut canvas = vec![114u8; side * side * 3];
            let (tw, th) = match self.kind {
                Detector::Nano => (
                    (w as f64 * scale).round_ties_even().clamp(1., 320.) as usize,
                    (h as f64 * scale).round_ties_even().clamp(1., 320.) as usize,
                ),
                Detector::Rf => (side, side),
            };
            let pixels = if legacy_pose_detector {
                let low = resize(frame, v, r, 640, 360);
                resize(
                    &low,
                    Video {
                        width: 640,
                        height: 360,
                        ..v
                    },
                    [0, 0, 640, 360],
                    tw,
                    th,
                )
            } else {
                resize(frame, v, r, tw, th)
            };
            for y in 0..th {
                canvas[y * side * 3..(y * side + tw) * 3]
                    .copy_from_slice(&pixels[y * tw * 3..(y + 1) * tw * 3]);
            }
            let mut tensor = vec![0f32; 3 * side * side];
            let mean = [0.485, 0.456, 0.406];
            let std = [
                0.229,
                0.224,
                if legacy_pose_detector { 0.229 } else { 0.225 },
            ];
            for i in 0..side * side {
                for c in 0..3 {
                    let value = match self.kind {
                        Detector::Nano => {
                            (canvas[i * 3 + 2 - c] as f32 - [103.53, 116.28, 123.675][c])
                                / [57.375, 57.12, 58.395][c]
                        }
                        Detector::Rf => (canvas[i * 3 + c] as f32 / 255. - mean[c]) / std[c],
                    };
                    tensor[c * side * side + i] = value;
                }
            }
            let x = Tensor::from_array(([1usize, 3, side, side], tensor))?;
            let result = self.session.run(ort::inputs!["input"=>x])?;
            match self.kind {
                Detector::Rf => {
                    let (bs, boxes) = result
                        .get("pred_boxes")
                        .ok_or("Missing pred_boxes output")?
                        .try_extract_tensor::<f32>()?;
                    let (ls, logits) = result
                        .get("pred_logits")
                        .ok_or("Missing pred_logits output")?
                        .try_extract_tensor::<f32>()?;
                    if bs.len() != 3
                        || ls.len() != 3
                        || bs[0] != 1
                        || ls[0] != 1
                        || bs[2] != 4
                        || ls[1] != bs[1]
                        || ls[2] < 2
                    {
                        return Err("Unexpected RF-DETR output shapes".into());
                    }
                    for (b, l) in boxes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(logits.chunks_exact(ls[2] as usize))
                    {
                        let s = 1. / (1. + (-l[1].clamp(-40., 40.) as f64).exp());
                        if s < threshold
                            || !s.is_finite()
                            || b.iter().any(|x| !x.is_finite())
                            || b[2] <= 0.
                            || b[3] <= 0.
                        {
                            continue;
                        }
                        let [cx, cy, bw, bh] = [b[0] as f64, b[1] as f64, b[2] as f64, b[3] as f64];
                        let bbox = [
                            (cx - bw / 2.) * w as f64 + r[0] as f64,
                            (cy - bh / 2.) * h as f64 + r[1] as f64,
                            (cx + bw / 2.) * w as f64 + r[0] as f64,
                            (cy + bh / 2.) * h as f64 + r[1] as f64,
                        ];
                        items.push(Detection { bbox, score: s });
                    }
                }
                Detector::Nano => {
                    let (ds, dets) = result
                        .get("dets")
                        .ok_or("Missing dets output")?
                        .try_extract_tensor::<f32>()?;
                    let (_, labels) = result
                        .get("labels")
                        .ok_or("Missing labels output")?
                        .try_extract_tensor::<i64>()?;
                    if ds.len() != 3 || ds[0] != 1 || ds[2] < 5 || labels.len() != ds[1] as usize {
                        return Err("Unexpected RTMDet output shapes".into());
                    }
                    for (d, &label) in dets.chunks_exact(ds[2] as usize).zip(labels) {
                        if label != 0
                            || (d[4] as f64) < threshold
                            || d.iter().any(|x| !x.is_finite())
                        {
                            continue;
                        }
                        items.push(Detection {
                            bbox: [
                                d[0] as f64 / scale + r[0] as f64,
                                d[1] as f64 / scale + r[1] as f64,
                                d[2] as f64 / scale + r[0] as f64,
                                d[3] as f64 / scale + r[1] as f64,
                            ],
                            score: d[4] as f64,
                        });
                    }
                }
            }
        }
        if legacy_pose_detector {
            let low = Video {
                width: 640,
                height: 360,
                ..v
            };
            for d in &mut items {
                for (i, p) in d.bbox.iter_mut().enumerate() {
                    *p *= if i % 2 == 0 {
                        640. / v.width as f64
                    } else {
                        360. / v.height as f64
                    };
                }
            }
            let mut kept = nms(items, low, max, true);
            for d in &mut kept {
                for (i, p) in d.bbox.iter_mut().enumerate() {
                    *p *= if i % 2 == 0 {
                        v.width as f64 / 640.
                    } else {
                        v.height as f64 / 360.
                    };
                }
            }
            Ok(kept)
        } else {
            Ok(nms(items, v, max, false))
        }
    }
}
#[derive(Clone, Copy)]
pub enum PoseKind {
    Simcc,
    Heatmap,
}
pub struct PoseModel {
    session: Session,
    kind: PoseKind,
    width: usize,
    height: usize,
}
#[derive(Default)]
pub struct PoseTimes {
    pub preprocess: f64,
    pub inference: f64,
    pub decode: f64,
}
fn geometry(b: Box4) -> [f64; 4] {
    let cw = (b[2] - b[0]).max((b[3] - b[1]) * 0.75) * 1.25;
    [(b[0] + b[2]) / 2., (b[1] + b[3]) / 2., cw, cw / 0.75]
}
fn crop(frame: &[u8], v: Video, g: [f64; 4], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; 3 * w * h];
    for y in 0..h {
        for x in 0..w {
            let sx = g[0] + ((x as f64 + 0.5) / w as f64 - 0.5) * g[2] - 0.5;
            let sy = g[1] + ((y as f64 + 0.5) / h as f64 - 0.5) * g[3] - 0.5;
            for c in 0..3 {
                out[c * w * h + y * w + x] = (bilinear(frame, v, sx, sy, c)
                    - [123.675, 116.28, 103.53][c])
                    / [58.395, 57.12, 57.375][c];
            }
        }
    }
    out
}
fn peak(values: impl Iterator<Item = f32>) -> Result<(usize, f32)> {
    let mut best = (0, f32::NEG_INFINITY);
    for (i, v) in values.enumerate() {
        if !v.is_finite() {
            return Err("Nonfinite pose output".into());
        }
        if v > best.1 {
            best = (i, v);
        }
    }
    if !best.1.is_finite() {
        return Err("Empty pose output".into());
    }
    Ok(best)
}
fn point(g: [f64; 4], x: f64, y: f64, confidence: f64, v: Video) -> [f64; 3] {
    let px = g[0] + (x - 0.5) * g[2];
    let py = g[1] + (y - 0.5) * g[3];
    [
        px,
        py,
        if px >= 0. && px < v.width as f64 && py >= 0. && py < v.height as f64 {
            confidence.max(0.)
        } else {
            0.
        },
    ]
}
fn decode_simcc(
    x: &[f32],
    y: &[f32],
    gs: &[[f64; 4]],
    size: [usize; 2],
    v: Video,
) -> Result<Vec<Joints>> {
    let [w, h] = size;
    let (nx, ny) = (w * 2, h * 2);
    if x.len() != gs.len() * 17 * nx || y.len() != gs.len() * 17 * ny || nx == 0 || ny == 0 {
        return Err("Unexpected SimCC data length".into());
    }
    let mut poses = vec![[[0.; 3]; 17]; gs.len()];
    for (i, (g, joints)) in gs.iter().zip(poses.iter_mut()).enumerate() {
        for (j, joint) in joints.iter_mut().enumerate() {
            let p = i * 17 + j;
            let (ix, sx) = peak(x[p * nx..(p + 1) * nx].iter().copied())?;
            let (iy, sy) = peak(y[p * ny..(p + 1) * ny].iter().copied())?;
            *joint = point(
                *g,
                ix as f64 / nx as f64,
                iy as f64 / ny as f64,
                sx.min(sy) as f64,
                v,
            );
        }
    }
    Ok(poses)
}
fn decode_heatmaps(shape: &[i64], data: &[f32], gs: &[[f64; 4]], v: Video) -> Result<Vec<Joints>> {
    if shape.len() != 4 || shape[0] != gs.len() as i64 || shape.iter().any(|&d| d <= 0) {
        return Err("Unexpected ViTPose output".into());
    }
    let chw = shape[1] == 17;
    let (h, w) = if chw {
        (shape[2] as usize, shape[3] as usize)
    } else if shape[3] == 17 {
        (shape[1] as usize, shape[2] as usize)
    } else {
        return Err("ViTPose requires 17 joints".into());
    };
    if h.checked_mul(w)
        .and_then(|n| n.checked_mul(17))
        .and_then(|n| n.checked_mul(gs.len()))
        != Some(data.len())
    {
        return Err("Invalid heatmap length".into());
    }
    let mut poses = vec![[[0.; 3]; 17]; gs.len()];
    for (i, (g, joints)) in gs.iter().zip(poses.iter_mut()).enumerate() {
        for (j, joint) in joints.iter_mut().enumerate() {
            let at = |p: usize| {
                if chw {
                    data[(i * 17 + j) * h * w + p]
                } else {
                    data[(i * h * w + p) * 17 + j]
                }
            };
            let (p, conf) = peak((0..h * w).map(at))?;
            let (x, y) = (p % w, p / w);
            let (mut dx, mut dy) = (0., 0.);
            if x > 0 && x + 1 < w && y > 0 && y + 1 < h {
                let sign = |v: f32| if v == 0. { 0. } else { v.signum() as f64 };
                dx = sign(at(p + 1) - at(p - 1)) * 0.25;
                dy = sign(at(p + w) - at(p - w)) * 0.25;
            }
            *joint = point(
                *g,
                (x as f64 + dx + 0.5) / w as f64,
                (y as f64 + dy + 0.5) / h as f64,
                conf as f64,
                v,
            );
        }
    }
    Ok(poses)
}

impl PoseModel {
    pub fn load(path: &Path, kind: PoseKind, w: usize, h: usize, d: Device) -> Result<Self> {
        Ok(Self {
            session: session(path, d)?,
            kind,
            width: w,
            height: h,
        })
    }
    fn batch(
        &mut self,
        data: Vec<f32>,
        gs: &[[f64; 4]],
        v: Video,
        times: &mut PoseTimes,
    ) -> Result<Vec<Joints>> {
        let n = gs.len();
        let x = Tensor::from_array(([n, 3, self.height, self.width], data))?;
        let name = self
            .session
            .inputs
            .first()
            .ok_or("Missing pose input")?
            .name
            .clone();
        let t = std::time::Instant::now();
        let result = self.session.run(ort::inputs![name.as_str()=>x]);
        times.inference += t.elapsed().as_secs_f64();
        let result = result?;
        let t = std::time::Instant::now();
        let poses = match self.kind {
            PoseKind::Simcc => {
                let (xs, x) = result
                    .get("simcc_x")
                    .ok_or("Missing SimCC X output")?
                    .try_extract_tensor::<f32>()?;
                let (ys, y) = result
                    .get("simcc_y")
                    .ok_or("Missing SimCC Y output")?
                    .try_extract_tensor::<f32>()?;
                if xs.as_ref() != [n as i64, 17, (self.width * 2) as i64]
                    || ys.as_ref() != [n as i64, 17, (self.height * 2) as i64]
                {
                    return Err("Unexpected SimCC shape".into());
                }
                decode_simcc(x, y, gs, [self.width, self.height], v)?
            }
            PoseKind::Heatmap => {
                if result.len() == 0 {
                    return Err("Missing ViTPose output".into());
                }
                let (shape, data) = result[0].try_extract_tensor::<f32>()?;
                decode_heatmaps(shape.as_ref(), data, gs, v)?
            }
        };

        times.decode += t.elapsed().as_secs_f64();
        Ok(poses)
    }
    pub fn infer(
        &mut self,
        frame: &[u8],
        v: Video,
        boxes: &[Detection],
        batch: usize,
        fallback: bool,
        times: &mut PoseTimes,
    ) -> Result<Vec<Joints>> {
        let mut result = Vec::new();
        for chunk in boxes.chunks(batch) {
            let t = std::time::Instant::now();
            let gs: Vec<_> = chunk.iter().map(|d| geometry(d.bbox)).collect();
            let data: Vec<_> = gs
                .iter()
                .flat_map(|&g| crop(frame, v, g, self.width, self.height))
                .collect();
            times.preprocess += t.elapsed().as_secs_f64();
            if fallback && chunk.len() > 1 {
                match self.batch(data.clone(), &gs, v, times) {
                    Ok(p) => result.extend(p),
                    Err(e) => {
                        eprintln!("BATCH_FALLBACK: {e}");
                        let len = 3 * self.width * self.height;
                        for (i, g) in gs.iter().enumerate() {
                            result.extend(self.batch(
                                data[i * len..(i + 1) * len].to_vec(),
                                std::slice::from_ref(g),
                                v,
                                times,
                            )?);
                        }
                    }
                }
            } else {
                result.extend(self.batch(data, &gs, v, times)?);
            }
        }
        Ok(result)
    }
}
pub fn count(j: &Joints, threshold: f64) -> usize {
    j.iter()
        .filter(|p| p.iter().all(|v| v.is_finite()) && p[2] >= threshold)
        .count()
}
pub fn confirmed(j: &Joints) -> bool {
    let good = |i: usize| j[i].iter().all(|v| v.is_finite()) && j[i][2] >= 0.36;
    count(j, 0.36) >= 8 && good(5) && good(6) && (good(11) || good(12))
}
const EDGES: [(usize, usize); 16] = [
    (0, 1),
    (0, 2),
    (1, 3),
    (2, 4),
    (5, 6),
    (5, 7),
    (7, 9),
    (6, 8),
    (8, 10),
    (5, 11),
    (6, 12),
    (11, 12),
    (11, 13),
    (13, 15),
    (12, 14),
    (14, 16),
];
const PALETTE: [[u8; 3]; 8] = [
    [60, 223, 39],
    [55, 160, 255],
    [30, 75, 255],
    [210, 75, 255],
    [40, 200, 25],
    [190, 140, 250],
    [10, 255, 255],
    [140, 180, 100],
];
fn set(frame: &mut [u8], v: Video, x: i32, y: i32, color: [u8; 3]) {
    if x >= 0 && y >= 0 && (x as usize) < v.width && (y as usize) < v.height {
        let p = (y as usize * v.width + x as usize) * 3;
        frame[p..p + 3].copy_from_slice(&color);
    }
}
fn line(frame: &mut [u8], v: Video, a: [i32; 2], b: [i32; 2], color: [u8; 3]) {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let steps = dx.abs().max(dy.abs()).max(1);
    for i in 0..=steps {
        let x = a[0] + dx * i / steps;
        let y = a[1] + dy * i / steps;
        set(frame, v, x, y, color);
        set(frame, v, x + 1, y, color);
    }
}
pub fn annotate(
    frame: &mut [u8],
    v: Video,
    boxes: &[Detection],
    poses: &[Joints],
    threshold: f64,
    draw_boxes: bool,
    gray_invalid: bool,
) {
    for (i, (d, j)) in boxes.iter().zip(poses).enumerate() {
        let color = if gray_invalid && !confirmed(j) {
            [125; 3]
        } else {
            PALETTE[i % PALETTE.len()]
        };
        if draw_boxes {
            let [l, t, r, b] = d.bbox.map(|p| p as i32);
            for (a, b) in [
                ([l, t], [r, t]),
                ([r, t], [r, b]),
                ([r, b], [l, b]),
                ([l, b], [l, t]),
            ] {
                line(frame, v, a, b, color);
            }
        }
        let visible = |i: usize| j[i].iter().all(|x| x.is_finite()) && j[i][2] >= threshold;
        let xy = |i: usize| [j[i][0] as i32, j[i][1] as i32];
        for (a, b) in EDGES {
            if visible(a) && visible(b) {
                line(frame, v, xy(a), xy(b), color);
            }
        }
        for k in 0..17 {
            if visible(k) {
                let [x, y] = xy(k);
                for dy in -3..=3 {
                    for dx in -3..=3 {
                        if dx * dx + dy * dy <= 9 {
                            set(frame, v, x + dx, y + dy, color);
                        }
                    }
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_views_and_four_views() {
        let v = Video {
            width: 1920,
            height: 1080,
            fps: 60.,
            frames: 1,
        };
        assert_eq!(tiles(v).len(), 7);
        assert_eq!(four_views(v)[1], [0, 165, 960, 900]);
    }
    #[test]
    fn confidence_torso_required() {
        let mut p = [[1., 2., 0.9]; 17];
        assert!(confirmed(&p));
        p[5][2] = 0.;
        assert!(!confirmed(&p));
    }
    #[test]
    fn nms_and_pixel_resize() {
        let v = Video {
            width: 40,
            height: 40,
            fps: 60.,
            frames: 1,
        };
        let frame = vec![42; 40 * 40 * 3];
        assert_eq!(resize(&frame, v, v.full(), 2, 2), vec![42; 12]);
        let d = Detection {
            bbox: [1., 1., 20., 30.],
            score: 0.9,
        };
        assert_eq!(nms(vec![d.clone(), d], v, 16, false).len(), 1);
    }
}

fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [31, 4, 4, 4, 4, 4, 31],
        'J' => [7, 2, 2, 2, 18, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 16, 30, 1, 1, 30],
        '6' => [14, 16, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 1, 14],
        '-' => [0, 0, 0, 31, 0, 0, 0],
        '/' => [1, 1, 2, 4, 8, 16, 16],
        '|' => [4, 4, 4, 4, 4, 4, 4],
        '.' => [0, 0, 0, 0, 0, 6, 6],
        '?' => [14, 17, 1, 2, 4, 0, 4],
        '(' => [2, 4, 8, 8, 8, 4, 2],
        ')' => [8, 4, 2, 2, 2, 4, 8],
        _ => [0; 7],
    }
}
fn text(frame: &mut [u8], v: Video, origin: [i32; 2], label: &str, scale: i32, color: [u8; 3]) {
    for (i, c) in label.chars().enumerate() {
        for (y, row) in glyph(c).iter().enumerate() {
            for x in 0..5 {
                if row & (1 << (4 - x)) != 0 {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            set(
                                frame,
                                v,
                                origin[0] + (i as i32 * 6 + x) * scale + dx,
                                origin[1] + y as i32 * scale + dy,
                                color,
                            );
                        }
                    }
                }
            }
        }
    }
}
pub fn title(frame: &mut [u8], v: Video, label: &str) {
    let width = (label.chars().count() * 18 + 24).min(v.width);
    for y in 0..40.min(v.height) {
        for x in 0..width {
            set(frame, v, x as i32, y as i32, [8; 3]);
        }
    }
    text(frame, v, [12, 9], label, 3, [255; 3]);
}
pub fn joint_label(frame: &mut [u8], v: Video, d: &Detection, j: &Joints) {
    let valid = confirmed(j);
    text(
        frame,
        v,
        [d.bbox[0] as i32, (d.bbox[1] as i32 - 17).max(42)],
        &format!("{}/17{}", count(j, 0.36), if valid { "" } else { "?" }),
        2,
        if valid { [255; 3] } else { [125; 3] },
    );
}

#[cfg(test)]
mod decoder_tests {
    use super::*;
    #[test]
    fn large_simcc_and_heatmap_layouts_decode_identical_centers() {
        let v = Video {
            width: 1920,
            height: 1080,
            fps: 60.,
            frames: 1,
        };
        let gs = [[600., 400., 288., 384.]];
        let (w, h) = (288, 384);
        let mut x = vec![0.; 17 * w * 2];
        let mut y = vec![0.; 17 * h * 2];
        for j in 0..17 {
            x[j * w * 2 + w] = 0.9;
            y[j * h * 2 + h] = 0.8;
        }
        let large = decode_simcc(&x, &y, &gs, [w, h], v).unwrap();
        assert_eq!(large[0][0][..2], [600., 400.]);
        assert_eq!(count(&large[0], 0.5), 17);
        let mut chw = vec![0.; 17 * 9];
        let mut hwc = vec![0.; 17 * 9];
        for j in 0..17 {
            chw[j * 9 + 4] = 0.9;
            hwc[4 * 17 + j] = 0.9;
        }
        let a = decode_heatmaps(&[1, 17, 3, 3], &chw, &gs, v).unwrap();
        let b = decode_heatmaps(&[1, 3, 3, 17], &hwc, &gs, v).unwrap();
        assert_eq!(a, b);
        assert_eq!(a[0][0][..2], [600., 400.]);
        assert!(decode_heatmaps(&[1, 17, 3, 3], &chw[..10], &gs, v).is_err());
    }
    #[test]
    fn legacy_detector_keeps_normalized_right_edge() {
        let v = Video {
            width: 640,
            height: 360,
            fps: 60.,
            frames: 1,
        };
        let d = Detection {
            bbox: [600., 300., 650., 370.],
            score: 0.9,
        };
        assert_eq!(
            nms(vec![d.clone()], v, 16, true)[0].bbox,
            [600., 300., 640., 360.]
        );
        assert_eq!(nms(vec![d], v, 16, false)[0].bbox, [600., 300., 639., 359.]);
    }
}
