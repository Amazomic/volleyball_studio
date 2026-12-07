//! One isolated Rust montage job runner for both native and legacy CPU rally
//! selection. FFmpeg export is owned by volley-media; pixels are always read
//! from the original project recording, never from analysis proxies.
use crate::{
    montage_material::{self, MaterialBinding},
    preparation, project_guard, projects,
    storage::{self, ApiError, ApiResult},
    AppState,
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Instant, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{watch, Mutex},
};
use uuid::Uuid;
use volley_media::{
    montage::{
        can_stream_copy, compose_args_for_layout, compose_follow_args, concat_playlist,
        encode_flags, native_clip_format, original_audio_args, output_profile_for_layout,
        soundtrack_args, soundtrack_is_audio, verify_mp4_quality, verify_original_segment,
        CameraPoint, OriginalClip, SelectedClip, VideoLayout,
    },
    probe,
};

pub(crate) const MAX_CLIPS: usize = 80;
pub(crate) const MAX_TOTAL_SECONDS: f64 = 600.0;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MontageRequest {
    pub project_id: String,
    pub clips: Vec<SelectedClip>,
    #[serde(skip)]
    pub(crate) materials: Vec<MaterialBinding>,
    #[serde(default)]
    pub preferred_rally_run_id: Option<String>,
    #[serde(default)]
    pub audio_file: Option<String>,
    #[serde(default = "default_volume")]
    pub audio_volume: f64,
    #[serde(default)]
    pub encoder: Option<String>,
    #[serde(default)]
    pub layout: VideoLayout,
    #[serde(default)]
    pub include_recognition_data: bool,
    #[serde(default)]
    pub target_duration_sec: Option<f64>,
    #[serde(default = "default_camera_zoom")]
    pub camera_zoom: f64,
    #[serde(skip)]
    pub(crate) camera_tracks: Option<Vec<Vec<CameraPoint>>>,
    #[serde(skip)]
    pub(crate) report_outro: Option<Value>,
    #[serde(skip)]
    pub(crate) verified_highlights: Option<Value>,
}

fn default_camera_zoom() -> f64 {
    1.25
}
fn default_volume() -> f64 {
    40.0
}

#[derive(Clone)]
struct JobStatus {
    id: String,
    project_id: String,
    state: &'static str,
    stage: String,
    completed: usize,
    total: usize,
    overall_percent: f64,
    error: String,
    output: Option<PathBuf>,
    recognition_archive: bool,
}

impl JobStatus {
    fn as_json(&self) -> Value {
        json!({
            "id":self.id,
            "project_id":self.project_id,
            "state":self.state,
            "stage":self.stage,
            "completed_stages":self.completed,
            "total_stages":self.total,
            "overall_percent":self.overall_percent,
            "error":self.error,
            "media_url": self.output.as_ref().map(|_| {
                format!("/api/montage/native/media?project_id={}&job_id={}", self.project_id, self.id)
            }),
            "archive_url": self.output.as_ref().filter(|_| self.recognition_archive).map(|_| {
                format!("/api/montage/native/media?project_id={}&job_id={}&archive=1", self.project_id, self.id)
            }),
        })
    }
}

struct MontageJob {
    status: Arc<Mutex<JobStatus>>,
    cancel: watch::Sender<bool>,
}

pub struct MontageManager {
    current: Mutex<Option<MontageJob>>,
}

impl MontageManager {
    pub(crate) async fn cancel_for_shutdown(&self) {
        if let Some(job) = self.current.lock().await.as_ref() {
            if matches!(job.status.lock().await.state, "queued" | "running") {
                let _ = job.cancel.send(true);
            }
        }
    }

    pub(crate) async fn has_active(&self) -> bool {
        let current = self.current.lock().await;
        if let Some(job) = current.as_ref() {
            matches!(job.status.lock().await.state, "queued" | "running")
        } else {
            false
        }
    }
    pub(crate) async fn has_active_for_project(&self, project_id: &str) -> bool {
        let current = self.current.lock().await;
        if let Some(job) = current.as_ref() {
            let status = job.status.lock().await;
            status.project_id == project_id && matches!(status.state, "queued" | "running")
        } else {
            false
        }
    }
    pub fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }
}

struct Planned {
    project_id: String,
    job_id: String,
    clips: Vec<OriginalClip>,
    original_sources: HashMap<PathBuf, Value>,
    materials: Vec<MaterialBinding>,
    preferred_rally_run_id: Option<String>,
    output_dir: PathBuf,
    audio: Option<PathBuf>,
    audio_volume: f64,
    encoder: String,
    verified_highlights: Option<Value>,
    layout: VideoLayout,
    target_duration_sec: Option<f64>,
    camera_zoom: f64,
    camera_tracks: Option<Vec<Vec<CameraPoint>>>,
    report_outro: Option<Value>,
    recognition_sources: Vec<crate::montage_recognition::ClipSource>,
}

pub(crate) fn validate_audio_file(
    state: &AppState,
    filename: Option<&str>,
) -> Result<Option<PathBuf>, ApiError> {
    let Some(filename) = filename else {
        return Ok(None);
    };
    // Music must first be added by a trusted upload/import implementation to
    // the isolated Rust music directory. Never accept arbitrary local paths.
    if filename.len() > 240
        || filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
    {
        return Err(storage::bad_request("Неправильное имя аудиофайла"));
    }
    let extension = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(
        extension.as_str(),
        "mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "opus"
    ) {
        return Err(storage::bad_request("Неподдерживаемый формат музыки"));
    }
    let root = state.data_root.join("uploads").join("music");
    let path = root
        .join(filename)
        .canonicalize()
        .map_err(|_| storage::bad_request("Аудиотрек не найден в хранилище проекта"))?;
    let root = root
        .canonicalize()
        .map_err(|_| storage::bad_request("Каталог загруженной музыки не найден"))?;
    if !path.starts_with(&root) || !path.is_file() {
        return Err(storage::bad_request("Недоступный аудиотрек"));
    }
    if !soundtrack_is_audio(&path).map_err(storage::bad_request)? {
        return Err(storage::bad_request("Аудиотрек не содержит звук"));
    }
    Ok(Some(path))
}

