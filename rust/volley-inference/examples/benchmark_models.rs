mod benchmark_support;
use benchmark_support::*;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

fn checked_file(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Err(format!("Model not found: {}", path.display()).into());
    }
    Ok(())
}
fn paths(args: &Args) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf)> {
    let source = PathBuf::from(args.require("--source")?).canonicalize()?;
    let out = args.output()?;
    let models = args.models();
    let nano = args
        .get("--rtmdet")
        .map(PathBuf::from)
        .unwrap_or_else(|| models.join("RTMDet-Nano-Person.onnx"));
    Ok((source, out, models, nano))
}
#[derive(Default)]
struct NativeStats {
    frames: usize,
    proposals: usize,
    visible: usize,
    detector: f64,
    pose: f64,
    wall: f64,
}
impl NativeStats {
    fn report(&self, source: &Path, v: Video, views: &[Rect]) -> Value {
        json!({"frames":self.frames,"proposals":self.proposals,"detector_s":self.detector,"pose_s":self.pose,"wall_s":self.wall,
            "visible_poses":self.visible,"detector_fps":rounded(rate(self.frames,self.detector),3),
            "full_pose_fps":rounded(rate(self.frames,self.wall),3),"pose_fps_crops":rounded(rate(self.proposals,self.pose),3),
            "source":source,"source_dimensions":[v.width,v.height],"source_fps":v.fps,"native_tiling":views,"frames_tested":self.frames})
    }
}
fn native() -> Result<()> {
    let args = Args::parse(
        &[
            "--source",
            "--out",
            "--models",
            "--rtmdet",
            "--samples",
            "--step",
            "--tile-mode",
        ],
        &[],
    )?;
    let (source, out, models, nano) = paths(&args)?;
    let rf = models.join("rf-detr-medium.onnx");
    let pose_path = models.join("RTMPose-M-Body7.onnx");
    for p in [&nano, &rf, &pose_path] {
        checked_file(p)?;
    }
    let v = Video::probe(&source)?;
    if v.width < 1920 || v.height < 1080 {
        return Err("Native original must be at least 1920x1080; no silent downscale".into());
    }
    let step = args.number("--step", 12)?;
    let samples = args.number("--samples", 200)?;
    if step == 0 || samples == 0 {
        return Err("samples/step must be positive".into());
    }
    let views = match args.get("--tile-mode").unwrap_or("all") {
        "all" => tiles(v),
        "single" => vec![v.full()],
        _ => return Err("Expected all or single".into()),
    };
    let total = samples.min(v.frames.div_ceil(step));
    let mut engines = [
        DetectorModel::load(&nano, Detector::Nano, volley_inference::Device::Cuda)?,
        DetectorModel::load(&rf, Detector::Rf, volley_inference::Device::Cuda)?,
    ];
    let mut pose = PoseModel::load(
        &pose_path,
        PoseKind::Simcc,
        192,
        256,
        volley_inference::Device::Cuda,
    )?;
    let names = ["RTMDet-Nano", "RF-DETR Medium"];
    let mut writers = [
        Writer::open(
            &out.join("rtmdet_nano_native.mp4"),
            &source,
            v,
            v.fps.min(30.),
        )?,
        Writer::open(
            &out.join("rf_detr_medium_native.mp4"),
            &source,
            v,
            v.fps.min(30.),
        )?,
    ];
    let mut stats = [NativeStats::default(), NativeStats::default()];
    let thresholds = vec![0.30; views.len()];
    let mut reader = Reader::open(&source, v, 0, step, total)?;
    let mut frame = Vec::new();
    println!(
        "NATIVE_SOURCE {} {} {} {} {:?}",
        v.width, v.height, v.fps, v.frames, views
    );
    for idx in 0..total {
        if !reader.next(&mut frame)? {
            return Err("Missing frame".into());
        }
        for i in 0..2 {
            let start = Instant::now();
            let t = Instant::now();
            let det = engines[i].detect(&frame, v, &views, &thresholds, 16, false)?;
            stats[i].detector += t.elapsed().as_secs_f64();
            let mut times = PoseTimes::default();
            let points = pose.infer(&frame, v, &det, 8, false, &mut times)?;
            let mut rendered = frame.clone();
            annotate(&mut rendered, v, &det, &points, 0.2, true, false);
            title(
                &mut rendered,
                v,
                &format!("{} | ORIGINAL {}X{}", names[i], v.width, v.height),
            );
            writers[i].write(&rendered)?;
            stats[i].frames += 1;
            stats[i].proposals += det.len();
            stats[i].pose += times.inference;
            stats[i].wall += start.elapsed().as_secs_f64();
            stats[i].visible += points.iter().filter(|j| count(j, 0.2) >= 8).count();
        }
        if idx % 25 == 0 {
            println!(
                "NATIVE_PROGRESS {} / {} frame {}",
                idx + 1,
                total,
                idx * step
            );
        }
    }
    reader.finish()?;
    for w in writers {
        w.finish()?;
    }
    let report = json!({names[0]:stats[0].report(&source,v,&views),names[1]:stats[1].report(&source,v,&views)});
    save(&out.join("results.json"), &report)?;
    println!("NATIVE_RESULTS {report}");
    Ok(())
}
const THRESHOLDS: [f64; 3] = [0.2, 0.36, 0.5];
#[derive(Default)]
struct Stats {
    frames: usize,
    candidates: usize,
    confirmed: usize,
    raw: [usize; 3],
    confirmed_points: [usize; 3],
    all17: usize,
    ge12: usize,
    ge8: usize,
    wrists: usize,
    ankles: usize,
    invalid: usize,
    far: usize,
    near: usize,
    detector: f64,
    pose: f64,
    drawing: f64,
    wall: f64,
    no_confirmed: usize,
    frame_poses: Vec<usize>,
    frame_points: Vec<usize>,
}
impl Stats {
    fn observe(&mut self, boxes: &[Detection], poses: &[Joints], height: usize) {
        self.frames += 1;
        self.candidates += boxes.len();
        let mut frame_poses = 0;
        let mut frame_points = 0;
        for (det, j) in boxes.iter().zip(poses) {
            let counts = THRESHOLDS.map(|t| count(j, t));
            for (dst, n) in self.raw.iter_mut().zip(counts) {
                *dst += n;
            }
            if !confirmed(j) {
                self.invalid += 1;
                continue;
            }
            for (dst, n) in self.confirmed_points.iter_mut().zip(counts) {
                *dst += n;
            }
            self.confirmed += 1;
            frame_poses += 1;
            frame_points += counts[1];
            self.all17 += usize::from(counts[1] == 17);
            self.ge12 += usize::from(counts[1] >= 12);
            self.ge8 += usize::from(counts[1] >= 8);
            self.wrists += [9, 10].iter().filter(|&&i| j[i][2] >= 0.36).count();
            self.ankles += [15, 16].iter().filter(|&&i| j[i][2] >= 0.36).count();
            if (det.bbox[1] + det.bbox[3]) * 0.5 < height as f64 * 0.51 {
                self.far += 1;
            } else {
                self.near += 1;
            }
        }
        self.no_confirmed += usize::from(frame_poses == 0);
        self.frame_poses.push(frame_poses);
        self.frame_points.push(frame_points);
    }
    fn report(&self) -> Value {
        let f = self.frames.max(1) as f64;
        let c = self.confirmed.max(1) as f64;
        json!({"frames":self.frames,"roi_candidates":self.candidates,"confirmed_poses":self.confirmed,
            "kp_raw_sum":{"0.2":self.raw[0],"0.36":self.raw[1],"0.5":self.raw[2]},
            "kp_confirmed_sum":{"0.2":self.confirmed_points[0],"0.36":self.confirmed_points[1],"0.5":self.confirmed_points[2]},
            "full_17_confirmed":self.all17,"poses_ge_12":self.ge12,"poses_ge_8":self.ge8,
            "high_confidence_wrists":self.wrists,"high_confidence_ankles":self.ankles,"invalid_bbox_candidates":self.invalid,
            "far_confirmed":self.far,"near_confirmed":self.near,"detector_s":self.detector,"pose_s":self.pose,
            "drawing_encoding_s":self.drawing,"processing_wall_s":self.wall,"frames_no_confirmed_players":self.no_confirmed,
            "avg_confirmed_poses_per_frame":rounded(self.confirmed as f64/f,3),"avg_points_036_per_frame":rounded(self.confirmed_points[1] as f64/f,3),
            "avg_points_036_per_confirmed_pose":rounded(self.confirmed_points[1] as f64/c,3),
            "percent_poses_all17_036":rounded(100.*self.all17 as f64/c,2),"percent_poses_12plus_036":rounded(100.*self.ge12 as f64/c,2),
            "detector_fps":rounded(self.frames as f64/self.detector.max(0.001),2),
            "pose_and_detector_fps":rounded(self.frames as f64/self.wall.max(0.001),2),
            "model_pipeline_fps_without_encoding":rounded(self.frames as f64/(self.detector+self.pose).max(0.001),2),
            "median_poses_per_frame":median(&self.frame_poses),"frames_with_4plus_poses":self.frame_poses.iter().filter(|&&n|n>=4).count(),
            "frames_with_5plus_poses":self.frame_poses.iter().filter(|&&n|n>=5).count(),"median_keypoints_per_frame":median(&self.frame_points)})
    }
}
#[derive(Default)]
struct Pairs {
    count: usize,
    nano_wins: usize,
    rf_wins: usize,
    ties: usize,
    nano_points: usize,
    rf_points: usize,
    nano_only: usize,
    rf_only: usize,
}
impl Pairs {
    fn observe(&mut self, a: &[Detection], ap: &[Joints], b: &[Detection], bp: &[Joints]) {
        let a: Vec<_> = a.iter().zip(ap).filter(|(_, j)| confirmed(j)).collect();
        let b: Vec<_> = b.iter().zip(bp).filter(|(_, j)| confirmed(j)).collect();
        let mut matches = Vec::new();
        for (i, (d, _)) in a.iter().enumerate() {
            for (j, (e, _)) in b.iter().enumerate() {
                let score = iou(d.bbox, e.bbox);
                if score >= 0.35 {
                    matches.push((score, i, j));
                }
            }
        }
        matches.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)));
        let (mut ua, mut ub) = (vec![false; a.len()], vec![false; b.len()]);
        for (_, i, j) in matches {
            if ua[i] || ub[j] {
                continue;
            }
            ua[i] = true;
            ub[j] = true;
            let (n, r) = (count(a[i].1, 0.36), count(b[j].1, 0.36));
            self.count += 1;
            self.nano_points += n;
            self.rf_points += r;
            self.nano_wins += usize::from(n > r);
            self.rf_wins += usize::from(r > n);
            self.ties += usize::from(n == r);
        }
        self.nano_only += ua.iter().filter(|&&u| !u).count();
        self.rf_only += ub.iter().filter(|&&u| !u).count();
    }
    fn report(&self) -> Value {
        json!({"count":self.count,"nano_point_wins":self.nano_wins,"rf_point_wins":self.rf_wins,"ties":self.ties,
        "nano_matched_points":self.nano_points,"rf_matched_points":self.rf_points,"nano_only_confirmed":self.nano_only,"rf_only_confirmed":self.rf_only})
    }
}
fn points() -> Result<()> {
    let args = Args::parse(
        &[
            "--source",
            "--out",
            "--models",
            "--rtmdet",
            "--frames",
            "--sample-stride",
        ],
        &["--video", "--no-video"],
    )?;
    if args.has("--video") && args.has("--no-video") {
        return Err("Conflicting video flags".into());
    }
    let (source, out, models, nano) = paths(&args)?;
    let rf = models.join("rf-detr-medium.onnx");
    let pose_path = models.join("RTMPose-M-Body7.onnx");
    for p in [&nano, &rf, &pose_path] {
        checked_file(p)?;
    }
    let v = Video::probe(&source)?;
    if v.width != 1920 || v.height != 1080 || (v.fps - 60.).abs() > 0.01 {
        return Err("Expected native 1920x1080 60fps source".into());
    }
    let stride = args.number("--sample-stride", 1)?;
    if stride == 0 {
        return Err("sample stride must be positive".into());
    }
    let samples = v.frames.div_ceil(stride);
    let limit = args.number("--frames", 0)?;
    let total = if limit == 0 {
        samples
    } else {
        limit.min(samples)
    };
    let views = four_views(v);
    let rf_views = [v.full()];
    let mut engines = [
        DetectorModel::load(&nano, Detector::Nano, volley_inference::Device::Cuda)?,
        DetectorModel::load(&rf, Detector::Rf, volley_inference::Device::Cuda)?,
    ];
    let mut pose = PoseModel::load(
        &pose_path,
        PoseKind::Simcc,
        192,
        256,
        volley_inference::Device::Cuda,
    )?;
    let names = ["RTMDet-Nano 4views", "RF-DETR Medium 1view"];
    let mut writers = if args.has("--no-video") {
        None
    } else {
        Some([
            Writer::open(
                &out.join("rtmdet_nano_4views.mp4"),
                &source,
                v,
                v.fps / stride as f64,
            )?,
            Writer::open(
                &out.join("rfdetr_medium_1view.mp4"),
                &source,
                v,
                v.fps / stride as f64,
            )?,
        ])
    };
    let mut stats = [Stats::default(), Stats::default()];
    let mut pairs = Pairs::default();
    let mut reader = Reader::open(&source, v, 0, stride, total)?;
    let mut frame = Vec::new();
    let mut decode = 0.;
    let start = Instant::now();
    for index in 0..total {
        let t = Instant::now();
        if !reader.next(&mut frame)? {
            return Err("Missing frame".into());
        }
        decode += t.elapsed().as_secs_f64();
        let mut boxes = [Vec::new(), Vec::new()];
        let mut joints = [Vec::new(), Vec::new()];
        for i in if index % 2 == 0 { [0, 1] } else { [1, 0] } {
            let begin = Instant::now();
            let t = Instant::now();
            boxes[i] = if i == 0 {
                engines[i].detect(&frame, v, &views, &[0.24, 0.12, 0.12, 0.12], 12, false)?
            } else {
                engines[i].detect(&frame, v, &rf_views, &[0.28], 12, false)?
            };
            stats[i].detector += t.elapsed().as_secs_f64();
            let t = Instant::now();
            joints[i] = pose.infer(&frame, v, &boxes[i], 8, false, &mut PoseTimes::default())?;
            stats[i].pose += t.elapsed().as_secs_f64();
            stats[i].observe(&boxes[i], &joints[i], v.height);
            if let Some(writers) = writers.as_mut() {
                let t = Instant::now();
                let mut rendered = frame.clone();
                annotate(&mut rendered, v, &boxes[i], &joints[i], 0.36, true, true);
                title(
                    &mut rendered,
                    v,
                    &format!(
                        "{} | {}/{} FPS | 1920X1080 ORIGINAL",
                        names[i],
                        index * stride,
                        v.fps
                    ),
                );
                for (d, j) in boxes[i].iter().zip(&joints[i]) {
                    joint_label(&mut rendered, v, d, j);
                }
                writers[i].write(&rendered)?;
                stats[i].drawing += t.elapsed().as_secs_f64();
            }
            stats[i].wall += begin.elapsed().as_secs_f64();
        }
        pairs.observe(&boxes[0], &joints[0], &boxes[1], &joints[1]);
        if index % 50 == 0 || index == total - 1 {
            println!(
                "PROGRESS {} {} source_frame {} elapsed {:.2}",
                index + 1,
                total,
                index * stride,
                start.elapsed().as_secs_f64()
            );
        }
    }
    reader.finish()?;
    if let Some(w) = writers {
        for w in w {
            w.finish()?;
        }
    }
    let report = json!({"source":source,"source_resolution":[v.width,v.height],"source_fps":v.fps,"source_frames":v.frames,
        "processed_frames":total,"sampling_step_original_frames":stride,"view_rectangles":views,"counts_only_high_confidence":true,
        "confidence_thresholds":THRESHOLDS,"pose_validity":"8+ joints confidence>=0.36, shoulders(5,6) and hip(11 or 12)",
        "nms_iou":0.55,"matched_iou":0.35,"decoding_s_shared":rounded(decode,3),"total_wall_s":rounded(start.elapsed().as_secs_f64(),3),
        "paired_same_player":pairs.report(),"stats":{names[0]:stats[0].report(),names[1]:stats[1].report()},
        "caveats":["Total joint count is a proxy, not mAP nor precision/recall","Model-specific confidence thresholds Nano global .24/tile .12; RFDETR .28",
            "RTMDet native original 4 views; production 640x360 4 views is different","No track ID interpolation or virtual skeletons",
            "Model-only FPS excludes shared source decoding and output encoding"]});
    save(&out.join("metrics.json"), &report)?;
    println!("DONE {report}");
    Ok(())
}
fn pose_models() -> Result<()> {
    let args = Args::parse(
        &[
            "--stage",
            "--source",
            "--out",
            "--models",
            "--device",
            "--start",
            "--frames",
            "--vitpose",
            "--rtmpose-l384",
        ],
        &[],
    )?;
    let stage = args.require("--stage")?;
    let source = PathBuf::from(args.require("--source")?).canonicalize()?;
    let out = args.output()?;
    let models = args.models();
    let device = device(args.get("--device").unwrap_or("cuda"))?;
    let provider = if device == volley_inference::Device::Cuda {
        "CUDAExecutionProvider"
    } else {
        "CPUExecutionProvider"
    };
    let start_frame = args.number("--start", 0)?;
    let limit = args.number("--frames", 300)?;
    let v = Video::probe(&source)?;
    if start_frame >= v.frames {
        return Err("Start frame outside video".into());
    }
    let total = if limit == 0 {
        v.frames - start_frame
    } else {
        limit.min(v.frames - start_frame)
    };
    let cache = out.join("shared_detections.json");
    if stage == "detect" {
        let path = models.join("rf-detr-medium.onnx");
        let mut engine = DetectorModel::load(&path, Detector::Rf, device)?;
        let mut reader = Reader::open(&source, v, start_frame, 1, total)?;
        let mut frame = Vec::new();
        let mut boxes = Vec::new();
        let mut inference = 0.;
        let start = Instant::now();
        for i in 0..total {
            if !reader.next(&mut frame)? {
                return Err("Missing source frame".into());
            }
            let t = Instant::now();
            let mut det = engine.detect(&frame, v, &[v.full()], &[0.35], 16, true)?;
            inference += t.elapsed().as_secs_f64();
            for d in &mut det {
                for (i, b) in d.bbox.iter_mut().enumerate() {
                    *b = rounded(
                        *b / if i % 2 == 0 {
                            v.width as f64
                        } else {
                            v.height as f64
                        },
                        7,
                    );
                }
                d.score = rounded(d.score, 6);
            }
            if i % 100 == 0 {
                println!("DETECT {} / {} boxes {}", i + 1, total, det.len());
            }
            boxes.push(det);
        }
        reader.finish()?;
        let elapsed = start.elapsed().as_secs_f64();
        let report = json!({"source":source,"start_frame":start_frame,"source_fps":v.fps,"source_size":[v.width,v.height],"sample_frames":boxes.len(),
            "detector":"rf-detr-medium.onnx","detector_sha256":hash_file(&path)?,"runtime_provider":provider,
            "detector_inference_fps":rate(boxes.len(),inference),"detector_pipeline_fps":rate(boxes.len(),elapsed),"detector_wall_s":elapsed,
            "total_proposals":boxes.iter().map(Vec::len).sum::<usize>(),"boxes":boxes});
        save(&cache, &report)?;
        println!("DETECTION_DONE {}", cache.display());
        return Ok(());
    }
    let (path, kind, w, h, label) = match stage {
        "rtmpose" => (
            models.join("RTMPose-M-Body7.onnx"),
            PoseKind::Simcc,
            192,
            256,
            "RTMPose-M",
        ),
        "rtmpose_l384" => (
            PathBuf::from(args.require("--rtmpose-l384")?),
            PoseKind::Simcc,
            288,
            384,
            "RTMPose-L (384X288)",
        ),
        "vitpose" => (
            PathBuf::from(args.require("--vitpose")?),
            PoseKind::Heatmap,
            192,
            256,
            "ViTPose-L",
        ),
        _ => return Err("Expected detect, rtmpose, rtmpose_l384 or vitpose".into()),
    };
    checked_file(&path)?;
    let meta: Value = serde_json::from_slice(&std::fs::read(&cache)?)?;
    if Path::new(meta["source"].as_str().ok_or("Missing source in cache")?).canonicalize()?
        != source
        || meta["start_frame"].as_u64() != Some(start_frame as u64)
    {
        return Err("Source or start frame mismatch between detection and pose".into());
    }
    if meta["source_size"] != json!([v.width, v.height])
        || meta["source_fps"]
            .as_f64()
            .is_none_or(|f| (f - v.fps).abs() > 1e-6)
    {
        return Err("Source geometry or FPS changed".into());
    }
    let rows: Vec<Vec<Detection>> = serde_json::from_value(meta["boxes"].clone())?;
    if rows.is_empty() || rows.len() > v.frames - start_frame {
        return Err("Invalid shared detections count".into());
    }
    let total = rows.len();
    let mut reader = Reader::open(&source, v, start_frame, 1, total)?;
    let mut engine = PoseModel::load(&path, kind, w, h, device)?;
    let target = out.join(format!("{stage}_keypoints.mp4"));
    let mut writer = Writer::open(&target, &source, v, v.fps)?;
    let mut frame = Vec::new();
    let mut times = PoseTimes::default();
    let (mut crops, mut reliable, mut visible) = (0, 0, 0);
    let begin = Instant::now();
    for (i, mut det) in rows.into_iter().enumerate() {
        if !reader.next(&mut frame)? {
            return Err("Missing source frame".into());
        }
        for d in &mut det {
            if d.bbox
                .iter()
                .any(|b| !b.is_finite() || !(0. ..=1.).contains(b))
                || d.bbox[2] <= d.bbox[0]
                || d.bbox[3] <= d.bbox[1]
            {
                return Err("Invalid shared bbox".into());
            }
            for (j, b) in d.bbox.iter_mut().enumerate() {
                *b *= if j % 2 == 0 {
                    v.width as f64
                } else {
                    v.height as f64
                };
            }
        }
        let joints = engine.infer(&frame, v, &det, det.len().max(1), true, &mut times)?;
        crops += det.len();
        for j in &joints {
            let n = count(j, 0.2);
            visible += n;
            reliable += usize::from(n >= 8);
        }
        annotate(&mut frame, v, &det, &joints, 0.2, false, false);
        title(
            &mut frame,
            v,
            &format!("{label} | 17 KEYPOINTS | RF-DETR MEDIUM"),
        );
        writer.write(&frame)?;
        if i % 100 == 0 {
            println!("POSE {stage} {} / {} persons {}", i + 1, total, det.len());
        }
    }
    reader.finish()?;
    writer.finish()?;
    let wall = begin.elapsed().as_secs_f64();
    let report = json!({"model":stage,"checkpoint":path,"checkpoint_sha256":hash_file(&path)?,"source":source,"source_frames":total,"source_duration_s":total as f64/v.fps,
        "source_resolution":[v.width,v.height],"device_requested":args.get("--device").unwrap_or("cuda"),"provider":provider,"engine":"ONNX Runtime (Rust)",
        "gpu":std::env::consts::OS,"person_crops":crops,"reliable_person_poses_8points":reliable,"visible_keypoints_0.2":visible,
        "processing_wall_s":rounded(wall,3),"total_pipeline_fps_excluding_shared_detector":rounded(rate(total,wall),3),
        "pose_model_fps_person_crops":(times.inference>0.).then(||rounded(rate(crops,times.inference),3)),
        "pose_inference_ms_per_person":(crops>0).then(||rounded(times.inference/crops as f64*1000.,3)),
        "preprocess_s":rounded(times.preprocess,3),"pose_inference_s":rounded(times.inference,3),"postprocess_s":rounded(times.decode,3),
        "detector_pipeline_fps_shared":meta["detector_pipeline_fps"],
        "note":"Per-frame un-interpolated pose; shared detector on every frame. No labeled ground truth; keypoint coverage is not accuracy/mAP.","video":target});
    save(&out.join(format!("{stage}_report.json")), &report)?;
    println!("POSE_DONE {report}");
    Ok(())
}
fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref(){
        Some("native-resolution")=>native(),
        Some("detector-pose-points")=>points(),
        Some("pose-models")=>pose_models(),
        _=>Err("Usage: benchmark_models {native-resolution|detector-pose-points|pose-models} --source VIDEO --out DIR [options]".into())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_stats_use_confirmed_skeletons_only() {
        let d = Detection {
            bbox: [1., 1., 20., 30.],
            score: 0.9,
        };
        let a = [[1., 2., 0.9]; 17];
        let mut b = a;
        b[0][2] = 0.1;
        let mut stats = Stats::default();
        stats.observe(std::slice::from_ref(&d), &[b], 40);
        assert_eq!(stats.report()["kp_confirmed_sum"]["0.36"], 16);
        let mut p = Pairs::default();
        p.observe(
            std::slice::from_ref(&d),
            &[a],
            std::slice::from_ref(&d),
            &[b],
        );
        assert_eq!(p.report()["nano_point_wins"], 1);
    }
}
