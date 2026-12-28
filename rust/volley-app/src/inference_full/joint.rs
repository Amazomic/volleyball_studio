//! Experimental single-source GPU pair. The existing raw model manifests
//! and fusion contracts remain unchanged; no tracking or touches are invented.
use super::*;
mod rally_mask;
mod zero_copy;
use crate::cpu_retrack::{CompletedRallies, EarlyPoseOptions, EarlyPoseWorker};
use crate::pose_inference::{GpuPoseStage, PendingPose, PoseStream};
use crate::rally_handoff::{
    rally_windows, update_progress as update_rally_progress, RallyHandoff, RallyStageProgress,
};
pub(crate) use rally_mask::{PrimaryRallySettings, GAMEPLAY_CONTACT_FILTER_VERSION};
use rally_mask::{RallyDetection, RallyMask};
pub(crate) struct QuickRallyAnalysis {
    pub ball_job_id: String,
    pub intervals: Vec<(u64, u64)>,
    pub points: Vec<Option<[f64; 2]>>,
    pub rally_mask_sha256: String,
    pub trajectory_sha256: String,
    pub court_revision: String,
}

#[derive(Clone, Copy)]
enum JointTarget {
    Full,
    Rallies { block_mode: bool },
}

enum JointResult {
    Full(Box<JointPair>),
    Rallies(Box<QuickRallyAnalysis>),
}

use std::cell::RefCell;
use std::sync::OnceLock;
use volley_media::nvdec::NvdecCodec;
use volley_media::raw_decoder::{DecodeBackend, DecodePreference, PrimaryDecodeSummary};

#[derive(Clone, Debug, PartialEq)]
struct ZeroCopySource {
    codec: NvdecCodec,
    matrix: u8,
    full_range: bool,
    bit_depth: u8,
    chroma: u8,
    rotation: i32,
    timeline: volley_media::nvdec::DisplayTimeline,
}

struct CachedNvdecSource {
    path: PathBuf,
    stamp: (u64, u128),
    source: ZeroCopySource,
}

fn zero_copy_color_matrix(space: Option<&str>, range: Option<&str>) -> Option<(u8, bool)> {
    let full_range = match range {
        Some("pc" | "jpeg") => true,
        None | Some("unknown" | "tv" | "mpeg") => false,
        _ => return None,
    };
    let matrix = match space {
        Some("bt709") => 1,
        Some("bt2020nc") => 2,
        None | Some("unknown" | "bt470bg" | "smpte170m" | "smpte240m") => 0,
        _ => return None,
    };
    Some((matrix, full_range))
}

fn source_color_matrix(source: &Path) -> Option<(u8, bool, u8, u8)> {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=color_space,color_range,pix_fmt",
            "-of",
            "json",
        ])
        .arg(source)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let document: Value = serde_json::from_slice(&output.stdout).ok()?;
    let video = document["streams"].as_array()?.first()?;
    let (matrix, full_range) =
        zero_copy_color_matrix(video["color_space"].as_str(), video["color_range"].as_str())?;
    let (bit_depth, chroma) = match video["pix_fmt"].as_str()? {
        "yuv420p" | "yuvj420p" | "nv12" => (8, 1),
        "yuv420p10le" | "p010le" => (10, 1),
        "yuv420p12le" | "p012le" => (12, 1),
        "yuv422p" | "yuvj422p" | "nv16" => (8, 2),
        "yuv422p10le" | "p210le" => (10, 2),
        "yuv422p12le" | "p212le" => (12, 2),
        "yuv444p" | "yuvj444p" => (8, 3),
        "yuv444p10le" => (10, 3),
        "yuv444p12le" => (12, 3),
        _ => return None,
    };
    Some((matrix, full_range, bit_depth, chroma))
}
fn disk_timeline(
    root: &Path,
    sha: &str,
    load: impl FnOnce() -> Result<volley_media::nvdec::DisplayTimeline, String>,
) -> Result<(volley_media::nvdec::DisplayTimeline, bool), String> {
    use volley_media::nvdec::DisplayTimeline;
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return load().map(|timeline| (timeline, false));
    }
    let path = root.join(format!("{sha}.json"));
    let checksum = |bits: &[u64], keys: &[u64]| {
        let mut hash = Sha256::new();
        hash.update(sha.as_bytes());
        hash.update((bits.len() as u64).to_le_bytes());
        for v in bits.iter().chain(keys) {
            hash.update(v.to_le_bytes());
        }
        format!("{:x}", hash.finalize())
    };
    let read = || {
        let mut data = storage::read_json(&path).ok()??;
        let bits: Vec<u64> = serde_json::from_value(data["timestamps"].take()).ok()?;
        let keyframes: Vec<u64> = serde_json::from_value(data["keyframes"].take()).ok()?;
        if bits.is_empty()
            || keyframes.first() != Some(&0)
            || keyframes.iter().any(|&v| v >= bits.len() as u64)
            || data["sha256"] != checksum(&bits, &keyframes)
        {
            return None;
        }
        let timestamps: Vec<_> = bits.into_iter().map(f64::from_bits).collect();
        if timestamps.iter().any(|t| !t.is_finite()) || timestamps.windows(2).any(|p| p[0] > p[1]) {
            return None;
        }
        Some(DisplayTimeline {
            timestamps,
            keyframes,
        })
    };
    if let Some(timeline) = read() {
        return Ok((timeline, true));
    }
    let timeline = load()?;
    let bits: Vec<_> = timeline.timestamps.iter().map(|t| t.to_bits()).collect();
    let _ = storage::write_json_atomic(
        &path,
        &json!({
            "timestamps": bits, "keyframes": timeline.keyframes,
            "sha256": checksum(&bits, &timeline.keyframes)
        }),
    );
    Ok((timeline, false))
}

fn zero_copy_codec(original: &Path, cancelled: &AtomicBool) -> Result<ZeroCopySource, String> {
    prepare_codec(original, cancelled, None, &mut |_, _| Ok(()))
}

fn zero_copy_enabled() -> bool {
    matches!(
        std::env::var("VOLLEY_ZERO_COPY_PRIMARY").ok().as_deref(),
        None | Some("1") | Some("true")
    )
}

