//! Complete Studio analysis: one fresh pair of GPU runs followed by native CPU stages.
//! The profile and immutable output IDs are retained for each launch. No fake results.
use crate::{
    cpu_rallies, cpu_retrack, cpu_touches, inference_full, inference_fusion, preparation,
    project_guard, projects,
    storage::{self, ApiError, ApiResult},
    AppState,
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use inference_full::stage_queue::{acquire_gpu, video_turns, VideoTurn};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use uuid::Uuid;
use volley_core::{
    rally_reconstruction::RallySettings,
    touch_pipeline::{TouchAlgorithm, TouchSettings},
    tracker::TrackingOptions,
};
use volley_inference::person::DetectorVariant;
#[cfg(test)]
use volley_inference::ModelKind;

mod logging;
mod status;
pub use logging::log;
#[cfg(test)]
use logging::LogQuery;
use logging::*;
mod history;
pub(crate) use history::project_launches;
use history::*;
pub use history::{clear_history, history};
mod progress;
use progress::*;
mod primary_scope;
pub(crate) use primary_scope::load_primary_rally_scope;
use primary_scope::*;
mod lineage;
pub(crate) use lineage::unfinished_pipeline_videos;
use lineage::*;
mod execution;
pub(crate) mod forecast;
use execution::*;
mod queue;
use queue::*;
pub use queue::{start, start_project};
use status::pipeline_frames_processed;
pub(crate) use status::read_queue_rows;
pub use status::status;
#[cfg(test)]
use status::{
    progress_remaining, queue_focus, queue_progress, queue_reid_remaining, stage_aware_remaining,
    status_snapshot,
};

const SCHEMA: &str = "volley-studio-pipeline/1";
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct GpuProfile {
    person_detector: DetectorVariant,
    parallel_rally_poses: bool,
    stride: usize,
    gpu_memory_limit_mb: u64,
    cpu_threads: usize,
    /// Run independent RTMPose GPU pose evidence for this fusion.
    pose_enabled: bool,
    /// RTMPose reads selected still frames or every video frame.
    #[serde(default)]
    pose_mode: crate::pose_inference::PoseInputMode,
    /// Shared sampling interval for person detection and RTMPose at 30 FPS.
    /// The historical API name pose_stride is retained for saved profiles.
    pose_stride: usize,
    touch_pose_stride: u64,
    background_pose_stride: u64,
    #[serde(default)]
    primary_rallies: inference_full::PrimaryRallySettings,
}
const fn default_interpolation_enabled() -> bool {
    true
}
impl Default for GpuProfile {
    fn default() -> Self {
        Self {
            person_detector: DetectorVariant::default(),
            parallel_rally_poses: true,
            stride: 9,
            gpu_memory_limit_mb: 0,
            cpu_threads: 0,
            pose_enabled: true,
            pose_mode: crate::pose_inference::PoseInputMode::Photo,
            pose_stride: volley_inference::person::PERSON_SAMPLE_PERIOD_FRAMES,
            touch_pose_stride: cpu_retrack::PoseSampling::default().touch_stride,
            background_pose_stride: cpu_retrack::PoseSampling::default().background_stride,
            primary_rallies: inference_full::PrimaryRallySettings::default(),
        }
    }
}
impl GpuProfile {
    fn pose_sampling(&self) -> cpu_retrack::PoseSampling {
        cpu_retrack::PoseSampling {
            touch_stride: 1,
            background_stride: self.background_pose_stride,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PostProfile {
    #[serde(default = "default_interpolation_enabled")]
    interpolate_players: bool,
    #[serde(default = "default_interpolation_enabled")]
    interpolate_pose: bool,
    tracking: TrackingOptions,
    #[serde(default)]
    ball_stabilizer: volley_core::ball_interpolation::BallStabilizerSettings,
    touches: TouchSettings,
    rallies: RallySettings,
    #[serde(default = "default_pose_classification")]
    pose_classification: bool,
    #[serde(default = "default_auto_assign_threshold_percent")]
    auto_assign_threshold_percent: u8,
    #[serde(default)]
    reid_device: volley_inference::reid_openvino::ReidDevice,
    reid_buffer_mib: u32,
}
fn default_pose_classification() -> bool {
    true
}
fn default_auto_assign_threshold_percent() -> u8 {
    65
}
impl Default for PostProfile {
    fn default() -> Self {
        Self {
            interpolate_players: true,
            interpolate_pose: true,
            tracking: TrackingOptions::default(),
            ball_stabilizer: volley_core::ball_interpolation::BallStabilizerSettings::default(),
            touches: TouchSettings {
                algorithm: TouchAlgorithm::PoseMotion,
                require_pose: true,
                ..TouchSettings::default()
            },
            rallies: RallySettings {
                min_touch_candidates: inference_full::PrimaryRallySettings::default()
                    .min_touch_candidates,
                ..Default::default()
            },
            pose_classification: true,
            auto_assign_threshold_percent: default_auto_assign_threshold_percent(),
            reid_device: Default::default(),
            reid_buffer_mib: crate::native_player_tracks::DEFAULT_REID_BUFFER_MIB,
        }
    }
}
#[cfg(any(unix, windows))]
pub(crate) fn run_quick_primary_rallies(
    app: &AppState,
    project_id: &str,
    video: &str,
    original: &Path,
    duration: f64,
    cancelled: &AtomicBool,
    report: impl FnMut(
        f64,
        u64,
        u64,
        Option<inference_full::JointProgressData<'_>>,
    ) -> Result<(), String>,
) -> Result<inference_full::QuickRallyAnalysis, String> {
    let gpu = GpuProfile::default();
    let post = PostProfile::default();
    if !execution::shared_primary_requested(
        std::env::var("VOLLEY_SHARED_PRIMARY").ok().as_deref(),
        gpu.stride,
        gpu.pose_enabled,
        gpu.pose_mode,
    ) {
        return Err("Quick Reel requires the standard shared GPU pipeline".into());
    }
    inference_full::run_joint_rallies(
        app,
        project_id,
        video,
        original,
        duration,
        gpu.pose_stride,
        gpu.person_detector,
        gpu.gpu_memory_limit_mb,
        gpu.cpu_threads,
        gpu.primary_rallies,
        post.ball_stabilizer,
        gpu.pose_enabled,
        cancelled,
        report,
    )
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum PipelineMode {
    #[default]
    Full,
    Gpu,
    Post,
}
impl PipelineMode {
    /// CPU-only runs are allowed to consume saved GPU evidence, never to start a model.
    const fn allows_gpu_execution(self) -> bool {
        matches!(self, Self::Full | Self::Gpu)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Full => "Полный анализ",
            Self::Gpu => "Первичный GPU-анализ",
            Self::Post => "CPU-постобработка",
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(try_from = "StartRequestWire")]
pub struct StartRequest {
    project_id: String,
    video: String,
    #[serde(default)]
    gpu: GpuProfile,
    #[serde(default)]
    post: PostProfile,
    #[serde(default)]
    mode: PipelineMode,
    #[serde(default)]
    source_analysis_id: Option<String>,
    #[serde(default)]
    source_launch_id: Option<String>,
    #[serde(default)]
    baseline: Option<AnalysisBaseline>,
    #[serde(default)]
    client_request_id: Option<String>,
    #[serde(default)]
    analysis_range: Option<volley_media::raw_decoder::AnalysisRange>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    video_profiles: BTreeMap<String, VideoAnalysisProfile>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AnalysisBaseline {
    Launch(String),
    Run(String),
    Fusion(String),
    Gpu(String),
    Fresh,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRequestWire {
    project_id: String,
    video: String,
    #[serde(default = "empty_profile")]
    gpu: Value,
    #[serde(default = "empty_profile")]
    post: Value,
    #[serde(default)]
    mode: PipelineMode,
    #[serde(default)]
    source_analysis_id: Option<String>,
    #[serde(default)]
    source_launch_id: Option<String>,
    #[serde(default)]
    baseline: Option<AnalysisBaseline>,
    #[serde(default)]
    client_request_id: Option<String>,
    #[serde(default)]
    video_profiles: BTreeMap<String, VideoProfileWire>,
}

#[derive(Clone, Debug, Serialize)]
struct VideoAnalysisProfile {
    gpu: GpuProfile,
    post: PostProfile,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VideoProfileWire {
    #[serde(default = "empty_profile")]
    gpu: Value,
    #[serde(default = "empty_profile")]
    post: Value,
}

fn decode_start_profile(gpu: Value, post: Value) -> Result<VideoAnalysisProfile, String> {
    let (mut gpu, mut post) = decode_profiles(gpu, post)?;
    gpu.primary_rallies.min_touch_candidates = post.rallies.min_touch_candidates;
    gpu.primary_rallies.max_without_touch_frames = post.rallies.max_without_touch_frames;
    gpu.primary_rallies.validate()?;
    post.ball_stabilizer.validate().map_err(str::to_owned)?;
    if !(1..=99).contains(&post.auto_assign_threshold_percent) {
        return Err("Порог сходства для автопривязки должен быть от 1 до 99%".into());
    }
    post.touches.algorithm = TouchAlgorithm::BallTrajectory;
    post.touches.require_pose = false;
    Ok(VideoAnalysisProfile { gpu, post })
}

impl StartRequest {
    fn scoped_to_video(&self, video: &str) -> Self {
        let mut scoped = self.clone();
        scoped.video = video.to_owned();
        if let Some(profile) = self.video_profiles.get(video) {
            scoped.gpu = profile.gpu.clone();
            scoped.post = profile.post.clone();
        }
        scoped.video_profiles.clear();
        scoped
    }

    fn queue_profiles_digest(&self) -> Option<String> {
        (!self.video_profiles.is_empty()).then(|| {
            format!(
                "{:x}",
                Sha256::digest(json!(self.video_profiles).to_string().as_bytes())
            )
        })
    }
}

fn validate_queue_profiles(
    request: &StartRequest,
    videos: &[String],
    all_videos: bool,
) -> Result<(), ApiError> {
    if request.video_profiles.is_empty() {
        return Ok(());
    }
    if !all_videos
        || request.video_profiles.len() != videos.len()
        || videos
            .iter()
            .any(|video| !request.video_profiles.contains_key(video))
    {
        return Err(storage::bad_request(
            "Укажите отдельный профиль каждого видео проекта",
        ));
    }
    let primary = request
        .video_profiles
        .get(&request.video)
        .ok_or_else(|| storage::bad_request("Нет профиля выбранного видео"))?;
    if json!(primary.gpu) != json!(request.gpu) || json!(primary.post) != json!(request.post) {
        return Err(storage::bad_request(
            "Профиль выбранного видео не совпадает с профилем запроса",
        ));
    }
    for video in videos {
        let scoped = request.scoped_to_video(video);
        validate_start_profile(&scoped)?;
    }
    Ok(())
}

fn empty_profile() -> Value {
    json!({})
}

fn decode_profiles(mut gpu: Value, mut post: Value) -> Result<(GpuProfile, PostProfile), String> {
    let gpu_fields = gpu.as_object_mut().ok_or("GPU profile must be an object")?;
    let post_fields = post
        .as_object_mut()
        .ok_or("CPU profile must be an object")?;
    for key in ["interpolate_players", "interpolate_pose"] {
        if let Some(value) = gpu_fields.remove(key) {
            if !value.is_boolean() {
                return Err(format!("Invalid legacy interpolation flag: {key}"));
            }
            post_fields.entry(key).or_insert(value);
        }
    }
    let post: PostProfile = serde_json::from_value(post).map_err(|e| e.to_string())?;
    if post.reid_buffer_mib > crate::native_player_tracks::MAX_REID_BUFFER_MIB {
        return Err("ReID crop buffer must be between 0 and 4096 MiB".into());
    }
    Ok((
        serde_json::from_value(gpu).map_err(|e| e.to_string())?,
        post,
    ))
}

impl TryFrom<StartRequestWire> for StartRequest {
    type Error = String;

    fn try_from(wire: StartRequestWire) -> Result<Self, Self::Error> {
        let VideoAnalysisProfile { gpu, post } = decode_start_profile(wire.gpu, wire.post)?;
        if wire.video_profiles.len() > 100 {
            return Err("Очередь проекта ограничена 100 видео".into());
        }
        let video_profiles = wire
            .video_profiles
            .into_iter()
            .map(|(video, profile)| {
                decode_start_profile(profile.gpu, profile.post).map(|profile| (video, profile))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        Ok(Self {
            project_id: wire.project_id,
            video: wire.video,
            gpu,
            post,
            mode: wire.mode,
            source_analysis_id: wire.source_analysis_id,
            source_launch_id: wire.source_launch_id,
            baseline: wire.baseline,
            client_request_id: wire.client_request_id,
            analysis_range: None,
            video_profiles,
        })
    }
}

#[derive(Clone, Deserialize)]
pub struct StatusQuery {
    project_id: String,
    id: Option<String>,
    queue_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRequest {
    project_id: String,
    id: String,
}
struct Running {
    project_id: String,
    id: String,
    cancel: Arc<AtomicBool>,
    queue_runs: Vec<String>,
}
impl Running {
    fn contains_run(&self, project_id: &str, id: &str) -> bool {
        self.project_id == project_id
            && (self.id == id || self.queue_runs.iter().any(|run| run == id))
    }
}
fn manager() -> &'static Mutex<Option<Running>> {
    static MANAGER: OnceLock<Mutex<Option<Running>>> = OnceLock::new();
    MANAGER.get_or_init(|| Mutex::new(None))
}

pub(crate) async fn admission_guard() -> tokio::sync::MutexGuard<'static, ()> {
    static ADMISSION: OnceLock<Mutex<()>> = OnceLock::new();
    ADMISSION.get_or_init(|| Mutex::new(())).lock().await
}
pub(crate) async fn cancel_for_shutdown() {
    if let Some(job) = manager().lock().await.as_ref() {
        job.cancel.store(true, Ordering::Release);
    }
}

pub(crate) async fn has_active() -> bool {
    manager().lock().await.is_some()
}

pub(crate) async fn has_active_for_project(project_id: &str) -> bool {
    manager()
        .lock()
        .await
        .as_ref()
        .is_some_and(|job| job.project_id == project_id)
}

/// Protect only artifacts used by the running studio pipeline; unrelated saved
/// analyses can be renamed or deleted without interrupting GPU/CPU processing.
fn status_uses_analysis(status: &Value, video: &str, artifact_id: &str) -> bool {
    if status["video"] != video {
        return false;
    }
    status["primary_tracking"]["replay_id"].as_str() == Some(artifact_id)
        || ["source_analysis_id", "analysis_id", "reused_from_id"]
            .iter()
            .any(|key| status[*key].as_str() == Some(artifact_id))
        || ["gpu_jobs", "cpu_runs"]
            .iter()
            .filter_map(|key| status[*key].as_object())
            .flat_map(|values| values.values())
            .any(|value| value.as_str() == Some(artifact_id))
}

pub(crate) async fn uses_analysis(
    state: &AppState,
    project_id: &str,
    video: &str,
    artifact_id: &str,
) -> Result<bool, ApiError> {
    let running_ids = {
        let slot = manager().lock().await;
        slot.as_ref()
            .filter(|job| job.project_id == project_id)
            .map(|job| {
                if job.queue_runs.is_empty() {
                    vec![job.id.clone()]
                } else {
                    job.queue_runs.clone()
                }
            })
    };
    let Some(running_ids) = running_ids else {
        return Ok(false);
    };
    let root = folder(state, project_id, false)?;
    let ids = running_ids.clone();
    let video = video.to_owned();
    let artifact = artifact_id.to_owned();
    let used = tokio::task::spawn_blocking(move || {
        for id in ids {
            let status = read(&status_path(&root, &id)?)?;
            if status_uses_analysis(&status, &video, &artifact) {
                return Ok::<_, ApiError>(true);
            }
        }
        Ok(false)
    })
    .await
    .map_err(|e| storage::internal(format!("Read active pipeline worker: {e}")))??;
    let slot = manager().lock().await;
    if !slot.as_ref().is_some_and(|job| {
        job.project_id == project_id
            && (job.queue_runs == running_ids
                || (job.queue_runs.is_empty() && running_ids == [job.id.clone()]))
    }) {
        return Ok(true);
    }
    Ok(used)
}

fn reason(error: ApiError) -> String {
    error.1 .0["error"]
        .as_str()
        .unwrap_or("Ошибка нативной обработки")
        .to_owned()
}
pub(crate) use volley_core::contracts::job_id as valid_id;
fn folder(state: &AppState, project_id: &str, create: bool) -> Result<PathBuf, ApiError> {
    storage::project_id(project_id)?;
    projects::existing_project(state, project_id)?;
    let project = projects::project_root(state).join(project_id);
    storage::safe_folder(&project).map_err(storage::bad_request)?;
    let root = project.join("native_studio_pipelines");
    match fs::symlink_metadata(&root) {
        Ok(info) => {
            if info.file_type().is_symlink() || !info.is_dir() {
                return Err(storage::bad_request("Каталог запусков небезопасен"));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
            fs::create_dir(&root)
                .map_err(|e| storage::internal(format!("Создание каталога запусков: {e}")))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(storage::internal(format!(
                "Проверка каталога запусков: {error}"
            )))
        }
    }
    Ok(root)
}
fn save(path: &Path, status: &Value) -> Result<(), String> {
    storage::write_json_atomic(path, status).map_err(|e| format!("Сохранение статуса: {e:?}"))
}
fn set_rally_touch_count(status: &mut Value, count: u64) {
    status["touch_detector_count"] = json!(count);
    status["touch_detector_count_basis"] = json!(cpu_touches::RALLY_TOUCH_COUNT_BASIS);
}

fn normalize_rally_touch_count(status: &mut Value) {
    if status["schema"] != SCHEMA
        && status["gpu_rally_mask"]["schema"] != "volley-primary-rally-mask/1"
    {
        return;
    }
    if let Some(count) = cpu_touches::saved_rally_touch_count(&status["gpu_rally_mask"]) {
        set_rally_touch_count(status, count);
    } else if status["gpu_rally_mask"]["gameplay_contact_filter_applied"] == true
        || status["touch_detector_count_basis"] != cpu_touches::RALLY_TOUCH_COUNT_BASIS
    {
        if !status["touch_detector_count"].is_null() {
            status["touch_detector_count"] = Value::Null;
        }
        if !status["touch_detector_count_basis"].is_null() {
            status["touch_detector_count_basis"] = Value::Null;
        }
    }
}

fn copy_rally_touch_count(status: &mut Value, source: &Value) {
    status["touch_detector_count"] = source["touch_detector_count"].clone();
    status["touch_detector_count_basis"] = source["touch_detector_count_basis"].clone();
}

fn cached_stage_results(source: &Value, full: bool) -> Value {
    let mut results = json!({});
    let allowed = |id: &str| {
        matches!(
            id,
            "ball"
                | "ball_stabilizer"
                | "rallies"
                | "serve_detector"
                | "net_detector"
                | "sand_detector"
                | "under_net_detector"
                | "ball_hold_detector"
                | "touch_detector"
                | "players"
        ) || (full
            && matches!(
                id,
                "boxes" | "pose" | "tracking" | "touches" | "rally_score" | "publish" | "identity"
            ))
    };
    if let Some(inherited) = source["cached_stage_results"].as_object() {
        for (id, entry) in inherited {
            if allowed(id) {
                results[id.as_str()] = entry.clone();
            }
        }
    }
    if let Some(stages) = source["stages"].as_array() {
        for entry in stages {
            if let Some(id) = entry["id"].as_str().filter(|id| allowed(id)) {
                if entry["finished_ms"].is_u64() {
                    results[id] = entry.clone();
                }
            }
        }
    }
    if full {
        for id in ["boxes", "pose"] {
            let block = &source["rally_stage_progress"][id];
            if block["state"] == "complete" {
                results[id] = block.clone();
            }
        }
    }
    results
}

#[test]
fn cache_stage_results_preserve_metrics_without_cpu_results_for_gpu_reuse() {
    let source = json!({
        "stages":[
            {"id":"ball","finished_ms":100,"frames_processed":120,"frames_total":120},
            {"id":"players","finished_ms":200,"frames_processed":50,"frames_total":50},
            {"id":"boxes","finished_ms":250},
            {"id":"tracking","finished_ms":300,"frames_processed":80,"frames_total":80},
            {"id":"identity","started_ms":400}
        ],
        "rally_stage_progress":{"pose":{"state":"complete","sampled_frames":20,"rallies_total":3,"rallies_completed":3}},
        "cached_stage_results":{"rallies":{"finished_ms":50}}
    });
    let gpu = cached_stage_results(&source, false);
    assert_eq!(gpu["ball"]["frames_processed"], 120);
    assert!(gpu["pose"].is_null());
    assert!(gpu["boxes"].is_null());
    assert_eq!(gpu["rallies"]["finished_ms"], 50);
    assert!(gpu["tracking"].is_null());
    let full = cached_stage_results(&source, true);
    assert_eq!(full["tracking"]["frames_total"], 80);
    assert_eq!(full["pose"]["sampled_frames"], 20);
    assert_eq!(full["boxes"]["finished_ms"], 250);
    assert!(full["identity"].is_null());
}

fn read(path: &Path) -> Result<Value, ApiError> {
    let meta =
        fs::symlink_metadata(path).map_err(|_| storage::not_found("Статус анализа не найден"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(storage::bad_request("Файл статуса анализа повреждён"));
    }
    let mut status =
        storage::read_json(path)?.ok_or_else(|| storage::not_found("Пустой статус анализа"))?;
    normalize_rally_touch_count(&mut status);
    if status["servers_assigned"].is_null() {
        if let Some((assigned, total)) = saved_servers(path, &status) {
            status["servers_assigned"] = json!(assigned);
            status["serves_total"] = json!(total);
        }
    }
    if status["gpu_reused"] == true && status["cached_stage_results"].is_null() {
        let mut results = json!({});
        let mut previous = status["reused_from_id"].clone();
        let Some(root) = path.parent().and_then(Path::parent) else {
            return Ok(status);
        };
        for _ in 0..32 {
            let Some(id) = previous.as_str() else { break };
            let Ok(file) = status_path(root, id) else {
                break;
            };
            if !fs::symlink_metadata(&file)
                .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink())
            {
                break;
            }
            let Ok(Some(source)): Result<Option<Value>, _> = storage::read_json(&file) else {
                break;
            };
            if source["id"] != id
                || source["project_id"] != status["project_id"]
                || source["analysis_id"] != status["analysis_id"]
                || source["source_identity"] != status["source_identity"]
            {
                break;
            }
            let full = status["result_reused"] == true && source["cpu_runs"] == status["cpu_runs"];
            if let Some(entries) = cached_stage_results(&source, full).as_object() {
                for (id, entry) in entries {
                    if results[id.as_str()].is_null() {
                        results[id.as_str()] = entry.clone();
                    }
                }
            }
            previous = source["reused_from_id"].clone();
        }
        status["cached_stage_results"] = results;
    }
    Ok(status)
}
fn status_path(root: &Path, id: &str) -> Result<PathBuf, ApiError> {
    if !valid_id(id) {
        return Err(storage::bad_request("Неверный идентификатор запуска"));
    }
    let run = root.join(id);
    storage::safe_folder(&run).map_err(storage::bad_request)?;
    Ok(run.join("status.json"))
}
fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

pub async fn cancel(
    State(_state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<CancelRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    storage::project_id(&request.project_id)?;
    if !valid_id(&request.id) {
        return Err(storage::bad_request("Неверный ID анализа"));
    }
    let slot = manager().lock().await;
    let running = slot
        .as_ref()
        .filter(|entry| entry.contains_run(&request.project_id, &request.id))
        .ok_or_else(|| storage::not_found("Нет активного запуска для отмены"))?;
    let active_id = running.id.clone();
    running.cancel.store(true, Ordering::Release);
    drop(slot);
    // Promptly signal the active GPU job; never wait for the pipeline's next
    // poll cycle before forwarding a user cancellation.
    let path = folder(&_state, &request.project_id, false)?
        .join(&active_id)
        .join("status.json");
    let gpu_job_id = read(&path).ok().and_then(|snapshot| {
        snapshot["current_gpu_job_id"]
            .as_str()
            .filter(|id| valid_id(id))
            .map(str::to_owned)
    });
    let mut gpu_notified = false;
    if let Some(job_id) = gpu_job_id {
        let payload = json!({"project_id":request.project_id,"job_id":job_id});
        if let Ok(config) = serde_json::from_value::<inference_full::CancelRequest>(payload) {
            gpu_notified =
                inference_full::cancel(State(_state.clone()), HeaderMap::new(), Json(config))
                    .await
                    .is_ok();
        }
    }
    // The acknowledgement and UI must not depend on journal writes.
    let _ = log_event(&path, "Анализ", "warn", "Получен запрос на отмену");
    Ok(Json(json!({"id":request.id,"cancel_requested":true,
        "gpu_cancel_forwarded":gpu_notified})))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod branching_tests;

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit isolated project benchmark with native CUDA models"]
async fn isolated_project_rally_pipeline_benchmark() {
    let data_root = PathBuf::from(std::env::var("VOLLEY_BENCH_DATA").unwrap());
    let repository_root = PathBuf::from(std::env::var("VOLLEY_BENCH_REPO").unwrap());
    let request: StartRequest =
        serde_json::from_slice(&fs::read(data_root.join("benchmark_request.json")).unwrap())
            .unwrap();
    let project_id = request.project_id.clone();
    let post_only = request.mode == PipelineMode::Post;
    let state = Arc::new(AppState {
        repository_root,
        data_root: data_root.clone(),
        writes_enabled: true,
        analysis_write_lease: None,
        montage: std::sync::Arc::new(crate::montage::MontageManager::new()),
        preparation: std::sync::Arc::new(crate::preparation::PreparationManager::new()),
        preview_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        touch_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        continuity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        reid_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        identity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        statistics_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        marks_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        quick_reel: std::sync::Arc::new(crate::quick_reel::QuickReelManager::new()),
        inference_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        full_inference: std::sync::Arc::new(crate::inference_full::FullInferenceManager::new()),
    });
    let started = std::time::Instant::now();
    let Json(queued) = start(State(state), HeaderMap::new(), Json(request))
        .await
        .unwrap();
    let path = data_root
        .join("projects")
        .join(&project_id)
        .join("native_studio_pipelines")
        .join(queued["id"].as_str().unwrap())
        .join("status.json");
    let mut last = Value::Null;
    let outcome = loop {
        let status = read(&path).unwrap();
        if status["stage"] != last {
            eprintln!(
                "BENCH_STAGE {:.3}s {}",
                started.elapsed().as_secs_f64(),
                status["stage"]
            );
            last = status["stage"].clone();
        }
        if matches!(
            status["status"].as_str(),
            Some("complete" | "failed" | "cancelled")
        ) {
            break status;
        }
        assert!(
            started.elapsed().as_secs() < 300,
            "Benchmark exceeded 300 seconds"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    eprintln!(
        "BENCH_RESULT {}",
        json!({
            "wall_seconds": started.elapsed().as_secs_f64(),
            "status":outcome["status"], "error":outcome["error"], "path":path,
            "early_pose_groups":outcome["early_pose_groups"],
            "player_tracking_stats":outcome["player_tracking_stats"],
            "cpu_runs":outcome["cpu_runs"], "gpu_jobs":outcome["gpu_jobs"],
            "stages":outcome["stages"], "automatic_identity_complete":outcome["automatic_identity_complete"],
            "identity_count":outcome["automatic_identity"]["automatic_count"],
            "identity_error":outcome["automatic_identity_error"], "zero_copy":outcome["zero_copy_active"],
            "gpu_reused":outcome["gpu_reused"], "result_reused":outcome["result_reused"]
        })
    );
    assert_eq!(outcome["status"], "complete", "{outcome}");
    assert_eq!(outcome["gpu_reused"], post_only);
    assert_ne!(outcome["result_reused"], true);
}
pub(crate) mod stage_files;