fn prepare_request(state: &AppState, mut request: MontageRequest) -> Result<Planned, ApiError> {
    if !state.writes_enabled {
        return Err(storage::conflict(
            "Монтаж разрешён только в рабочем хранилище",
        ));
    }
    let project = projects::existing_project(state, &request.project_id)?;
    if request.clips.is_empty() || request.clips.len() > MAX_CLIPS {
        return Err(storage::bad_request("Выберите от 1 до 80 эпизодов"));
    }
    if !request.audio_volume.is_finite() || !(0.0..=100.0).contains(&request.audio_volume) {
        return Err(storage::bad_request("Громкость музыки должна быть 0–100"));
    }
    if !request.camera_zoom.is_finite() || !(1.0..=2.5).contains(&request.camera_zoom) {
        return Err(storage::bad_request("Увеличение камеры должно быть 1–2,5×"));
    }
    if request.layout == VideoLayout::VerticalFollow
        && request.camera_tracks.as_ref().is_none_or(|tracks| {
            tracks.len() != request.clips.len() || tracks.iter().any(Vec::is_empty)
        })
    {
        return Err(storage::bad_request(
            "Нужна SHA-проверенная траектория мяча для каждого клипа",
        ));
    }
    if request.target_duration_sec.is_some_and(|seconds| {
        !seconds.is_finite() || !(1.0..=MAX_TOTAL_SECONDS).contains(&seconds)
    }) {
        return Err(storage::bad_request(
            "Целевая длительность должна быть 1–600 секунд",
        ));
    }
    let encoder = request.encoder.as_deref().unwrap_or("auto");
    if !matches!(encoder, "auto" | "cpu" | "gpu") {
        return Err(storage::bad_request("Кодирование: auto, cpu или gpu"));
    }
    let allowed = project["videos"]
        .as_array()
        .ok_or_else(|| storage::bad_request("В проекте нет списка исходников"))?
        .iter()
        .filter_map(Value::as_str)
        .collect::<HashSet<_>>();
    let mut plans: HashMap<String, PathBuf> = HashMap::new();
    for material in &request.materials {
        if material.project_id != request.project_id {
            return Err(storage::conflict(
                "Montage material belongs to another project",
            ));
        }
        montage_material::validate_material_binding(state, material)?;
    }
    if let Some(preferred) = request.preferred_rally_run_id.as_deref() {
        if !request
            .materials
            .iter()
            .any(|row| row.rally_run_id == preferred)
        {
            return Err(storage::bad_request(
                "Выбранная CPU-версия не входит в источники монтажа",
            ));
        }
    }
    let mut clips = Vec::new();
    let mut total = 0.0;
    for clip in &request.clips {
        if !request.materials.is_empty()
            && !request.materials.iter().any(|material| {
                material.video == clip.video
                    && material
                        .intervals
                        .iter()
                        .any(|(start, end)| clip.start_frame >= *start && clip.end_frame <= *end)
            })
        {
            return Err(storage::conflict(
                "Clip is outside its frozen montage material",
            ));
        }

        if !allowed.contains(clip.video.as_str()) {
            return Err(storage::bad_request(
                "Видео не принадлежит выбранному проекту",
            ));
        }
        if clip.end_frame < clip.start_frame || clip.end_frame - clip.start_frame > 30 * 600 {
            return Err(storage::bad_request("Неправильные границы эпизода"));
        }
        let start = clip.analysis_offset_sec.unwrap_or(0.0);
        if !start.is_finite() || start < 0.0 {
            return Err(storage::bad_request("Некорректное смещение анализа"));
        }
        let source = if let Some(path) = plans.get(&clip.video) {
            path.clone()
        } else {
            let plan = preparation::plan_for(state, &request.project_id, &clip.video)?;
            let path = plan.source;
            plans.insert(clip.video.clone(), path.clone());
            path
        };
        let original =
            OriginalClip::from_analysis(&source, clip.start_frame, clip.end_frame, start)
                .map_err(storage::bad_request)?;
        total += original.duration_sec();
        if total > MAX_TOTAL_SECONDS && request.target_duration_sec.is_none() {
            return Err(storage::bad_request(
                "Общая длительность выбранных эпизодов превышает 600 секунд",
            ));
        }
        clips.push(original);
    }
    if let Some(target) = request.target_duration_sec {
        let outro_sec = if request.report_outro.is_some() {
            5.0
        } else {
            0.0
        };
        if target <= outro_sec + 1.0 {
            return Err(storage::bad_request(
                "Видео с отчётом должно быть длиннее 6 секунд",
            ));
        }
        let mut remaining = ((target - outro_sec) * 30.0).round() as u64;
        let mut fitted = Vec::new();
        for mut clip in clips {
            if remaining == 0 {
                break;
            }
            let frames = clip.end_frame - clip.start_frame + 1;
            if frames > remaining {
                clip.end_frame = clip.start_frame + remaining - 1;
            }
            remaining -= clip.end_frame - clip.start_frame + 1;
            fitted.push(clip);
        }
        clips = fitted;
        if let Some(tracks) = request.camera_tracks.as_mut() {
            tracks.truncate(clips.len());
        }
        total = clips.iter().map(OriginalClip::duration_sec).sum();
    }
    if total > MAX_TOTAL_SECONDS {
        return Err(storage::bad_request("Монтаж превышает 600 секунд"));
    }
    if total < 1.0 {
        return Err(storage::bad_request(
            "Слишком короткий монтаж (менее одной секунды)",
        ));
    }
    let audio = validate_audio_file(state, request.audio_file.as_deref())?;
    let job_id = format!("montage_{}", Uuid::new_v4().simple());
    let output_dir = state
        .data_root
        .join("projects")
        .join(&request.project_id)
        .join("montages")
        .join(&job_id);
    if output_dir.exists() {
        return Err(storage::conflict("Папка монтажа уже существует"));
    }
    let original_sources = clips
        .iter()
        .map(|clip| {
            volley_media::preparation::source_provenance(&clip.source)
                .and_then(|proof| {
                    if request.materials.iter().any(|material| {
                        material.original_source != proof
                            && request.clips.iter().any(|selected| {
                                selected.video == material.video
                                    && plans
                                        .get(&selected.video)
                                        .is_some_and(|path| path == &clip.source)
                            })
                    }) {
                        return Err("Original differs from frozen montage material".into());
                    }
                    Ok((clip.source.clone(), proof))
                })
                .map_err(storage::bad_request)
        })
        .collect::<Result<HashMap<_, _>, _>>()?;
    let recognition_sources = if request.include_recognition_data {
        crate::montage_recognition::resolve_sources(
            state,
            &request.project_id,
            &request.clips,
            &clips,
            &request.materials,
        )?
    } else {
        Vec::new()
    };
    Ok(Planned {
        original_sources,
        materials: request.materials,
        preferred_rally_run_id: request.preferred_rally_run_id,
        project_id: request.project_id,
        job_id,
        clips,
        output_dir,
        audio,
        audio_volume: request.audio_volume,
        encoder: encoder.to_owned(),
        verified_highlights: request.verified_highlights,
        layout: request.layout,
        target_duration_sec: request.target_duration_sec,
        camera_zoom: request.camera_zoom,
        camera_tracks: request.camera_tracks,
        report_outro: request.report_outro,
        recognition_sources,
    })
}

fn progress_line(line: &str, expected_sec: f64) -> Option<f64> {
    let value = line.strip_prefix("out_time=")?;
    let parts = value.split(':').collect::<Vec<_>>();
    if parts.len() != 3 || expected_sec <= 0.0 {
        return None;
    }
    let hours = parts[0].parse::<u32>().ok()?;
    let mins = parts[1].parse::<u32>().ok()?;
    let secs = parts[2].parse::<f64>().ok()?;
    if mins > 59 || !(0.0..60.0).contains(&secs) {
        return None;
    }
    let done = hours as f64 * 3600.0 + mins as f64 * 60.0 + secs;
    Some((done / expected_sec).clamp(0.0, 1.0))
}

async fn advance(status: &Arc<Mutex<JobStatus>>, index: usize, stage: &str, percent: f64) {
    let mut info = status.lock().await;
    info.completed = index;
    info.stage = stage.into();
    let incoming =
        (((index as f64 + percent.clamp(0.0, 1.0)) / info.total.max(1) as f64) * 100.0 * 100.0)
            .round()
            / 100.0;
    // Encoder fallback must not make UI progress jump backwards.
    info.overall_percent = info.overall_percent.max(incoming);
}

async fn run_ffmpeg(
    mut args: Vec<String>,
    seconds: f64,
    status: &Arc<Mutex<JobStatus>>,
    index: usize,
    stage: &str,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    if *cancel.borrow() {
        return Err("cancelled".into());
    }
    let output = args.pop().ok_or("FFmpeg args missing output")?;
    args.extend(["-progress".into(), "pipe:1".into(), "-nostats".into()]);
    args.push(output);
    advance(status, index, stage, 0.0).await;
    let mut child = Command::new("ffmpeg");
    child
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // FFmpeg can produce a long error; stderr is independently drained to
    // prevent stdout reader blocking on full OS pipe buffers.
    let mut child = child
        .spawn()
        .map_err(|e| format!("FFmpeg недоступен: {e}"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or("FFmpeg stderr pipe unavailable")?;
    let stderr_task = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut input = stderr;
        let mut tail = Vec::with_capacity(8192);
        let mut chunk = [0_u8; 4096];
        // Always drain stderr, but never retain more than 16 KiB.
        loop {
            match input.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    tail.extend_from_slice(&chunk[..count]);
                    if tail.len() > 16 * 1024 {
                        tail.drain(..tail.len() - 16 * 1024);
                    }
                }
            }
        }
        let utf = String::from_utf8_lossy(&tail);
        utf.chars()
            .rev()
            .take(700)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    });
    let stdout = child
        .stdout
        .take()
        .ok_or("FFmpeg stdout pipe unavailable")?;
    let mut lines = BufReader::new(stdout).lines();
    let started = Instant::now();
    let result: Result<(), String> = async {
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => {
                        if let Some(frac) = progress_line(&line, seconds) {
                            advance(status, index, stage, frac).await;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => return Err(format!("FFmpeg progress stream: {e}"))
                },
                changed = cancel.changed() => {
                    if changed.is_ok() && *cancel.borrow() {
                        return Err("cancelled".into());
                    }
                },
            }
        }
        let code = child
            .wait()
            .await
            .map_err(|e| format!("FFmpeg wait: {e}"))?;
        if code.success() {
            Ok(())
        } else {
            Err(format!("FFmpeg не завершился успешно ({code})"))
        }
    }
    .await;
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    let detail = stderr_task.await.unwrap_or_default();
    if result.is_ok() {
        advance(status, index, stage, 1.0).await;
    }
    result.map_err(|e| {
        if e == "cancelled" {
            e
        } else {
            format!(
                "{e}; {detail}; elapsed={:.1}s",
                started.elapsed().as_secs_f64()
            )
        }
    })
}

async fn encode_with_fallback(
    primary: impl Fn(bool) -> Vec<String>,
    duration: f64,
    encoder: &str,
    status: &Arc<Mutex<JobStatus>>,
    index: usize,
    stage: &str,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let use_gpu = encoder != "cpu";
    if use_gpu {
        let result = run_ffmpeg(primary(true), duration, status, index, stage, cancel).await;
        match result {
            Ok(()) => return Ok(()),
            Err(reason) if reason == "cancelled" => return Err(reason),
            Err(_) => {
                // Same as existing Python runner: fail over to high-quality
                // CPU encoder if NVENC is unavailable or rejects this input.
            }
        }
    }
    run_ffmpeg(primary(false), duration, status, index, stage, cancel).await
}