fn prepare_codec(
    original: &Path,
    cancelled: &AtomicBool,
    disk_cache: Option<(&Path, &str)>,
    timing: &mut impl FnMut(&'static str, u128) -> Result<(), String>,
) -> Result<ZeroCopySource, String> {
    if !zero_copy_enabled() {
        return Err("CUDA zero-copy disabled by VOLLEY_ZERO_COPY_PRIMARY".into());
    }
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }

    static SOURCE_CACHE: OnceLock<StdMutex<Vec<CachedNvdecSource>>> = OnceLock::new();
    let stamp = inference_stream::source_stamp(original)?;
    let cache = SOURCE_CACHE.get_or_init(|| StdMutex::new(Vec::new()));
    let cached = cache
        .lock()
        .map_err(|_| "NVDEC source metadata cache was poisoned")?
        .iter()
        .find(|entry| entry.path == original && entry.stamp == stamp)
        .map(|entry| entry.source.clone());
    let start = std::time::Instant::now();
    let source = if let Some(source) = cached {
        timing("Метки NVDEC из памяти", start.elapsed().as_millis())?;
        source
    } else {
        let info = volley_media::probe(original)
            .map_err(|error| format!("NVDEC source metadata probe: {error}"))?;
        let rotation = info.rotation.rem_euclid(360);
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(format!("NVDEC rotation {rotation} is unsupported"));
        }
        let codec = match info.codec.as_str() {
            "h264" => NvdecCodec::H264,
            "hevc" => NvdecCodec::Hevc,
            "vp8" => NvdecCodec::Vp8,
            "vp9" => NvdecCodec::Vp9,
            "av1" => NvdecCodec::Av1,
            "mpeg1video" => NvdecCodec::Mpeg1,
            "mpeg2video" => NvdecCodec::Mpeg2,
            "mpeg4" => NvdecCodec::Mpeg4,
            "vc1" => NvdecCodec::Vc1,
            "mjpeg" => NvdecCodec::Mjpeg,
            other => return Err(format!("NVDEC unsupported video codec: {other}")),
        };
        let (matrix, full_range, bit_depth, chroma) = source_color_matrix(original)
            .ok_or("NVDEC unsupported source pixel format or color matrix")?;
        let scan = || {
            volley_media::nvdec::display_timeline(original)
                .map_err(|error| format!("NVDEC display timeline: {error}"))
        };
        let (timeline, hit) = match disk_cache {
            Some((root, sha)) => disk_timeline(root, sha, scan)?,
            None => (scan()?, false),
        };
        timing(
            if hit {
                "Метки NVDEC с диска"
            } else {
                "Сканирование меток NVDEC"
            },
            start.elapsed().as_millis(),
        )?;
        let source = ZeroCopySource {
            codec,
            matrix,
            full_range,
            bit_depth,
            chroma,
            rotation,
            timeline,
        };
        let mut entries = cache
            .lock()
            .map_err(|_| "NVDEC source metadata cache was poisoned")?;
        entries.retain(|entry| entry.path != original);
        if entries.len() == 4 {
            entries.remove(0);
        }
        entries.push(CachedNvdecSource {
            path: original.to_path_buf(),
            stamp,
            source: source.clone(),
        });
        source
    };
    let start = std::time::Instant::now();
    if !volley_media::nvdec::codec_supported_format(source.codec, source.bit_depth, source.chroma) {
        return Err(
            "NVDEC hardware does not support this codec/bit-depth/chroma combination".into(),
        );
    }
    volley_inference::gpu_preprocess::GpuPreprocessor::new()
        .map_err(|error| format!("NVDEC zero-copy CUDA preprocessing unavailable: {error}"))?;
    timing("Подготовка CUDA", start.elapsed().as_millis())?;
    Ok(source)
}

pub(crate) fn try_decode_pose_frames_cuda(
    original: &Path,
    expected_frames: u64,
    range: Option<AnalysisRange>,
    selection: &[(u64, u64)],
    cancelled: &AtomicBool,
    consume: impl FnMut(
        u64,
        &volley_inference::gpu_preprocess::GpuPreprocessor,
        volley_inference::gpu_preprocess::Nv12View,
        u8,
    ) -> Result<(), String>,
) -> Result<bool, String> {
    let source = match zero_copy_codec(original, cancelled) {
        Ok(source) => source,
        Err(error) if error == "cancelled" => return Err(error),
        Err(error) => {
            eprintln!("RTMPose NVDEC zero-copy unavailable before decoding: {error}");
            return Ok(false);
        }
    };
    eprintln!("RTMPose decoder: NVDEC zero-copy, CUDA crop and visibility mask");
    zero_copy::decode_selected_pose_frames(
        original,
        source,
        range,
        expected_frames,
        selection,
        cancelled,
        consume,
    )?;
    Ok(true)
}
#[derive(Debug)]
pub(crate) struct BallCache<'a> {
    pub job: &'a str,
    pub mask_sha: Option<&'a str>,
    pub touches: bool,
    pub rallies: Option<Value>,
}

#[derive(Debug)]
pub(crate) struct JointPair {
    pub trajectory_reused: bool,
    pub impacts_reused: bool,
    pub rallies_reused: bool,
    pub ball_reused: bool,
    pub ball_from_checkpoint: bool,
    pub ball_job_id: String,
    pub player_job_id: String,
    pub backend: DecodeBackend,
    pub zero_copy: bool,
    pub fallback_reason: Option<String>,
    pub windows: usize,
    pub decoded_frames: u64,
    pub pending_pose: Option<PendingPose>,
    pub early_poses: Option<CompletedRallies>,
    pub early_pose_error: Option<String>,
    pub source_provenance: Value,
    pub rally_filter: Option<Value>,
    pub checkpoint_key: Option<String>,
}