fn validate_rendered_profile(path: &Path, profile: (u32, u32, f64)) -> Result<(), String> {
    let (width, height, codec, fps) = native_clip_format(path)?;
    if (width, height) != (profile.0, profile.1) || codec != "h264" || (fps - profile.2).abs() > 0.1
    {
        return Err(format!(
            "FFmpeg output lost original resolution or FPS: got {width}x{height}/{fps:.5}, expected {}x{}/{:.5}",
            profile.0,profile.1,profile.2,
        ));
    }
    Ok(())
}
fn validate_rendered(path: &Path, expected_duration: f64) -> Result<(), String> {
    let stat = fs::metadata(path).map_err(|e| format!("Ролик не создан: {e}"))?;
    if !stat.is_file() || stat.len() < 1024 {
        return Err("Пустой файл результата FFmpeg".into());
    }
    let actual = probe(path)?.duration_sec;
    if !actual.is_finite()
        || actual <= 0.0
        || actual < (expected_duration - 0.35).max(0.01)
        || actual > expected_duration + 0.75
    {
        return Err(format!(
            "Неправильная длительность результата: {actual:.3} c, план {expected_duration:.3} c"
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
static FILTER_SCRIPT_OPTION: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

#[cfg(any(not(windows), test))]
fn montage_filter_script_option(help: &str) -> &'static str {
    if help
        .lines()
        .any(|line| line.split_whitespace().next() == Some("-filter_complex_script"))
    {
        "-filter_complex_script"
    } else {
        "-/filter_complex"
    }
}

fn externalize_montage_filter(args: &mut [String], path: &Path) -> Result<(), String> {
    let index = args
        .iter()
        .position(|arg| arg == "-filter_complex")
        .filter(|index| index + 1 < args.len())
        .ok_or("Missing montage filter graph")?;
    fs::write(path, &args[index + 1])
        .map_err(|error| format!("Cannot save montage filter graph: {error}"))?;
    #[cfg(windows)]
    let option = "-/filter_complex";
    #[cfg(not(windows))]
    let option = *FILTER_SCRIPT_OPTION.get_or_init(|| {
        let help = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-h", "full"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        montage_filter_script_option(&help)
    });
    args[index] = option.into();
    args[index + 1] = path.to_string_lossy().into_owned();
    Ok(())
}

async fn render(
    plan: Planned,
    status: Arc<Mutex<JobStatus>>,
    mut cancel: watch::Receiver<bool>,
    sdvg: Option<crate::native_sdvg_montage::Layers>,
) {
    let receipt_path = plan.output_dir.join("selection.json");
    let output = plan.output_dir.join("montage.mp4");
    let segments = plan.output_dir.join("_render_temp");
    let result: Result<(), String> = async {
        fs::create_dir_all(&segments).map_err(|e| format!("Нельзя создать папку монтажа: {e}"))?;
        let mut paths = Vec::new();
        let mut formats = Vec::new();
        let mut total_duration: f64 = plan.clips.iter().map(OriginalClip::duration_sec).sum();
        let mut follow_tracks = plan.camera_tracks.clone().unwrap_or_default();
        for (index, clip) in plan.clips.iter().enumerate() {
            if *cancel.borrow() {
                return Err("cancelled".into());
            }
            let proof = plan.original_sources.get(&clip.source).ok_or("Missing montage original proof")?;
            volley_media::preparation::verify_source_provenance(&clip.source, proof)?;
            let target = segments.join(format!("segment_{index:04}.mp4"));
            let seconds = clip.duration_sec();
            encode_with_fallback(
                |hardware| clip.extract_args(&target, hardware),
                seconds,
                &plan.encoder,
                &status,
                index,
                &format!("Исходный фрагмент {} из {}", index + 1, plan.clips.len()),
                &mut cancel,
            )
            .await?;
            // ffprobe-based segment verification blocks; keep it off workers.
            let verify_target = target.clone();
            let verify_clip = clip.clone();
            let actual_format = tokio::task::spawn_blocking(move || {
                validate_rendered(&verify_target, seconds)?;
                let format = native_clip_format(&verify_target)?;
                verify_original_segment(&verify_clip, &format)?;
                Ok::<_, String>(format)
            })
            .await
            .map_err(|e| format!("Montage segment verify task: {e}"))??;
            formats.push(actual_format);
            paths.push(target);
        }

        let mut final_profile = output_profile_for_layout(&formats, plan.layout)?;
        if let Some(outro) = &plan.report_outro {
            let text = outro["lines"].as_array()
                .ok_or("Missing validated report statistics lines")?
                .iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
            if text.len() > 2200 || text.is_empty() {
                return Err("Invalid verified report summary".into());
            }
            let text_path = segments.join("report-stats.txt");
            fs::write(&text_path, text.as_bytes())
                .map_err(|e| format!("Cannot write report statistics: {e}"))?;
            // FFmpeg parses ':' in Windows drive letters and the filter's
            // escaping separately. Use a relative textfile in the controlled
            // montage temporary directory by changing the FFmpeg cwd.
            let card = segments.join("report-outro.mp4");
            let filter_path = text_path.to_string_lossy()
                .replace('\\', "/").replace(':', "\\:");
            let font_size = (final_profile.1 / 34).clamp(20, 66);
            let fonts = [
                Path::new(r"C:\Windows\Fonts\segoeui.ttf"),
                Path::new(r"C:\Windows\Fonts\arial.ttf"),
                Path::new("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
                Path::new("/System/Library/Fonts/Supplemental/Arial.ttf"),
            ];
            let font = fonts.iter().find(|font|font.is_file())
                .ok_or("Шрифт для титров статистики не найден на сервере")?;
            let font_path = font.to_string_lossy()
                .replace('\\', "/").replace(':', "\\:");
            let filter = format!(
                "drawtext=fontfile='{}':textfile='{}':fontcolor=white:fontsize={}:line_spacing=12:x=(w-text_w)/2:y=(h-text_h)/2",
                font_path, filter_path, font_size
            );
            let card_args = |hardware| {
                let mut args = vec![
                "-nostdin".into(), "-hide_banner".into(), "-loglevel".into(), "error".into(),
                "-y".into(), "-f".into(), "lavfi".into(), "-i".into(),
                format!("color=c=0x111827:s={}x{}:r={:.8}:d=5", final_profile.0, final_profile.1, final_profile.2),
                "-vf".into(), filter.clone(),
                "-frames:v".into(), format!("{}", (final_profile.2 * 5.0).round() as u64),
                ];
                args.extend(encode_flags(hardware));
                args.extend(["-movflags".into(), "+faststart".into(), card.to_string_lossy().into_owned()]);
                args
            };
            encode_with_fallback(card_args, 5.0, &plan.encoder, &status, paths.len(), "Статистика матча", &mut cancel).await?;
            let check_card = card.clone();
            let card_format = tokio::task::spawn_blocking(move || {
                validate_rendered(&check_card, 5.0)?;
                native_clip_format(&check_card)
            }).await.map_err(|e| format!("Statistics card verification: {e}"))??;
            paths.push(card);
            formats.push(card_format);
            if plan.layout == VideoLayout::VerticalFollow {
                // Statistics slate must remain centered and fully visible, no zoom.
                follow_tracks.push(vec![CameraPoint{time_sec:0.0,x:0.5,y:0.5}]);
            }
            total_duration += 5.0;
        }
        let join_index = paths.len();
        let joined = segments.join("joined.mp4");
        let playlist = segments.join("sources.concat.txt");
        fs::write(&playlist, concat_playlist(&paths)?)
            .map_err(|e| format!("Нельзя сохранить список клипов: {e}"))?;
        let mut used_copy = false;
        if plan.layout != VideoLayout::VerticalFollow
            && plan.report_outro.is_none() && can_stream_copy(&formats)
            && (plan.layout == VideoLayout::Original
                || formats[0].0 == final_profile.0 && formats[0].1 == final_profile.1)
        {
            let args = compose_args_for_layout(
                &paths,
                &formats,
                &joined,
                Some(&playlist),
                false,
                plan.layout,
            )?;
            match run_ffmpeg(
                args,
                total_duration,
                &status,
                join_index,
                "Сборка исходных фрагментов",
                &mut cancel,
            )
            .await
            {
                Ok(()) => used_copy = true,
                Err(e) if e == "cancelled" => return Err(e),
                Err(_) => {
                    let _ = fs::remove_file(&joined);
                }
            }
        }
        if !used_copy {
            // Construct and validate both encoder plans BEFORE starting
            // FFmpeg. Never silently run an empty command on plan failure.
            let mut gpu_args = if plan.layout == VideoLayout::VerticalFollow {
                compose_follow_args(&paths, &formats, &follow_tracks, plan.camera_zoom, &joined, true)?
            } else {
                compose_args_for_layout(&paths, &formats, &joined, None, true, plan.layout)?
            };
            let mut cpu_args = if plan.layout == VideoLayout::VerticalFollow {
                compose_follow_args(&paths, &formats, &follow_tracks, plan.camera_zoom, &joined, false)?
            } else {
                compose_args_for_layout(&paths, &formats, &joined, None, false, plan.layout)?
            };
            if plan.layout != VideoLayout::Original {
                externalize_montage_filter(&mut gpu_args, &segments.join("montage-gpu.filtergraph"))?;
                externalize_montage_filter(&mut cpu_args, &segments.join("montage-cpu.filtergraph"))?;
            }
            encode_with_fallback(
                |gpu| {
                    if gpu {
                        gpu_args.clone()
                    } else {
                        cpu_args.clone()
                    }
                },
                total_duration,
                &plan.encoder,
                &status,
                join_index,
                "Сборка исходных фрагментов",
                &mut cancel,
            )
            .await?;
        }
        let verify_joined = joined.clone();
        tokio::task::spawn_blocking(move || {
            validate_rendered(&verify_joined, total_duration)?;
            validate_rendered_profile(&verify_joined, final_profile)?;
            verify_mp4_quality(&verify_joined, final_profile, total_duration, false)
        })
        .await
        .map_err(|e| format!("Montage join verify task: {e}"))??;
        let mut has_audio = plan.audio.is_some();
        let final_path = if let Some(layers) = &sdvg {
            let edit = &layers.edit;
            let source_checks = layers.sources.clone();
            tokio::task::spawn_blocking(move || {
                for (path, proof) in source_checks {
                    volley_media::preparation::verify_source_provenance(&path, &proof)?;
                }
                Ok::<_, String>(())
            }).await.map_err(|e| e.to_string())??;
            volley_media::sdvg::write_assets(&segments, edit)?;
            let mut cards = Vec::new();
            for index in 0..edit.cards.len() {
                let target = segments.join(format!("attack_{index:03}.mkv"));
                run_ffmpeg(
                    volley_media::sdvg::card_args(edit, index, &segments, &target),
                    volley_media::sdvg::card_frames(edit, index) as f64 / 30.0,
                    &status, join_index + 1 + index, &format!("Карточка касания {}", index + 1),
                    &mut cancel,
                ).await?;
                cards.push(target);
            }
            let playlist = segments.join("attacks.ffconcat");
            fs::write(&playlist, concat_playlist(&cards)?).map_err(|e| e.to_string())?;
            let finished = segments.join("sdvg.mp4");
            let mut gpu = volley_media::sdvg::finish_args(edit, &joined, &playlist, &segments, &finished, true);
            let mut cpu = volley_media::sdvg::finish_args(edit, &joined, &playlist, &segments, &finished, false);
            externalize_montage_filter(&mut gpu, &segments.join("sdvg-gpu.filtergraph"))?;
            externalize_montage_filter(&mut cpu, &segments.join("sdvg-cpu.filtergraph"))?;
            encode_with_fallback(
                |hardware| if hardware {gpu.clone()} else {cpu.clone()},
                edit.duration_sec, &plan.encoder, &status, join_index + 1 + cards.len(),
                "Сборка СДВГ", &mut cancel,
            ).await?;
            final_profile = volley_media::sdvg::PROFILE;
            has_audio = true;
            finished
        } else if let Some(audio) = &plan.audio {
            let with_music = segments.join("with_music.mp4");
            let args = soundtrack_args(
                &joined,
                audio,
                &with_music,
                total_duration,
                plan.audio_volume,
            )?;
            run_ffmpeg(
                args,
                total_duration,
                &status,
                join_index + 1,
                "Наложение музыки",
                &mut cancel,
            )
            .await?;
            let verify_music = with_music.clone();
            tokio::task::spawn_blocking(move || {
                validate_rendered(&verify_music, total_duration)?;
                validate_rendered_profile(&verify_music, final_profile)?;
                verify_mp4_quality(&verify_music, final_profile, total_duration, true)
            })
            .await
            .map_err(|e| format!("Montage music verify task: {e}"))??;
            with_music
        } else {
            let with_original = segments.join("with_original_audio.mp4");
            let audio_video = joined.clone();
            let audio_clips = plan.clips.clone();
            let audio_output = with_original.clone();
            let args = tokio::task::spawn_blocking(move || {
                original_audio_args(&audio_video, &audio_clips, &audio_output, total_duration)
            }).await.map_err(|e| format!("Montage original audio task: {e}"))??;
            if let Some(args) = args {
                status.lock().await.total += 1;
                run_ffmpeg(
                    args, total_duration, &status, join_index + 1,
                    "Сохранение исходного звука", &mut cancel,
                ).await?;
                has_audio = true;
                with_original
            } else {
                joined
            }
        };
        let verify_final = final_path.clone();
        let quality = tokio::task::spawn_blocking(move || {
            verify_mp4_quality(&verify_final, final_profile, total_duration, has_audio)
        })
        .await
        .map_err(|e| format!("Montage final verify task: {e}"))??;
        if *cancel.borrow() {
            return Err("cancelled".into());
        }
        fs::rename(final_path, &output)
            .map_err(|e| format!("Не удалось сохранить готовый монтаж: {e}"))?;
        for (source, proof) in &plan.original_sources {
            volley_media::preparation::verify_source_provenance(source, proof)?;
        }
        let report = json!({
            "schema":"volley-rust-montage/1",
            "id":plan.job_id,
            "project_id":plan.project_id,
            "render_source":"original_recording",
            "audio_source":if sdvg.is_some() { "sdvg_soundtrack" } else if plan.audio.is_some() { "music" } else if has_audio { "original_recording" } else { "none" },
            "montage_materials":plan.materials,
            "preferred_rally_run_id":plan.preferred_rally_run_id,
            "original_sources":plan.original_sources.iter().map(|(path,proof)| json!({"source":path,"proof":proof})).collect::<Vec<_>>(),
            "original_resolution_verified":sdvg.is_none() && plan.layout==VideoLayout::Original,
            "source_clips_native_resolution_verified":true,
            "layout":if sdvg.is_some() { VideoLayout::Vertical } else { plan.layout },
            "sdvg":sdvg.as_ref().map(|layers| &layers.receipt),
            "entire_frame_visible_without_cropping":plan.layout!=VideoLayout::VerticalFollow,
            "mp4_quality":quality,
            "output_dimensions":{"width":final_profile.0,"height":final_profile.1},
            "output_fps":final_profile.2,
            "quality_policy":if sdvg.is_some() { "portrait_sdvg_layers_h264" } else if plan.layout==VideoLayout::VerticalFollow {
                "portrait_follow_sha_verified_ball_crop_lanczos_h264"
            }else if matches!(plan.layout, VideoLayout::Vertical | VideoLayout::VerticalBlur) {
                "portrait_9x16_fit_blurred_source_background_lanczos_h264"
            }else{
                "native_resolution_no_downsampling_h264_crf15_nvenc_cq17"
            },
            "verified_highlights":plan.verified_highlights,
            "verified_report":plan.report_outro,
            "camera_zoom":plan.camera_zoom,
            "camera_tracking_sha_verified":plan.layout==VideoLayout::VerticalFollow,
            "duration_sec":total_duration,
            "requested_duration_sec":plan.target_duration_sec,
            "shortage_sec":plan.target_duration_sec.map(|target| (target-total_duration).max(0.0)),
            "selected":plan.clips.iter().map(OriginalClip::receipt).collect::<Vec<_>>(),
            "music":plan.audio.as_ref().map(|path| json!({
                "source":path.file_name().and_then(|name|name.to_str()),
                "volume":plan.audio_volume
            })),
            "file":"montage.mp4",
            "recognition_archive": !plan.recognition_sources.is_empty()
        });
        crate::storage::write_json_atomic(&receipt_path, &report)
            .map_err(|e| format!("Cannot save montage manifest: {e:?}"))?;
        if !plan.recognition_sources.is_empty() {
            let stage = { status.lock().await.total - 1 };
            advance(&status, stage, "Упаковка данных распознавания", 0.0).await;
            let root = plan.output_dir.clone();
            let clips = plan.clips.clone();
            let sources = plan.recognition_sources.clone();
            let receipt = receipt_path.clone();
            let cancelled = cancel.clone();
            tokio::task::spawn_blocking(move || {
                crate::montage_recognition::build_archive(&root, &clips, &sources, &receipt, &cancelled)
            }).await.map_err(|e| format!("Recognition archive worker failed: {e}"))??;
        }
        // Internal transcoding files can be reclaimed without touching
        // the final output or the input videos.
        let cleanup = segments.clone();
        let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(&cleanup)).await;
        Ok(())
    }
    .await;

    let mut data = status.lock().await;
    match result {
        Ok(()) => {
            data.state = "complete";
            data.overall_percent = 100.0;
            data.completed = data.total;
            data.stage = "Монтаж готов".into();
            data.output = Some(output);
        }
        Err(error) if error == "cancelled" => {
            data.state = "cancelled";
            data.stage = "Отменено".into();
            // Only the unique job-owned isolated directory is cleaned; never original media.
            let cleanup = plan.output_dir.clone();
            let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(&cleanup)).await;
        }
        Err(error) => {
            data.state = "failed";
            data.stage = "Ошибка монтажа".into();
            data.error = error;
        }
    }
}

pub async fn start_native_montage(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<MontageRequest>,
) -> ApiResult<Value> {
    start_montage(state, headers, request, None).await
}

pub(crate) async fn start_montage(
    state: Arc<AppState>,
    headers: HeaderMap,
    request: MontageRequest,
    sdvg: Option<crate::native_sdvg_montage::Layers>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    let _guard = project_guard::write_guard(&state, &request.project_id)?;
    // Check active jobs first; do not block status/cancel while FFprobe
    // reads source metadata. Recheck the slot before publishing the job.
    let current = state.montage.current.lock().await;
    if let Some(existing) = current.as_ref() {
        let snapshot = existing.status.lock().await;
        if matches!(snapshot.state, "queued" | "running") {
            return Err(storage::conflict("Другой монтаж ещё выполняется"));
        }
    }
    drop(current);
    let selected = tokio::task::spawn_blocking({
        let state = state.clone();
        move || prepare_request(&state, request)
    })
    .await
    .map_err(|e| storage::internal(format!("Montage planning task failed: {e}")))??;
    let mut current = state.montage.current.lock().await;
    if let Some(existing) = current.as_ref() {
        if matches!(existing.status.lock().await.state, "queued" | "running") {
            return Err(storage::conflict("Другой монтаж уже начал работу"));
        }
    }
    // Archive may have started while FFprobe planned this job; reject it
    // before publishing a new worker in the montage slot.
    projects::existing_project(&state, &selected.project_id)?;
    let total = selected.clips.len()
        + 1
        + usize::from(selected.audio.is_some())
        + usize::from(!selected.recognition_sources.is_empty())
        + sdvg
            .as_ref()
            .map_or(0, |layers| layers.edit.cards.len() + 1);
    let job_id = selected.job_id.clone();
    let status = Arc::new(Mutex::new(JobStatus {
        id: job_id.clone(),
        project_id: selected.project_id.clone(),
        state: "queued",
        stage: "Ожидание запуска".into(),
        completed: 0,
        total,
        overall_percent: 0.0,
        error: String::new(),
        output: None,
        recognition_archive: !selected.recognition_sources.is_empty(),
    }));
    let (tx, rx) = watch::channel(false);
    *current = Some(MontageJob {
        status: status.clone(),
        cancel: tx,
    });
    tokio::spawn(async move {
        status.lock().await.state = "running";
        render(selected, status, rx, sdvg).await;
    });
    Ok(Json(json!({"job_id":job_id, "status":"queued"})))
}

pub async fn native_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let current = state.montage.current.lock().await;
    if let Some(job) = current.as_ref() {
        Json(job.status.lock().await.as_json())
    } else {
        Json(json!({"state":"idle"}))
    }
}

pub async fn native_cancel(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !state.writes_enabled {
        return Err(storage::conflict(
            "Монтаж не запущен в изолированном режиме",
        ));
    }
    let id = request["job_id"].as_str().unwrap_or_default();
    let current = state.montage.current.lock().await;
    let job = current
        .as_ref()
        .ok_or_else(|| storage::not_found("Задача монтажа не найдена"))?;
    if job.status.lock().await.id != id {
        return Err(storage::not_found("Задача монтажа не найдена"));
    }
    let active = matches!(job.status.lock().await.state, "queued" | "running");
    if active {
        let _ = job.cancel.send(true);
    }
    Ok(Json(json!({"cancel_requested":active,"job_id":id})))
}

fn completed_montage(
    state: &AppState,
    project_id: &str,
    id: &str,
) -> Result<(PathBuf, Value), ApiError> {
    projects::existing_project(state, project_id)?;
    if id.len() != 40
        || !id.starts_with("montage_")
        || !id.as_bytes()[8..].iter().all(u8::is_ascii_hexdigit)
    {
        return Err(storage::bad_request("Некорректный идентификатор монтажа"));
    }
    let folder = state
        .data_root
        .join("projects")
        .join(project_id)
        .join("montages")
        .join(id);
    let receipt = storage::read_json(&folder.join("selection.json"))?
        .ok_or_else(|| storage::not_found("Монтаж не найден"))?;
    if receipt["schema"].as_str() != Some("volley-rust-montage/1")
        || receipt["id"].as_str() != Some(id)
        || receipt["project_id"].as_str() != Some(project_id)
        || receipt["render_source"].as_str() != Some("original_recording")
        || receipt["file"].as_str() != Some("montage.mp4")
    {
        return Err(storage::not_found("Данные монтажа повреждены"));
    }
    let folder = folder
        .canonicalize()
        .map_err(|_| storage::not_found("Каталог монтажа не найден"))?;
    let output = folder
        .join("montage.mp4")
        .canonicalize()
        .map_err(|_| storage::not_found("MP4 не найден"))?;
    // Never follow an exported symlink outside the validated montage folder.
    if !output.starts_with(&folder) {
        return Err(storage::not_found("MP4 вне каталога монтажа"));
    }
    let meta = output
        .metadata()
        .map_err(|_| storage::not_found("MP4 не найден"))?;
    if !meta.is_file() || meta.len() < 1024 {
        return Err(storage::not_found("MP4 не найден"));
    }
    Ok((output, receipt))
}

fn list_montages(state: &AppState, project_id: &str) -> Result<Vec<Value>, ApiError> {
    projects::existing_project(state, project_id)?;
    let dir = state
        .data_root
        .join("projects")
        .join(project_id)
        .join("montages");
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut results = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok((output, receipt)) = completed_montage(state, project_id, &id) else {
            continue;
        };
        let Ok(stat) = output.metadata() else {
            continue;
        };
        let url = format!("/api/montage/native/media?project_id={project_id}&job_id={id}");
        let archive = receipt["recognition_archive"] == true
            && output.with_file_name("montage.zip").is_file();
        let sources = receipt["montage_materials"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|material| material["rally_run_id"].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let preferred = receipt["preferred_rally_run_id"]
            .as_str()
            .filter(|id| sources.contains(id));
        let mut ordered_sources = sources
            .iter()
            .map(|id| (*id).to_owned())
            .collect::<Vec<_>>();
        if let Some(id) = preferred {
            ordered_sources.retain(|source| source != id);
            ordered_sources.insert(0, id.to_owned());
        }
        let created_at = stat
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| time.as_secs())
            .unwrap_or_default();
        let label = if !receipt["verified_highlights"].is_null() {
            "Рилс игрока"
        } else if !receipt["verified_report"].is_null() {
            "Видео с отчётом"
        } else {
            "Розыгрыши"
        };
        results.push(json!({
            "id": id,
            "name": "montage.mp4",
            "label": label,
            "created_at": created_at,
            "source_run_ids": ordered_sources,
            "preferred_rally_run_id": preferred,
            "project_id": project_id,
            "duration_sec": receipt["duration_sec"],
            "verified_highlights":receipt["verified_highlights"],
            "render_source": "original_recording",
            "layout":receipt["layout"],
            "mp4_quality":receipt["mp4_quality"],
            "clips": receipt["selected"].as_array().map(Vec::len).unwrap_or(0),
            "music": receipt.get("music").filter(|value| !value.is_null()).is_some(),
            "size_mb": ((stat.len() as f64 / 1024.0 / 1024.0)*10.0).round()/10.0,
            "url": url,
            "download_url": url,
            "archive_url": archive.then(|| format!("{url}&archive=1")),
        }));
    }
    results.sort_by(|a, b| {
        b["created_at"]
            .as_u64()
            .cmp(&a["created_at"].as_u64())
            .then_with(|| b["id"].as_str().cmp(&a["id"].as_str()))
    });
    Ok(results)
}

pub async fn native_library(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    let project_id = query.get("project_id").cloned();
    let results = tokio::task::spawn_blocking(move || {
        let projects = projects::load_projects(&state)?;
        let ids = projects
            .into_iter()
            .filter_map(|row| {
                let id = row["id"].as_str()?.to_owned();
                let name = row["name"]
                    .as_str()
                    .or_else(|| row["title"].as_str())
                    .unwrap_or(&id)
                    .to_owned();
                if project_id.as_ref().is_some_and(|expected| expected != &id) {
                    return None;
                }
                Some((id, name))
            })
            .collect::<Vec<_>>();
        if let Some(requested) = &project_id {
            projects::existing_project(&state, requested)?;
        }
        let mut videos = Vec::new();
        for (id, name) in ids {
            for mut video in list_montages(&state, &id)? {
                video["project_name"] = json!(name);
                videos.push(video);
            }
        }
        if project_id.is_none() {
            videos.extend(crate::quick_reel::list_completed(&state));
        }
        videos.sort_by(|a, b| {
            b["created_at"]
                .as_u64()
                .cmp(&a["created_at"].as_u64())
                .then_with(|| b["id"].as_str().cmp(&a["id"].as_str()))
        });
        Ok::<_, ApiError>(videos)
    })
    .await
    .map_err(|error| storage::internal(format!("Montage listing failed: {error}")))??;
    Ok(Json(json!({"videos": results})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MontageDeleteRequest {
    project_id: Option<String>,
    job_id: String,
}

pub async fn native_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<MontageDeleteRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !state.writes_enabled {
        return Err(storage::conflict("Удаление недоступно в режиме чтения"));
    }
    let Some(project_id) = request.project_id else {
        return crate::quick_reel::delete_completed(&state, &request.job_id).await;
    };
    let _guard = project_guard::write_guard(&state, &project_id)?;
    if state.montage.has_active_for_project(&project_id).await {
        return Err(storage::conflict("Дождитесь завершения текущего монтажа"));
    }
    let job_id = request.job_id;
    let state_copy = state.clone();
    tokio::task::spawn_blocking(move || {
        let (output, _) = completed_montage(&state_copy, &project_id, &job_id)?;
        let folder = output
            .parent()
            .ok_or_else(|| storage::bad_request("Некорректный каталог монтажа"))?;
        let root = state_copy
            .data_root
            .join("projects")
            .join(&project_id)
            .join("montages");
        let root = root
            .canonicalize()
            .map_err(|_| storage::not_found("Каталог монтажей не найден"))?;
        if folder.parent() != Some(root.as_path())
            || fs::symlink_metadata(folder).is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return Err(storage::bad_request("Каталог монтажа вне проекта"));
        }
        fs::remove_dir_all(folder)
            .map_err(|error| storage::internal(format!("Не удалось удалить монтаж: {error}")))?;
        Ok::<_, ApiError>(Json(json!({"deleted": true, "job_id": job_id})))
    })
    .await
    .map_err(|error| storage::internal(format!("Montage delete failed: {error}")))?
}

pub async fn native_media(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<axum::http::Response<axum::body::Body>, ApiError> {
    let project_id = query
        .get("project_id")
        .ok_or_else(|| storage::bad_request("Укажите проект"))?
        .to_owned();
    let job_id = query
        .get("job_id")
        .ok_or_else(|| storage::bad_request("Укажите монтаж"))?
        .to_owned();
    let reading = state.clone();
    let (path, receipt) =
        tokio::task::spawn_blocking(move || completed_montage(&reading, &project_id, &job_id))
            .await
            .map_err(|error| {
                storage::internal(format!("Montage media lookup failed: {error}"))
            })??;
    if query.get("archive").is_some_and(|value| value == "1") {
        if receipt["recognition_archive"] != true {
            return Err(storage::not_found("Архив распознавания не создан"));
        }
        let folder = path
            .parent()
            .ok_or_else(|| storage::not_found("Каталог монтажа не найден"))?;
        let archive = folder
            .join("montage.zip")
            .canonicalize()
            .map_err(|_| storage::not_found("Архив распознавания не найден"))?;
        if !archive.starts_with(folder) || !archive.is_file() {
            return Err(storage::not_found("Недоступный архив распознавания"));
        }
        let file = tokio::fs::File::open(&archive)
            .await
            .map_err(|_| storage::not_found("Архив распознавания не найден"))?;
        let size = file
            .metadata()
            .await
            .map_err(|e| storage::internal(format!("Archive metadata: {e}")))?
            .len();
        return Ok(axum::http::Response::builder()
            .header(axum::http::header::CONTENT_TYPE, "application/zip")
            .header(
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"montage-with-recognition.zip\"",
            )
            .header(axum::http::header::CONTENT_LENGTH, size.to_string())
            .body(axum::body::Body::from_stream(
                tokio_util::io::ReaderStream::new(file),
            ))
            .expect("Static ZIP headers"));
    }
    crate::playback::serve_mp4(path, &headers).await
}

/// Upload a soundtrack exclusively to the isolated Rust montage sandbox.
/// The submitted filename is never used as a filesystem path.
pub async fn native_upload_audio(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: axum::extract::Multipart,
) -> ApiResult<Value> {
    use tokio::io::AsyncWriteExt;

    storage::validate_origin(&headers)?;
    if !state.writes_enabled {
        return Err(storage::conflict(
            "Загрузка музыки требует рабочего хранилища",
        ));
    }
    const LIMIT: usize = 90 * 1024 * 1024;
    let mut file = multipart
        .next_field()
        .await
        .map_err(|error| storage::bad_request(format!("Ошибка загрузки музыки: {error}")))?
        .ok_or_else(|| storage::bad_request("Аудиофайл не передан"))?;

    if file.name() != Some("file") {
        return Err(storage::bad_request("Ожидалось поле file"));
    }
    let origin = file.file_name().unwrap_or_default().to_owned();
    let extension = Path::new(&origin)
        .extension()
        .and_then(|text| text.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(
        extension.as_str(),
        "mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "opus"
    ) {
        return Err(storage::bad_request("Формат музыки не поддерживается"));
    }

    let directory = state.data_root.join("uploads").join("music");
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| {
            storage::internal(format!("Cannot create project music directory: {error}"))
        })?;
    let filename = format!("track_{}.{}", Uuid::new_v4().simple(), extension);
    let target = directory.join(&filename);
    let temp = directory.join(format!(".{filename}.upload"));
    let mut output = tokio::fs::File::create(&temp)
        .await
        .map_err(|error| storage::internal(format!("Cannot create audio upload: {error}")))?;
    let mut uploaded = 0usize;
    let result: Result<(), ApiError> = async {
        while let Some(chunk) = file
            .chunk()
            .await
            .map_err(|error| storage::bad_request(format!("Audio stream failed: {error}")))?
        {
            uploaded = uploaded
                .checked_add(chunk.len())
                .ok_or_else(|| storage::bad_request("Аудиофайл слишком большой"))?;
            if uploaded > LIMIT {
                return Err(storage::bad_request("Музыка не должна превышать 90 МиБ"));
            }
            output.write_all(&chunk).await.map_err(|error| {
                storage::internal(format!("Cannot write uploaded audio: {error}"))
            })?;
        }
        if uploaded < 128 {
            return Err(storage::bad_request("Пустой или повреждённый аудиофайл"));
        }
        output
            .flush()
            .await
            .map_err(|error| storage::internal(format!("Audio flush failed: {error}")))?;
        Ok(())
    }
    .await;
    drop(output);
    if let Err(error) = result {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(error);
    }

    let probe_path = temp.clone();
    let audio = tokio::task::spawn_blocking(move || soundtrack_is_audio(&probe_path))
        .await
        .map_err(|error| storage::internal(format!("Audio probe failed: {error}")))?;
    match audio {
        Ok(true) => {}
        Ok(false) => {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(storage::bad_request("Аудиодорожка не найдена"));
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(storage::bad_request(error));
        }
    }
    tokio::fs::rename(&temp, &target)
        .await
        .map_err(|error| storage::internal(format!("Cannot publish audio upload: {error}")))?;
    let duration_path = target.clone();
    let duration_sec = tokio::task::spawn_blocking(move || {
        let info = volley_media::ffprobe(&duration_path)?;
        let seconds = info["format"]["duration"]
            .as_str()
            .and_then(|value| value.parse::<f64>().ok())
            .or_else(|| {
                info["streams"].as_array().and_then(|streams| {
                    streams
                        .iter()
                        .filter(|s| s["codec_type"] == "audio")
                        .filter_map(|s| s["duration"].as_str().and_then(|v| v.parse::<f64>().ok()))
                        .next()
                })
            });
        Ok::<_, String>(seconds.filter(|v| v.is_finite() && *v > 0.0))
    })
    .await
    .map_err(|error| storage::internal(format!("Audio duration probe: {error}")))?
    .map_err(storage::bad_request)?;
    Ok(Json(
        json!({"audio_file":filename,"bytes":uploaded,"duration_sec":duration_sec}),
    ))
}

#[derive(Debug, Deserialize)]
pub struct MontageFromRunRequest {
    #[serde(default)]
    pub include_recognition_data: bool,
    #[serde(flatten)]
    pub selection: crate::rallies::SelectionRequest,
    #[serde(default)]
    pub audio_file: Option<String>,
    #[serde(default = "default_volume")]
    pub audio_volume: f64,
    #[serde(default)]
    pub encoder: Option<String>,
    #[serde(default)]
    pub layout: VideoLayout,
}

/// Verified CPU-run selection is the only source of rally boundaries for
/// this route. The caller never supplies source offsets or frame intervals.
pub async fn start_native_from_run(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<MontageFromRunRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !state.writes_enabled {
        return Err(storage::conflict(
            "Монтаж разрешён только в рабочем хранилище",
        ));
    }
    let selection = tokio::task::spawn_blocking({
        let state = state.clone();
        let request = request.selection;
        move || crate::rallies::select_for_montage(&state, &request)
    })
    .await
    .map_err(|error| storage::internal(format!("Montage run planning failed: {error}")))??;
    if selection.selected.is_empty() {
        return Err(storage::bad_request("Нет выбранных полных розыгрышей"));
    }
    if selection.selected.len() > MAX_CLIPS {
        return Err(storage::bad_request(
            "Слишком много розыгрышей для одного монтажа (максимум 80)",
        ));
    }
    let focus = selection.player_filter.clone();
    let selected_count = selection.selected.len();
    let clips = selection
        .selected
        .into_iter()
        .map(|scene| SelectedClip {
            video: scene.video,
            start_frame: scene.rally.source_start_frame,
            end_frame: scene.rally.source_end_frame,
            analysis_offset_sec: Some(scene.analysis_offset_sec),
        })
        .collect();
    let montage_request = MontageRequest {
        materials: Vec::new(),
        preferred_rally_run_id: None,
        project_id: selection.project_id,
        clips,
        audio_file: request.audio_file,
        audio_volume: request.audio_volume,
        encoder: request.encoder,
        layout: request.layout,
        include_recognition_data: request.include_recognition_data,
        target_duration_sec: None,
        camera_zoom: default_camera_zoom(),
        camera_tracks: None,
        verified_highlights: None,
        report_outro: None,
    };
    let Json(mut response) =
        start_native_montage(State(state), headers, Json(montage_request)).await?;
    response["selected_complete_rallies"] = json!(selected_count);
    if let Some(focus) = focus {
        response["player_filter"] = serde_json::to_value(focus)
            .map_err(|e| storage::internal(format!("Player focus serialization failed: {e}")))?;
    }
    Ok(Json(response))
}

#[cfg(test)]
mod highlight_cancellation_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn legacy_ffmpeg_filter_graph_file_option_is_supported() {
        assert_eq!(
            montage_filter_script_option(
                "  -filter_complex_script filename  read filtergraph from file\n"
            ),
            "-filter_complex_script"
        );
        assert_eq!(
            montage_filter_script_option("  -filter_complex graph_description\n"),
            "-/filter_complex"
        );
    }

    fn fixture_status() -> Arc<Mutex<JobStatus>> {
        Arc::new(Mutex::new(JobStatus {
            id: "montage_test".into(),
            project_id: "abcdef012345".into(),
            state: "queued",
            stage: "queued".into(),
            completed: 0,
            total: 1,
            overall_percent: 0.0,
            error: String::new(),
            output: None,
            recognition_archive: false,
        }))
    }

    #[tokio::test]
    async fn montage_preserves_original_audio_and_silent_clip_timing() {
        let root = std::env::temp_dir().join(format!("volley-source-audio-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("original.mp4");
        let silent = root.join("silent.mp4");
        let generated = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x180:r=30:d=2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000:duration=2",
                "-af",
                "volume=enable='lt(t,1)':volume=0",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            generated.status.success(),
            "{}",
            String::from_utf8_lossy(&generated.stderr)
        );
        let generated = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&source)
            .args(["-an", "-c:v", "copy"])
            .arg(&silent)
            .output()
            .unwrap();
        assert!(generated.status.success());
        let output = root.join("render");
        let clips = vec![
            OriginalClip::from_analysis(&silent, 0, 14, 0.0).unwrap(),
            OriginalClip::from_analysis(&source, 0, 14, 1.0).unwrap(),
        ];
        let plan_for = |clips: Vec<OriginalClip>, output_dir, audio| {
            let original_sources = clips
                .iter()
                .map(|clip| {
                    (
                        clip.source.clone(),
                        volley_media::preparation::source_provenance(&clip.source).unwrap(),
                    )
                })
                .collect();
            Planned {
                project_id: "abcdef012345".into(),
                job_id: "montage_test".into(),
                original_sources,
                materials: Vec::new(),
                preferred_rally_run_id: None,
                clips,
                output_dir,
                audio,
                audio_volume: 40.0,
                encoder: "cpu".into(),
                layout: VideoLayout::Original,
                target_duration_sec: None,
                camera_zoom: default_camera_zoom(),
                camera_tracks: None,
                verified_highlights: None,
                report_outro: None,
                recognition_sources: Vec::new(),
            }
        };
        let plan = plan_for(clips, output.clone(), None);
        let status = fixture_status();
        let (_tx, rx) = watch::channel(false);
        render(plan, status.clone(), rx, None).await;
        let snapshot = status.lock().await;
        assert_eq!(snapshot.state, "complete", "{}", snapshot.error);
        verify_mp4_quality(&output.join("montage.mp4"), (320, 180, 30.0), 1.0, true).unwrap();
        let decoded = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(output.join("montage.mp4"))
            .args(["-vn", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
            .output()
            .unwrap();
        assert!(decoded.status.success());
        let samples = decoded
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|sample| f32::from_le_bytes(*sample))
            .collect::<Vec<_>>();
        let energy = |start: usize, end: usize| {
            samples[start..end]
                .iter()
                .map(|sample| f64::from(*sample).powi(2))
                .sum::<f64>()
                / (end - start) as f64
        };
        assert!(energy(4800, 19200) < 0.000001);
        assert!(energy(28800, 43200) > 0.001);
        drop(snapshot);
        for (name, source_path, audio, expected_audio, audio_source) in [
            ("single", &source, None, true, "original_recording"),
            ("silent", &silent, None, false, "none"),
            ("music", &source, Some(source.clone()), true, "music"),
        ] {
            let output = root.join(name);
            let plan = plan_for(
                vec![OriginalClip::from_analysis(source_path, 0, 14, 1.0).unwrap()],
                output.clone(),
                audio,
            );
            let status = fixture_status();
            let (_tx, rx) = watch::channel(false);
            render(plan, status.clone(), rx, None).await;
            let snapshot = status.lock().await;
            assert_eq!(snapshot.state, "complete", "{name}: {}", snapshot.error);
            verify_mp4_quality(
                &output.join("montage.mp4"),
                (320, 180, 30.0),
                0.5,
                expected_audio,
            )
            .unwrap();
            let receipt: Value =
                serde_json::from_slice(&fs::read(output.join("selection.json")).unwrap()).unwrap();
            assert_eq!(receipt["audio_source"], audio_source);
        }
        let source25 = root.join("original25.mp4");
        let generated = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&source)
            .args([
                "-vf", "fps=25", "-c:v", "libx264", "-threads", "1", "-c:a", "copy",
            ])
            .arg(&source25)
            .output()
            .unwrap();
        assert!(generated.status.success());
        for (name, second_source, fps, duration) in [
            ("native25", &source25, 25.0, 1.04),
            ("mixed25_30", &source, 30.0, 31.0 / 30.0),
        ] {
            let output = root.join(name);
            let plan = plan_for(
                vec![
                    OriginalClip::from_analysis(&source25, 0, 14, 0.0).unwrap(),
                    OriginalClip::from_analysis(second_source, 0, 14, 1.0).unwrap(),
                ],
                output.clone(),
                None,
            );
            let status = fixture_status();
            let (_tx, rx) = watch::channel(false);
            render(plan, status.clone(), rx, None).await;
            let snapshot = status.lock().await;
            assert_eq!(snapshot.state, "complete", "{}", snapshot.error);
            let decoded = std::process::Command::new("ffmpeg")
                .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
                .arg(output.join("montage.mp4"))
                .args(["-vn", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
                .output()
                .unwrap();
            assert!(decoded.status.success());
            let samples = decoded
                .stdout
                .as_chunks::<4>()
                .0
                .iter()
                .map(|sample| f32::from_le_bytes(*sample))
                .collect::<Vec<_>>();
            let transition_energy = samples[24240..24720]
                .iter()
                .map(|sample| f64::from(*sample).powi(2))
                .sum::<f64>()
                / 480.0;
            assert!(
                transition_energy < 0.000001,
                "audio precedes the second video clip: {transition_energy}"
            );
            verify_mp4_quality(&output.join("montage.mp4"), (320, 180, fps), duration, true)
                .unwrap();
            assert!(
                (probe(&output.join("montage.mp4")).unwrap().duration_sec - duration).abs() < 0.002
            );
            drop(snapshot);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn duration_fitting_keeps_follow_tracks_aligned_and_renders_portrait() {
        let root = std::env::temp_dir().join(format!("volley-follow-fit-{}", Uuid::new_v4()));
        let repository_root = root.join("original");
        let data_root = root.join("sandbox");
        let project_id = "abcdef012345";
        fs::create_dir_all(repository_root.join("project")).unwrap();
        fs::create_dir_all(data_root.join("projects").join(project_id)).unwrap();
        let source = repository_root.join("project/match.mp4");
        let generated = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000:duration=3",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            generated.status.success(),
            "{}",
            String::from_utf8_lossy(&generated.stderr)
        );
        storage::write_json_atomic(
            &data_root.join("projects/projects.json"),
            &json!({"schema":1,"projects":[{"id":project_id,"name":"Match","videos":["match.mp4"]}]}),
        ).unwrap();
        let state = AppState {
            repository_root,
            data_root,
            writes_enabled: true,
            montage: MontageManager::new(),
            preparation: preparation::PreparationManager::new(),
            preview_limit: tokio::sync::Semaphore::new(1),
            touch_limit: tokio::sync::Semaphore::new(1),
            continuity_limit: tokio::sync::Semaphore::new(1),
            reid_limit: tokio::sync::Semaphore::new(1),
            identity_limit: tokio::sync::Semaphore::new(1),
            statistics_limit: tokio::sync::Semaphore::new(1),
            marks_limit: tokio::sync::Semaphore::new(1),
            quick_reel: crate::quick_reel::QuickReelManager::new(),
            inference_limit: tokio::sync::Semaphore::new(1),
            full_inference: crate::inference_full::FullInferenceManager::new(),
        };
        let clips = (0..3)
            .map(|i| SelectedClip {
                video: "match.mp4".into(),
                start_frame: i * 30,
                end_frame: i * 30 + 29,
                analysis_offset_sec: None,
            })
            .collect();
        let tracks: Vec<Vec<CameraPoint>> = [0.2, 0.4, 0.6]
            .into_iter()
            .map(|x| {
                vec![
                    CameraPoint {
                        time_sec: 0.0,
                        x,
                        y: 0.5,
                    },
                    CameraPoint {
                        time_sec: 0.9,
                        x: x + 0.1,
                        y: 0.5,
                    },
                ]
            })
            .collect();
        let audio_root = state.data_root.join("uploads/music");
        fs::create_dir_all(&audio_root).unwrap();
        let audio_name = format!("track_{}.m4a", "a".repeat(32));
        let music = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&source)
            .args(["-vn", "-c:a", "copy"])
            .arg(audio_root.join(&audio_name))
            .output()
            .unwrap();
        assert!(music.status.success());
        let plan = prepare_request(
            &state,
            MontageRequest {
                project_id: project_id.into(),
                clips,
                materials: Vec::new(),
                preferred_rally_run_id: None,
                audio_file: Some(audio_name),
                audio_volume: 40.0,
                encoder: Some("cpu".into()),
                layout: VideoLayout::VerticalFollow,
                include_recognition_data: false,
                target_duration_sec: Some(1.5),
                camera_zoom: 1.0,
                camera_tracks: Some(tracks.clone()),
                report_outro: None,
                verified_highlights: None,
            },
        )
        .unwrap();
        assert_eq!(plan.clips.len(), 2);
        assert_eq!(plan.clips[1].end_frame, 44);
        assert_eq!(plan.camera_tracks.as_deref(), Some(&tracks[..2]));
        let output = plan.output_dir.clone();
        let status = fixture_status();
        let (_tx, rx) = watch::channel(false);
        render(plan, status.clone(), rx, None).await;
        let snapshot = status.lock().await;
        assert_eq!(snapshot.state, "complete", "{}", snapshot.error);
        verify_mp4_quality(&output.join("montage.mp4"), (102, 180, 30.0), 1.5, true).unwrap();
        let receipt: Value =
            serde_json::from_slice(&fs::read(output.join("selection.json")).unwrap()).unwrap();
        assert_eq!(receipt["layout"], "vertical_follow");
        assert_eq!(receipt["camera_tracking_sha_verified"], true);
        drop(snapshot);
        let long_tracks: Vec<Vec<CameraPoint>> = (0..5)
            .map(|clip| {
                (0..100)
                    .map(|i| CameraPoint {
                        time_sec: i as f64 * 0.03,
                        x: 0.15 + clip as f64 * 0.1 + i as f64 * 0.001,
                        y: 0.5,
                    })
                    .collect()
            })
            .collect();
        let long_plan = prepare_request(
            &state,
            MontageRequest {
                project_id: project_id.into(),
                clips: (0..5)
                    .map(|_| SelectedClip {
                        video: "match.mp4".into(),
                        start_frame: 0,
                        end_frame: 89,
                        analysis_offset_sec: None,
                    })
                    .collect(),
                materials: Vec::new(),
                preferred_rally_run_id: None,
                audio_file: None,
                audio_volume: 40.0,
                encoder: Some("cpu".into()),
                layout: VideoLayout::VerticalFollow,
                include_recognition_data: false,
                target_duration_sec: Some(10.5),
                camera_zoom: 1.0,
                camera_tracks: Some(long_tracks.clone()),
                report_outro: None,
                verified_highlights: None,
            },
        )
        .unwrap();
        assert_eq!(long_plan.camera_tracks.as_deref(), Some(&long_tracks[..4]));
        let long_output = long_plan.output_dir.clone();
        let long_status = fixture_status();
        let (_tx, rx) = watch::channel(false);
        render(long_plan, long_status.clone(), rx, None).await;
        let snapshot = long_status.lock().await;
        assert_eq!(snapshot.state, "complete", "{}", snapshot.error);
        verify_mp4_quality(
            &long_output.join("montage.mp4"),
            (102, 180, 30.0),
            10.5,
            true,
        )
        .unwrap();
        drop(snapshot);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn cancelled_player_montage_deletes_own_output_only() {
        let root =
            std::env::temp_dir().join(format!("volley-cancel-montage-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let original = root.join("keep-original.mp4");
        fs::write(&original, b"do-not-touch-original").unwrap();
        let output = root.join("isolated-job-output");
        let plan = Planned {
            project_id: "abcdef012345".into(),
            job_id: "montage_test".into(),
            original_sources: HashMap::new(),
            materials: Vec::new(),
            preferred_rally_run_id: None,
            clips: vec![OriginalClip {
                source: original.clone(),
                start_frame: 0,
                end_frame: 60,
                analysis_offset_sec: 0.0,
                native_fps: 30.0,
                native_rate: "30/1".into(),
                native_width: 640,
                native_height: 360,
            }],
            output_dir: output.clone(),
            audio: None,
            audio_volume: 40.0,
            encoder: "cpu".into(),
            layout: VideoLayout::Original,
            target_duration_sec: None,
            camera_zoom: default_camera_zoom(),
            camera_tracks: None,
            verified_highlights: Some(json!({"trusted":true})),
            report_outro: None,
            recognition_sources: Vec::new(),
        };
        let status = fixture_status();
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        render(plan, status.clone(), rx, None).await;
        let snapshot = status.lock().await;
        assert_eq!(snapshot.state, "cancelled");
        assert!(snapshot.output.is_none());
        assert!(
            !output.exists(),
            "Cancelled montage must not publish an MP4 or partial receipt"
        );
        assert_eq!(fs::read(&original).unwrap(), b"do-not-touch-original");
        drop(snapshot);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn material_binding_preserves_frozen_receipt_json_contract() {
        let binding = MaterialBinding {
            project_id: "abcdef012345".into(),
            rally_run_id: "a".repeat(32),
            revision: "b".repeat(64),
            video: "match.mp4".into(),
            original_source: json!({"sha256":"c".repeat(64),"bytes":123}),
            intervals: vec![(30, 60), (90, 120)],
        };
        assert_eq!(
            serde_json::to_value(binding).unwrap(),
            json!({
                "project_id":"abcdef012345","rally_run_id":"a".repeat(32),
                "revision":"b".repeat(64),"video":"match.mp4",
                "original_source":{"sha256":"c".repeat(64),"bytes":123},
                "intervals":[[30,60],[90,120]]
            })
        );
    }

    #[test]
    fn montage_layout_defaults_to_original_and_rejects_stretch() {
        let input = json!({
            "project_id":"abcdef012345","clips":[{
                "video":"match.mp4","start_frame":30,"end_frame":90
            }]
        });
        let ordinary: MontageRequest = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(ordinary.layout, VideoLayout::Original);
        let mut portrait = input.clone();
        portrait["layout"] = json!("vertical");
        let vertical: MontageRequest = serde_json::from_value(portrait.clone()).unwrap();
        assert_eq!(vertical.layout, VideoLayout::Vertical);
        portrait["layout"] = json!("stretch");
        assert!(serde_json::from_value::<MontageRequest>(portrait).is_err());
    }
    #[test]
    fn direct_user_montage_payload_cannot_forge_verified_attack_receipt() {
        let data = json!({
            "project_id":"abcdef012345","clips":[],
            "verified_highlights":{"human_review_only":true,"verified_attack_count":777},
        });
        // deny_unknown_fields may reject skipped fields outright.
        if let Ok(request) = serde_json::from_value::<MontageRequest>(data) {
            assert!(request.verified_highlights.is_none());
        }
    }

    #[tokio::test]
    async fn active_ffmpeg_is_killed_after_cancellation() {
        if !std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|r| r.status.success())
        {
            eprintln!("SKIP FFmpeg cancellation: executable unavailable");
            return;
        }
        let root =
            std::env::temp_dir().join(format!("volley-ffmpeg-kill-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let output = root.join("incomplete.mp4");
        let args = vec![
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-re",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30",
            "-t",
            "60",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain([output.to_string_lossy().into_owned()])
        .collect::<Vec<_>>();
        let (tx, mut rx) = watch::channel(false);
        let status = fixture_status();
        let task = tokio::spawn(async move {
            run_ffmpeg(args, 60.0, &status, 0, "FFmpeg cancel fixture", &mut rx).await
        });
        tokio::time::sleep(Duration::from_millis(450)).await;
        tx.send(true).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(8), task)
            .await
            .expect("Cancelled FFmpeg did not exit in bounded time")
            .expect("FFmpeg worker panic");
        assert_eq!(result.unwrap_err(), "cancelled");
        fs::remove_dir_all(root).unwrap();
    }
    #[tokio::test]
    async fn auto_encoder_attempts_gpu_even_for_subsecond_clips() {
        let seen = std::sync::Mutex::new(Vec::new());
        let status = fixture_status();
        let (_tx, mut rx) = watch::channel(false);
        encode_with_fallback(
            |gpu| {
                seen.lock().unwrap().push(gpu);
                vec![
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=s=64x64:r=30:d=0.1",
                    "-f",
                    "null",
                    "-",
                ]
                .into_iter()
                .map(String::from)
                .collect()
            },
            0.1,
            "auto",
            &status,
            0,
            "test",
            &mut rx,
        )
        .await
        .unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![true]);
    }
}