#[derive(Default)]
struct PendingFolders {
    paths: Vec<PathBuf>,
    committed: bool,
}
impl Drop for PendingFolders {
    fn drop(&mut self) {
        if !self.committed {
            for folder in &self.paths {
                let _ = fs::remove_dir_all(folder);
            }
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn new_context(
    state: &AppState,
    project_id: &str,
    video: &str,
    source: &Path,
    provenance: &Value,
    duration: f64,
    range: Option<volley_media::raw_decoder::AnalysisRange>,
    config: Config,
    person_detector: volley_inference::person::DetectorVariant,
    person_stride: usize,
) -> Result<JobContext, String> {
    let id = Uuid::new_v4().simple().to_string();
    let folder = job_root(state, project_id, true)
        .map_err(|error| format!("Shared GPU job root: {error:?}"))?
        .join(&id);
    fs::create_dir(&folder).map_err(|error| format!("Shared GPU job folder: {error}"))?;
    let status = Arc::new(StdMutex::new(JobStatus {
        job_id: id.clone(),
        project_id: project_id.to_owned(),
        video: video.to_owned(),
        model: config.model,
        phase: "running".into(),
        windows: 0,
        decoded_frames: 0,
        progress_percent: 0.0,
        error: None,
        output_manifest: None,
    }));
    Ok(JobContext {
        id,
        project_id: project_id.to_owned(),
        video: video.to_owned(),
        source: source.to_path_buf(),
        original: source.to_path_buf(),
        original_source: provenance.clone(),
        duration_sec: duration,
        analysis_range: range,
        config,
        person_detector,
        person_batch_size: 1,
        person_tf32: true,
        stride: 9,
        person_stride,
        folder,
        repo: state.repository_root.clone(),
        status,
        cancelled: Arc::new(AtomicBool::new(false)),
    })
}

fn completed(ctx: &JobContext, summary: &DecodeSummary) -> Result<(), String> {
    let mut result = snapshot(&ctx.status);
    result.phase = "complete".into();
    result.progress_percent = 100.0;
    result.windows = summary.windows;
    result.decoded_frames = summary.decoded_frames;
    result.output_manifest = Some(MANIFEST_FILE.to_owned());
    persist(&ctx.folder, &result)
}

fn backend_preference() -> Result<DecodePreference, String> {
    match std::env::var("VOLLEY_SHARED_PRIMARY_BACKEND") {
        Err(std::env::VarError::NotPresent) => Ok(DecodePreference::Auto),
        Err(error) => Err(format!("Decode backend configuration: {error}")),
        Ok(value) => match value.as_str() {
            "auto" => Ok(DecodePreference::Auto),
            "software" => Ok(DecodePreference::Software),
            "nvdec" => Ok(DecodePreference::Nvdec),
            _ => Err("VOLLEY_SHARED_PRIMARY_BACKEND must be auto, software or nvdec".into()),
        },
    }
}

/// Keep immutable content provenance distinct from the prepared file stamp.
/// Fusion and CPU pose lineage validate these independent JSON contracts.
fn pose_manifest_identities(
    original_provenance: &Value,
    source_stamp: (u64, u128),
) -> (Value, Value) {
    (
        original_provenance.clone(),
        json!({"bytes":source_stamp.0,"mtime_ns":source_stamp.1}),
    )
}

fn replay_checkpoint_windows(
    ball_writer: &mut EvidenceWriter,
    windows: Vec<Vec<RawDetection>>,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    for (index, rows) in windows.into_iter().enumerate() {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        ball_writer.push(index as u64 * 9, &rows)?;
    }
    Ok(())
}

fn reuse_ball_file(
    folder: &Path,
    source: &Path,
    saved: crate::inference_fusion::VerifiedBallSamples,
    cancelled: &AtomicBool,
) -> Result<EvidenceWriter, String> {
    use std::io::Read;
    let target = folder.join("detections.jsonl.partial");
    if fs::hard_link(source, &target).is_err() {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| e.to_string())?;
        let mut input = File::open(source).map_err(|e| e.to_string())?;
        std::io::copy(&mut input, &mut output)
            .and_then(|_| output.sync_all())
            .map_err(|e| e.to_string())?;
    }
    let mut digest = Sha256::new();
    let mut file = File::open(target).map_err(|e| e.to_string())?;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    if format!("{:x}", digest.clone().finalize()) != saved.sha256 {
        return Err("Saved VBallNet evidence changed during replay".into());
    }
    Ok(EvidenceWriter {
        writer: None,
        count: (saved.frames / 9) as usize,
        digest,
        checkpoint: None,
        ball_samples: Some(saved.samples),
        rally_handoff: None,
    })
}

pub(crate) enum JointProgressData<'a> {
    Timing(&'static str, u128),
    BallFinished {
        reused: bool,
        trajectory_reused: bool,
    },
    ReusedContacts {
        rallies: bool,
    },
    RallyMask(&'a Value, u64),
    RallyStage(&'static str),
    TouchCount(u64),
}

/// Both model sessions consume exactly the same nine-frame timeline. The
/// CUDA arena limit is divided between persistent sessions (not a hard cap on
/// total GPU allocations). An error or cancellation removes both incomplete
/// runs; fusion can only observe two completed SHA-verified manifests.
#[expect(clippy::too_many_arguments)]
pub(crate) fn run_joint_pair(
    state: &AppState,
    project_id: &str,
    video: &str,
    original: &Path,
    cached_ball: Option<BallCache<'_>>,
    duration: f64,
    range: Option<volley_media::raw_decoder::AnalysisRange>,
    person_stride: usize,
    pose_enabled: bool,
    person_detector: volley_inference::person::DetectorVariant,
    gpu_memory_limit_mb: u64,
    cpu_threads: usize,
    rally_settings: PrimaryRallySettings,
    stabilizer_settings: volley_core::ball_interpolation::BallStabilizerSettings,
    early_pose: Option<EarlyPoseOptions>,
    cancelled: &AtomicBool,
    report: impl FnMut(f64, u64, u64, Option<JointProgressData<'_>>) -> Result<(), String>,
) -> Result<JointPair, String> {
    match run_joint_analysis(
        state,
        project_id,
        video,
        original,
        cached_ball,
        duration,
        range,
        person_stride,
        pose_enabled,
        person_detector,
        gpu_memory_limit_mb,
        cpu_threads,
        rally_settings,
        stabilizer_settings,
        early_pose,
        JointTarget::Full,
        cancelled,
        report,
    )? {
        JointResult::Full(pair) => Ok(*pair),
        JointResult::Rallies(_) => Err("Unexpected rally-only result".into()),
    }
}

#[expect(clippy::too_many_arguments)]
pub(crate) fn run_joint_rallies(
    state: &AppState,
    project_id: &str,
    video: &str,
    original: &Path,
    duration: f64,
    person_stride: usize,
    person_detector: volley_inference::person::DetectorVariant,
    gpu_memory_limit_mb: u64,
    cpu_threads: usize,
    rally_settings: PrimaryRallySettings,
    stabilizer_settings: volley_core::ball_interpolation::BallStabilizerSettings,
    block_mode: bool,
    cancelled: &AtomicBool,
    report: impl FnMut(f64, u64, u64, Option<JointProgressData<'_>>) -> Result<(), String>,
) -> Result<QuickRallyAnalysis, String> {
    match run_joint_analysis(
        state,
        project_id,
        video,
        original,
        None,
        duration,
        None,
        person_stride,
        false,
        person_detector,
        gpu_memory_limit_mb,
        cpu_threads,
        rally_settings,
        stabilizer_settings,
        None,
        JointTarget::Rallies { block_mode },
        cancelled,
        report,
    )? {
        JointResult::Rallies(result) => Ok(*result),
        JointResult::Full(_) => Err("Unexpected full analysis result".into()),
    }
}

#[expect(clippy::too_many_arguments)]
fn run_joint_analysis(
    state: &AppState,
    project_id: &str,
    video: &str,
    original: &Path,
    cached_ball: Option<BallCache<'_>>,
    duration: f64,
    range: Option<volley_media::raw_decoder::AnalysisRange>,
    person_stride: usize,
    pose_enabled: bool,
    person_detector: volley_inference::person::DetectorVariant,
    gpu_memory_limit_mb: u64,
    cpu_threads: usize,
    rally_settings: PrimaryRallySettings,
    stabilizer_settings: volley_core::ball_interpolation::BallStabilizerSettings,
    early_pose: Option<EarlyPoseOptions>,
    target: JointTarget,
    cancelled: &AtomicBool,
    mut report: impl FnMut(f64, u64, u64, Option<JointProgressData<'_>>) -> Result<(), String>,
) -> Result<JointResult, String> {
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    rally_settings.validate()?;
    if !state.writes_enabled || !(1..=30).contains(&person_stride) {
        return Err("Invalid shared GPU job or person sampling interval".into());
    }
    let rallies_only = matches!(target, JointTarget::Rallies { .. });
    let quick_block_mode = matches!(target, JointTarget::Rallies { block_mode: true });
    let session_count = 2u64 + u64::from(pose_enabled || early_pose.is_some() || quick_block_mode);
    if gpu_memory_limit_mb > 0 && gpu_memory_limit_mb < session_count {
        return Err("GPU memory limit too small for shared sessions".into());
    }
    if let Some(range) = range {
        range.validate(volley_media::probe(original)?.duration_sec)?;
    }
    let original_provenance = volley_media::preparation::source_provenance(original)?;
    volley_media::preparation::verify_source_provenance(original, &original_provenance)?;
    let before = inference_stream::source_stamp(original)?;
    let session_memory = if gpu_memory_limit_mb == 0 {
        0
    } else {
        gpu_memory_limit_mb / session_count
    };
    let config = |model| Config {
        model,
        device: Device::Cuda,
        gpu_device_id: 0,
        gpu_memory_limit_mb: session_memory,
        cpu_threads,
    };
    let ball_config = config(ModelKind::Ball);
    let person_config = config(ModelKind::Players);
    ball_config.verify()?;
    person_config.verify()?;
    let total_frames = (duration * 30.0).round().max(9.0) as u64;
    report(0.0, 0, total_frames, None)?;

    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }

    let mut pending = PendingFolders::default();
    let ball = new_context(
        state,
        project_id,
        video,
        original,
        &original_provenance,
        duration,
        range,
        ball_config.clone(),
        person_detector,
        1,
    )?;
    pending.paths.push(ball.folder.clone());
    let person_batch_size = PersonEngine::primary_batch_size(person_detector, session_memory);
    let person_tf32 = person_detector != volley_inference::person::DetectorVariant::RfDetrMedium;
    let players;
    let mut person_writer;
    let estimated = (duration * 30.0).max(9.0);
    let load_ball = |backend_tag: &str| {
        let source = cached_ball.as_ref()?;
        let expected = json!({
            "source_identity": {"bytes": before.0, "mtime_ns": before.1},
            "original_source": original_provenance,
            "analysis_range": range,
            "decode_backend": backend_tag
        });
        crate::inference_fusion::cached_ball_samples(
            state,
            project_id,
            video,
            source.job,
            &expected,
            || cancelled.load(Ordering::Acquire),
        )
        .ok()
    };
    let started = std::time::Instant::now();
    let allow_zero = zero_copy_enabled();
    let verified = if allow_zero {
        load_ball("nvdec_zero_copy")
    } else {
        None
    };
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let deferred = verified.is_some();
    let timeline_root = state.data_root.join("nvdec-timeline-v1");
    let prepare = |events: &mut Vec<_>| {
        prepare_codec(
            original,
            cancelled,
            original_provenance["sha256"]
                .as_str()
                .map(|sha| (timeline_root.as_path(), sha)),
            &mut |name, ms| {
                events.push((name, ms));
                Ok(())
            },
        )
    };
    let mut events = Vec::new();
    if allow_zero && cached_ball.is_some() {
        events.push(("Проверка детекций VBallNet", started.elapsed().as_millis()));
    }
    let (mut zero_copy_codec, zero_copy_unavailable) = if deferred {
        (None, None)
    } else {
        match prepare(&mut events) {
            Ok(source) => (Some(source), None),
            Err(error) if error == "cancelled" => return Err(error),
            Err(error) => (None, Some(error)),
        }
    };
    let zero_copy = deferred || zero_copy_codec.is_some();
    let court = crate::video_edits::court_snapshot(state, project_id, video)
        .map_err(|e| format!("{e:?}"))?;
    if rallies_only
        && court
            .as_ref()
            .and_then(|c| c.transform.as_ref())
            .and_then(volley_core::rally_reconstruction::serve_flight::ServeFlightDetector::new)
            .is_none()
    {
        return Err("Quick Reel requires verified court and net geometry".into());
    }
    let preference = backend_preference()?;
    let build_sha = option_env!("VOLLEY_BUILD_GIT_SHA")
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let checkpoint_target = early_pose
        .as_ref()
        .and_then(|options| options.checkpoint_root.as_ref())
        .filter(|_| !pose_enabled)
        .zip(build_sha);
    let (preference, backend_tag) = if zero_copy {
        (preference, "nvdec_zero_copy")
    } else if checkpoint_target.is_some() || quick_block_mode || cached_ball.is_some() {
        let selection =
            volley_media::raw_decoder::select_decode_backend(original, preference, cancelled)?;
        match selection.backend {
            DecodeBackend::Nvdec => (DecodePreference::Nvdec, "nvdec"),
            DecodeBackend::Software => (DecodePreference::Software, "software"),
        }
    } else {
        (preference, "no_checkpoint")
    };
    let cached = if !zero_copy && cached_ball.is_some() {
        let start = std::time::Instant::now();
        let data = load_ball(backend_tag);
        events.push((
            "Проверка детекций резервного декодера",
            start.elapsed().as_millis(),
        ));
        data
    } else {
        verified
    };
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }

    let trajectory_reused;
    let impacts_reused;
    let rallies_reused;
    let start = std::time::Instant::now();
    let checkpoint_dir = checkpoint_target.map(|(root, build_sha)| {
        let options = early_pose.as_ref().ok_or("Missing rally checkpoint settings")?;
        let ball_model = "VballNetV4c_seq9_grayscale_20260908_213829.onnx";
        let detector_model = PersonEngine::primary_model_file(person_detector, session_memory);
        let identity = json!({
            "schema":"volley-phase1-checkpoint/1",
            "build":build_sha,
            "project":project_id,"video":video,
            "source":original_provenance,"stamp":[before.0,before.1],
            "range":range,"duration":duration,"backend":backend_tag,
            "person_stride":person_stride,"person_detector":person_detector,
            "person_batch_size":person_batch_size,"person_tf32":person_tf32,
            "ball_model_sha256":checkpoint::model_digest(&state.repository_root, ball_model)?,
            "ball_sidecar_sha256":checkpoint::model_digest(&state.repository_root, "VballNetV4c_seq9_grayscale_20260908_213829.json")?,
            "person_model_sha256":checkpoint::model_digest(&state.repository_root, detector_model)?,
            "pose_model_sha256":checkpoint::model_digest(&state.repository_root, volley_inference::pose::MODEL_FILE)?,
            "rally_settings":rally_settings,"stabilizer_settings":stabilizer_settings,
            "tracking":options.tracking,"interpolate_players":options.interpolate_players,
            "reid_capture":options.reid_crops.is_some(),
            "court_revision":court.as_ref().map(|c| &c.revision),
            "memory_mb":gpu_memory_limit_mb,"threads":cpu_threads,
        });
        checkpoint::phase1_directory(root, &identity)
    }).transpose()?;
    if checkpoint_dir.is_some() {
        events.push((
            "Контрольные суммы моделей и ключ восстановления",
            start.elapsed().as_millis(),
        ));
    }
    let restored = match &checkpoint_dir {
        Some(directory)
            if zero_copy
                && cached.is_none()
                && directory
                    .join("ball.jsonl.partial")
                    .try_exists()
                    .map_err(|e| e.to_string())? =>
        {
            checkpoint::DetectionJournal::open(directory, "ball.jsonl.partial", "ball")?
                .complete_windows(total_frames, cancelled)?
        }
        _ => None,
    };
    let ball_from_checkpoint = restored.is_some();
    let cached_ball = cached_ball.filter(|_| cached.is_some());
    let ball_reused = ball_from_checkpoint || cached.is_some();
    let saved_frames = cached.as_ref().map(|saved| saved.frames);
    let mut ball_writer = if let (Some(saved), Some(source)) = (cached, cached_ball.as_ref()) {
        let start = std::time::Instant::now();
        let file = projects::project_root(state)
            .join(project_id)
            .join("native_gpu_runs")
            .join(source.job)
            .join(RESULT_FILE);
        let writer = reuse_ball_file(&ball.folder, &file, saved, cancelled)?;
        events.push((
            "Подключение файла VBallNet и сверка SHA-256",
            start.elapsed().as_millis(),
        ));
        writer
    } else {
        EvidenceWriter::create(&ball.folder)?
    };
    if !rallies_only {
        for (name, ms) in events.drain(..) {
            report(0.0, 0, 0, Some(JointProgressData::Timing(name, ms)))?;
        }
    }
    if let Some(directory) = checkpoint_dir.as_ref().filter(|_| !ball_reused) {
        ball_writer.checkpoint = Some(checkpoint::DetectionJournal::open(
            directory,
            "ball.jsonl.partial",
            "ball",
        )?);
    }
    let (pose_original, pose_source) = pose_manifest_identities(&original_provenance, before);
    let pose = RefCell::new(None);
    let mut gpu_pose = None;
    let mut early_worker = None;
    let early_progress = early_pose.as_ref().map(|options| options.progress.clone());
    let early_pose_error = None;
    let rally_filter;
    let player_target;
    ball_writer.ball_samples.get_or_insert_with(Vec::new);
    let summary = {
        let saved_scan = if let Some(windows) = restored {
            replay_checkpoint_windows(&mut ball_writer, windows, cancelled)?;
            Some((ball_writer.count, total_frames))
        } else {
            saved_frames.map(|frames| (ball_writer.count, frames))
        };
        let ball_scan = if let Some((windows, decoded_frames)) = saved_scan {
            PrimaryDecodeSummary {
                decode: DecodeSummary {
                    first_frame: 0,
                    windows,
                    decoded_frames,
                    stride: 9,
                },
                backend: if backend_tag == "software" {
                    DecodeBackend::Software
                } else {
                    DecodeBackend::Nvdec
                },
                fallback_reason: None,
            }
        } else {
            let mut ball_engine = Engine::load(&state.repository_root, &ball_config)
                .map_err(|error| format!("GPU VballNetV4c: {error}"))?;
            if let Some(source_info) = zero_copy_codec.clone() {
                let decode = zero_copy::run(
                    original,
                    source_info,
                    range,
                    Some(&mut ball_engine),
                    None,
                    None,
                    Some(&mut ball_writer),
                    None,
                    zero_copy::ScanPass::BallOnly,
                    &ball,
                    None,
                    person_stride,
                    duration,
                    cancelled,
                    |fraction, frames| report(0.4 * fraction, frames, total_frames, None),
                )?;
                PrimaryDecodeSummary {
                    decode,
                    backend: DecodeBackend::Nvdec,
                    fallback_reason: None,
                }
            } else {
                volley_media::raw_decoder::decode_full_video_shared_with_native_and_tail_in_range(
                    original,
                    9,
                    preference,
                    cpu_threads,
                    range,
                    cancelled,
                    false,
                    |batch| {
                        if cancelled.load(Ordering::Acquire) {
                            return Err("cancelled".into());
                        }
                        let balls = match ball_writer.cached(batch.first_frame)? {
                            Some(records) => records,
                            None => detect_ball_window(
                                &mut ball_engine,
                                &batch.gray,
                                batch.first_frame,
                                cancelled,
                            )?,
                        };
                        ball_writer.push(batch.first_frame, &balls)?;
                        if ball_writer.count.is_multiple_of(10) {
                            let frames = batch.first_frame + 9;
                            update_progress(&ball.status, ball_writer.count, frames, estimated);
                            persist(&ball.folder, &snapshot(&ball.status))?;
                            report(
                                0.4 * (frames as f64 / estimated).clamp(0.0, 0.99),
                                frames,
                                total_frames,
                                None,
                            )?;
                        }
                        Ok(())
                    },
                    |_, _| Ok(()),
                )?
            }
        };
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }

        let dimension = |key: &str| {
            original_provenance["video"][key]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| (64..=16384).contains(n))
                .ok_or("Invalid Ground Detector dimensions")
        };
        let dimensions = (dimension("width")?, dimension("height")?);
        let project = projects::project_root(state).join(project_id);
        let frames = ball_scan.decode.decoded_frames;
        let scope=cached_ball.as_ref().filter(|_|ball_reused).and_then(|source|{
            Some(json!({"player_frame_scope_ball_job_id":source.job,"player_frame_scope_sha256":source.mask_sha?,"video":video}))
        });
        let saved_motion = scope
            .as_ref()
            .and_then(|scope| {
                crate::cpu_touches::load_primary_ball_trajectory(&project, scope, frames).ok()
            })
            .filter(|(_, settings, version)| {
                *settings == stabilizer_settings
                    && version == volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION
            });
        trajectory_reused = saved_motion.is_some();
        report(
            0.399999,
            ball_scan.decode.decoded_frames,
            total_frames,
            Some(JointProgressData::BallFinished {
                reused: ball_reused,
                trajectory_reused,
            }),
        )?;
        let trajectory = match saved_motion {
            Some((motion, _, _)) => motion,
            None => RallyMask::stabilize(
                ball_writer.ball_samples.as_deref().unwrap_or(&[]),
                frames,
                stabilizer_settings,
            )?,
        };
        let impacts = scope
            .as_ref()
            .filter(|_| trajectory_reused && cached_ball.as_ref().is_some_and(|c| c.touches))
            .and_then(|scope| {
                crate::cpu_touches::read_primary_touch_breaks(
                    &project,
                    scope,
                    dimensions.0,
                    dimensions.1,
                    frames,
                )
                .ok()
            });
        impacts_reused = impacts.is_some();
        let existing = cached_ball
            .as_ref()
            .filter(|_| impacts_reused)
            .and_then(|source| {
                let value = source.rallies.as_ref()?;
                let mask: rally_mask::PlayerScope = serde_json::from_value(value.clone()).ok()?;
                if value["source_frame_count"] != frames
                    || mask.selected.is_empty()
                    || mask
                        .selected
                        .iter()
                        .any(|&(first, last)| first > last || last >= frames)
                    || mask.selected.windows(2).any(|p| p[0].1 >= p[1].0)
                    || value["selected_frames"] != mask.included_frames()
                    || value["ground_detector"]["court_revision"]
                        != json!(court.as_ref().map(|c| &c.revision))
                {
                    return None;
                }
                let folder = project.join("native_gpu_runs").join(source.job);
                let contacts = crate::cpu_touches::ground_stage::read_contacts(
                    &folder,
                    &value["ground_detector"],
                    frames,
                )
                .ok()?;
                Some((mask, value.clone(), contacts))
            });
        rallies_reused = existing.is_some();
        if impacts_reused {
            report(
                0.3999995,
                0,
                0,
                Some(JointProgressData::ReusedContacts {
                    rallies: rallies_reused,
                }),
            )?;
        }
        let (mask, mut mask_value, contacts, impacts) = if let Some((mask, value, contacts)) =
            existing
        {
            (
                mask,
                value,
                contacts,
                impacts.ok_or("Missing saved touches")?,
            )
        } else {
            let RallyDetection {
                mut mask,
                contacts,
                impacts,
            } = RallyMask::detect_continuous(
                impacts,
                &trajectory,
                rally_settings,
                stabilizer_settings,
                court.as_ref().and_then(|c| c.transform.as_ref()),
                dimensions,
                cancelled,
                |stage| report(0.3999995, 0, 0, Some(JointProgressData::RallyStage(stage))),
            )?;
            if let Some(reason) = mask.fallback_reason {
                return Err(format!(
                "Не найдены надёжные розыгрыши ({reason}); поиск игроков и поз не запускался. Проверьте траекторию мяча и настройки розыгрышей"
            ));
            }
            if (early_pose.is_some() && !pose_enabled) || quick_block_mode {
                mask.restrict_to_confirmed();
            }

            let mut mask_value = serde_json::to_value(&mask)
                .map_err(|error| format!("Serialize primary rally mask: {error}"))?;
            mask_value["rally_events"] = mask.rally_events(&contacts);
            if court.as_ref().and_then(|c| c.transform.as_ref()).is_none() {
                for id in ["net_detector", "sand_detector"] {
                    mask_value["rally_events"]["counts"][id] = Value::Null;
                }
            }
            let mask = rally_mask::PlayerScope {
                selected: mask.selected,
                rally_intervals: mask.rally_intervals,
            };
            (mask, mask_value, contacts, impacts)
        };
        let trajectory_sha =
            crate::cpu_touches::write_ball_trajectory(&ball.folder, &trajectory, cancelled)?;
        let touch_detector_sha = crate::cpu_touches::publish_primary_touch_breaks(
            &ball.folder,
            &impacts,
            &trajectory_sha,
            dimensions,
            trajectory.points.len() as u64,
        )?;
        let ground_summary = crate::cpu_touches::ground_stage::publish(
            &ball.folder,
            &contacts,
            &trajectory_sha,
            dimensions,
            trajectory.points.len() as u64,
            court.as_ref(),
        )?;
        ball_writer.ball_samples = None;
        let selected_frames = mask.included_frames();
        mask_value["selected_frames"] = json!(selected_frames);
        mask_value["ground_boundary_version"] = json!("ground_ends_rally_v10");
        mask_value["ground_detector"] = ground_summary;
        mask_value["touch_detector_sha256"] = json!(touch_detector_sha);
        mask_value["trajectory_detector_version"] =
            json!(volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION);
        mask_value["ball_stabilizer"]["trajectory_sha256"] = json!(trajectory_sha);
        mask_value["ball_stabilizer"]["confidence_frames"] = json!(trajectory.confidence_frames);
        mask_value["ball_stabilizer"]["observed_frames"] = json!(trajectory.observed_frames);
        storage::write_json_atomic(
            &ball.folder.join("rally_mask.json"),
            &json!({
                "schema":"volley-primary-rally-mask-evidence/1",
                "ball_job_id":ball.id,
                "original_source":original_provenance,
                "analysis_range":range,
                "selected_frames":selected_frames,
                "mask":mask_value
            }),
        )
        .map_err(|error| format!("Save primary rally mask: {error:?}"))?;

        report(
            0.3999995,
            ball_scan.decode.decoded_frames,
            total_frames,
            Some(JointProgressData::RallyMask(
                &mask_value,
                ball_scan.decode.decoded_frames,
            )),
        )?;
        if rallies_only {
            if cancelled.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            if mask_value["gameplay_contact_filter_applied"] != true {
                return Err("Quick Reel requires canonical gameplay contact filtering".into());
            }
            let backend = match ball_scan.backend {
                DecodeBackend::Nvdec if zero_copy => "nvdec_zero_copy",
                DecodeBackend::Nvdec => "nvdec",
                DecodeBackend::Software => "software",
            };
            finalize_model_output(&ball, before, ball_writer, &ball_scan.decode, Some(backend))?;
            completed(&ball, &ball_scan.decode)?;
            let mask_bytes = fs::read(ball.folder.join("rally_mask.json"))
                .map_err(|error| format!("Read canonical rally mask: {error}"))?;
            let court_revision = court
                .as_ref()
                .ok_or("Missing Quick Reel court")?
                .revision
                .clone();
            pending.committed = true;
            return Ok(JointResult::Rallies(Box::new(QuickRallyAnalysis {
                ball_job_id: ball.id,
                intervals: mask.rally_intervals,
                points: trajectory.points,
                rally_mask_sha256: format!("{:x}", Sha256::digest(mask_bytes)),
                trajectory_sha256: trajectory_sha,
                court_revision,
            })));
        }
        let touch_count = crate::cpu_touches::confirmed_rally_touch_count(
            &mask_value,
            impacts.iter().map(|impact| impact.frame),
        )?;
        report(
            0.3999995,
            0,
            0,
            Some(JointProgressData::TouchCount(touch_count)),
        )?;

        let mut player_context = new_context(
            state,
            project_id,
            video,
            original,
            &original_provenance,
            duration,
            range,
            person_config,
            person_detector,
            person_stride,
        )?;
        pending.paths.push(player_context.folder.clone());
        player_context.person_batch_size = person_batch_size;
        player_context.person_tf32 = person_tf32;
        players = player_context;
        person_writer = EvidenceWriter::create(&players.folder)?;
        let player_total = mask.sampled_frames(person_stride);
        player_target = player_total;
        report(0.4, 0, player_total, None)?;
        rally_filter = Some(mask_value);
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let queues = early_pose
            .as_ref()
            .and_then(|options| options.independent.clone());
        let player_slot = queues
            .as_ref()
            .map(|queues| {
                crate::inference_full::stage_queue::acquire_stage(
                    &queues.players,
                    cancelled,
                    cancelled,
                )
            })
            .transpose()?;
        if deferred {
            zero_copy_codec = Some(prepare(&mut events)?);
            for (name, ms) in events.drain(..) {
                report(0.4, 0, 0, Some(JointProgressData::Timing(name, ms)))?;
            }
        }
        let loading = std::time::Instant::now();
        let mut person_engine = PersonEngine::load_for_primary_gpu_evidence(
            &state.repository_root,
            cpu_threads,
            session_memory,
            person_detector,
        )?;
        report(
            0.4,
            0,
            0,
            Some(JointProgressData::Timing(
                "Загрузка RF-DETR",
                loading.elapsed().as_millis(),
            )),
        )?;
        *pose.borrow_mut() = if pose_enabled && !zero_copy {
            Some(PoseStream::new(
                state,
                project_id,
                video,
                pose_original.clone(),
                pose_source.clone(),
                person_stride,
                session_memory,
                cpu_threads,
            )?)
        } else {
            None
        };
        let rally_checkpoint = checkpoint_dir
            .as_ref()
            .map(|directory| {
                checkpoint::directory(
                    directory,
                    &json!({
                        "schema":"volley-phase1-rally-scope/2",
                        "trajectory_sha256":trajectory_sha,
                        "selected":mask.selected,
                        "rallies":mask.rally_intervals,
                        "decoded_frames":ball_scan.decode.decoded_frames,
                    }),
                )
            })
            .transpose()?;
        if let Some(directory) = &rally_checkpoint {
            person_writer.checkpoint = Some(checkpoint::DetectionJournal::open(
                directory,
                "players.jsonl.partial",
                "player",
            )?);
        }
        let mut player_samples = 0u64;
        if let Some(mut options) = early_pose.filter(|_| !pose_enabled) {
            options.checkpoint_root = rally_checkpoint;
            options.court = court.clone();
            options.tracking.min_track_observations = crate::cpu_retrack::confirmation_threshold(
                options.tracking.min_track_observations,
                Some(person_stride as u64),
            );
            let decoded_frames = ball_scan.decode.decoded_frames;
            let frames = decoded_frames / 9 * 9;
            let selected = crate::cpu_touches::align_primary_intervals(
                &mask.selected,
                decoded_frames,
                frames,
            )?;
            let rallies = crate::cpu_touches::align_primary_intervals(
                &mask.rally_intervals,
                decoded_frames,
                frames,
            )?;
            let windows = rally_windows(&selected, &rallies)?;
            if windows.is_empty() {
                return Err("No confirmed rally work windows".into());
            }
            update_rally_progress(&options.progress, |p| p.initialize(&windows))?;
            let selected = windows.iter().map(|w| (w.left, w.right)).collect();
            let handoff = RallyHandoff::new(windows, frames)?;
            let (worker, sender) = EarlyPoseWorker::start(
                options,
                original.to_owned(),
                state.repository_root.clone(),
                range,
                decoded_frames,
                selected,
                trajectory,
                rallies,
                impacts,
                dimensions,
                session_memory,
            )?;
            person_writer.rally_handoff = Some((handoff, sender));
            early_worker = Some(worker);
        }
        if zero_copy && pose_enabled {
            gpu_pose = Some(GpuPoseStage::new(
                state,
                project_id,
                video,
                pose_original.clone(),
                pose_source.clone(),
                person_stride,
                session_memory,
                cpu_threads,
            )?);
        }
        let people_scan = if let Some(source_info) = zero_copy_codec.clone() {
            let decode = zero_copy::run(
                original,
                source_info,
                range,
                None,
                Some(&mut person_engine),
                gpu_pose.as_ref(),
                None,
                Some(&mut person_writer),
                zero_copy::ScanPass::PlayersOnly(&mask),
                &ball,
                Some(&players),
                person_stride,
                duration,
                cancelled,
                |fraction, samples| report(0.4 + 0.6 * fraction, samples, player_total, None),
            )?;
            PrimaryDecodeSummary {
                decode,
                backend: DecodeBackend::Nvdec,
                fallback_reason: None,
            }
        } else {
            volley_media::raw_decoder::decode_full_video_shared_with_native_and_tail_in_range(
                original,
                9,
                preference,
                cpu_threads,
                range,
                cancelled,
                pose_enabled,
                |batch| {
                    if cancelled.load(Ordering::Acquire) {
                        return Err("cancelled".into());
                    }
                    let selected = (batch.first_frame..batch.first_frame + 9).any(|frame| {
                        frame.is_multiple_of(person_stride as u64) && mask.includes(frame)
                    });
                    let mut persons = match person_writer.cached(batch.first_frame)? {
                        Some(records) => records,
                        None if selected => detect_selected_player_window(
                            &mut person_engine,
                            &batch.rgb,
                            batch.first_frame,
                            person_stride as u64,
                            cancelled,
                            |frame| mask.includes(frame),
                        )?,
                        None => Vec::new(),
                    };
                    persons.retain(|person| mask.includes(person.frame_index));
                    player_samples += (batch.first_frame..batch.first_frame + 9)
                        .filter(|frame| {
                            frame.is_multiple_of(person_stride as u64) && mask.includes(*frame)
                        })
                        .count() as u64;
                    person_writer.push(batch.first_frame, &persons)?;
                    if let Some(stage) = pose.borrow_mut().as_mut() {
                        stage.observe(
                            &batch,
                            &persons,
                            Some(&|frame| mask.includes(frame)),
                            cancelled,
                        )?;
                    }
                    if person_writer.count.is_multiple_of(10) {
                        let frames = batch.first_frame + 9;
                        update_progress(&players.status, person_writer.count, frames, estimated);
                        persist(&players.folder, &snapshot(&players.status))?;
                        report(
                            0.4 + 0.6 * (frames as f64 / estimated).clamp(0.0, 0.99),
                            player_samples,
                            player_total,
                            None,
                        )?;
                    }
                    Ok(())
                },
                |tail, decoded| {
                    if let Some(stage) = pose.borrow_mut().as_mut() {
                        stage.tail(tail, decoded, cancelled)?;
                    }
                    Ok(())
                },
            )?
        };
        if people_scan.decode.decoded_frames != ball_scan.decode.decoded_frames
            || people_scan.decode.windows != ball_scan.decode.windows
            || people_scan.decode.first_frame != ball_scan.decode.first_frame
        {
            return Err("Primary ball and people scans disagree on video timeline".into());
        }
        drop(person_engine);
        drop(player_slot);
        people_scan
    };
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    if inference_stream::source_stamp(original)? != before {
        return Err("Original video changed during shared GPU analysis".into());
    }
    let backend = match summary.backend {
        DecodeBackend::Nvdec if zero_copy => "nvdec_zero_copy",
        DecodeBackend::Nvdec => "nvdec",
        DecodeBackend::Software => "software",
    };
    finalize_model_output(&ball, before, ball_writer, &summary.decode, Some(backend))?;
    finalize_model_output(
        &players,
        before,
        person_writer,
        &summary.decode,
        Some(backend),
    )?;
    completed(&ball, &summary.decode)?;
    completed(&players, &summary.decode)?;
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let pending_pose = if let Some(stage) = gpu_pose {
        Some(stage.finish(
            summary.decode.decoded_frames,
            summary.decode.windows,
            cancelled,
        )?)
    } else {
        pose.into_inner()
            .map(|stage| {
                stage.finish(
                    summary.decode.decoded_frames,
                    summary.decode.windows,
                    cancelled,
                )
            })
            .transpose()?
    };
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    if let Some(progress) = &early_progress {
        update_rally_progress(progress, RallyStageProgress::detector_finished)?;
        report(1.0, player_target, player_target, None)?;
    }
    if let Some(worker) = &early_worker {
        while !worker.is_finished() {
            if cancelled.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            report(1.0, player_target, player_target, None)?;
        }
    }
    let early_poses = early_worker.map(EarlyPoseWorker::finish).transpose()?;
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    report(1.0, player_target, player_target, None)?;
    pending.committed = true;
    Ok(JointResult::Full(Box::new(JointPair {
        ball_reused,
        ball_from_checkpoint,
        trajectory_reused,
        impacts_reused,
        rallies_reused,
        ball_job_id: ball.id,
        player_job_id: players.id,
        backend: summary.backend,
        zero_copy,
        fallback_reason: zero_copy_unavailable.or(summary.fallback_reason),
        windows: summary.decode.windows,
        decoded_frames: summary.decode.decoded_frames,
        pending_pose,
        early_poses,
        early_pose_error,
        source_provenance: original_provenance,
        rally_filter,
        checkpoint_key: checkpoint_dir
            .as_ref()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .map(str::to_owned),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_disk_hit_survives_restart_and_rejects_corruption() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        let timeline = volley_media::nvdec::DisplayTimeline {
            timestamps: vec![-0.01, 0.0, 1.0 / 30.0],
            keyframes: vec![0, 2],
        };
        let sha = "a".repeat(64);
        let load = || Ok(timeline.clone());
        assert_eq!(disk_timeline(&dir, &sha, load).unwrap().0, timeline);
        assert_eq!(
            disk_timeline(&dir, &sha, || panic!()).unwrap(),
            (timeline.clone(), true)
        );
        let path = dir.join(format!("{sha}.json"));
        let mut data = storage::read_json(&path).unwrap().unwrap();
        data["timestamps"][1] = json!(1);
        storage::write_json_atomic(&path, &data).unwrap();
        assert!(!disk_timeline(&dir, &sha, load).unwrap().1);
        assert!(!disk_timeline(&dir, &"b".repeat(64), load).unwrap().1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replay_verified_ball_windows_preserves_exact_bytes_and_empty_windows() {
        let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().simple().to_string());
        fs::create_dir(&folder).unwrap();
        let mut writer = EvidenceWriter::create(&folder).unwrap();
        let raw = RawDetection {
            frame_index: 9,
            class_name: "ball",
            score: 0.87,
            bbox_xyxy_norm: [0.1, 0.2, 0.3, 0.4],
            query_index: None,
            touch_probability: None,
            head_point_norm: None,
        };
        let mut journal =
            checkpoint::DetectionJournal::open(&folder, "ball.jsonl.partial", "ball").unwrap();
        assert!(journal.cached(0).unwrap().is_none());
        journal.commit(0, &[]).unwrap();
        assert!(journal.cached(9).unwrap().is_none());
        journal.commit(9, std::slice::from_ref(&raw)).unwrap();
        drop(journal);
        writer.push(0, &[]).unwrap();
        writer.push(9, std::slice::from_ref(&raw)).unwrap();
        let (sha256, _) = writer.finish().unwrap();
        let file = folder.join("detections.jsonl.partial");
        let bytes = fs::read(&file).unwrap();
        let source = folder.join(RESULT_FILE);
        fs::rename(&file, &source).unwrap();
        let row: Value = serde_json::from_slice(bytes.split(|b| *b == 10).nth(1).unwrap()).unwrap();
        let item: checkpoint::SavedDetection =
            serde_json::from_value(row["raw_detections"][0].clone()).unwrap();
        let saved = crate::inference_fusion::VerifiedBallSamples {
            samples: vec![item.into_raw("ball").unwrap()],
            frames: 22,
            sha256,
            original_source: Value::Null,
        };
        let writer = reuse_ball_file(&folder, &source, saved, &AtomicBool::new(false)).unwrap();
        assert_eq!(writer.ball_samples.as_ref().unwrap().len(), 1);
        assert_eq!(writer.finish().unwrap().1, 2);
        let published = folder.join("published.jsonl");
        fs::rename(&file, &published).unwrap();
        assert_eq!(bytes, fs::read(&published).unwrap());
        fs::remove_file(&published).unwrap();
        assert_eq!(bytes, fs::read(&source).unwrap());
        fs::remove_file(source).unwrap();
        let windows = checkpoint::DetectionJournal::open(&folder, "ball.jsonl.partial", "ball")
            .unwrap()
            .complete_windows(22, &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        let mut writer = EvidenceWriter::create(&folder).unwrap();
        replay_checkpoint_windows(&mut writer, windows, &AtomicBool::new(false)).unwrap();
        assert_eq!(writer.finish().unwrap().1, 2);
        assert_eq!(bytes, fs::read(&file).unwrap());
        fs::remove_file(folder.join("ball.jsonl.partial")).unwrap();
        fs::remove_file(file).unwrap();
        fs::remove_dir(folder).unwrap();
    }
    #[test]
    fn zero_copy_source_color_matrix_preserves_range_and_bt2020() {
        assert_eq!(
            zero_copy_color_matrix(Some("bt709"), Some("tv")),
            Some((1, false))
        );
        assert_eq!(
            zero_copy_color_matrix(Some("bt470bg"), Some("tv")),
            Some((0, false))
        );
        assert_eq!(
            zero_copy_color_matrix(Some("smpte170m"), None),
            Some((0, false))
        );
        assert_eq!(zero_copy_color_matrix(None, None), Some((0, false)));
        assert_eq!(
            zero_copy_color_matrix(Some("bt709"), Some("pc")),
            Some((1, true))
        );
        assert_eq!(
            zero_copy_color_matrix(Some("bt2020nc"), Some("tv")),
            Some((2, false))
        );
        assert_eq!(
            zero_copy_color_matrix(Some("smpte240m"), Some("tv")),
            Some((0, false))
        );
        assert_eq!(zero_copy_color_matrix(Some("reserved"), Some("tv")), None);
    }
    #[test]
    #[ignore = "requires NVIDIA CUDA and FFmpeg"]
    fn zero_copy_hevc_preflight_proves_gpu_backend_ready() {
        let source = std::env::temp_dir().join(format!(
            "volley-nvdec-smoke-{}.mp4",
            Uuid::new_v4().simple()
        ));
        let encoded = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30:duration=4",
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(encoded.success());
        let result = zero_copy_codec(&source, &AtomicBool::new(false));
        let _ = fs::remove_file(source);
        let detected = result.expect("NVDEC CUDA preflight must support HEVC 8-bit");
        assert_eq!(detected.codec, NvdecCodec::Hevc);
        assert_eq!(detected.bit_depth, 8);
        assert_eq!(detected.chroma, 1);
        assert!(detected.timeline.timestamps.len() >= 100);
    }

    #[test]
    fn pose_provenance_does_not_swap_original_content_and_file_stamp() {
        let original = json!({"sha256":"a".repeat(64),"size_bytes":262927597u64});
        let (content, stamp) =
            pose_manifest_identities(&original, (262927597, 1794865957038721051));
        assert_eq!(content, original);
        assert_eq!(
            stamp,
            json!({"bytes":262927597u64,"mtime_ns":1794865957038721051u64})
        );
        assert_ne!(content, stamp);
    }

    #[test]
    fn uncommitted_joint_gpu_runs_are_removed_on_failure() {
        let dir = std::env::temp_dir().join(format!("volley-joint-clean-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let folder = dir.join("partial");
        fs::create_dir(&folder).unwrap();
        let mut guard = PendingFolders::default();
        guard.paths.push(folder.clone());
        drop(guard);
        assert!(!folder.exists());
        fs::remove_dir(dir).unwrap();
    }
}

#[cfg(test)]
mod gpu_ab_tests;
