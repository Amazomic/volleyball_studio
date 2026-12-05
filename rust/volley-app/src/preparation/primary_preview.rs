use crate::{
    playback, projects,
    storage::{self, ApiError},
    AppState,
};
use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, HeaderMap, HeaderValue, Response},
    response::IntoResponse,
    Json,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
};
use volley_media::preparation::primary_preview::{scope_root, PrimaryPreviewPlan};

struct PreviewTask {
    project: String,
    video: String,
    cancel: AtomicBool,
    progress: Mutex<(String, Option<f64>)>,
}

static ENCODING: OnceLock<Mutex<HashMap<PathBuf, Arc<PreviewTask>>>> = OnceLock::new();

pub async fn tasks(State(state): State<Arc<AppState>>) -> Json<Value> {
    let mut tasks = Vec::new();
    if let Ok(active) = active_previews().lock() {
        for (_, task) in active.iter().filter(|(key, _)| belongs_to(&state, key)) {
            if let Ok(progress) = task.progress.lock() {
                tasks.push(json!({"project_id":task.project,"video":task.video,
                    "stage":progress.0,"progress":progress.1}));
            }
        }
    }
    tasks.sort_by_key(|task| {
        (
            task["project_id"].as_str().unwrap_or("").to_owned(),
            task["video"].as_str().unwrap_or("").to_owned(),
        )
    });
    Json(json!({"schema":"volley-primary-preview-tasks/1","tasks":tasks}))
}

fn active_previews() -> &'static Mutex<HashMap<PathBuf, Arc<PreviewTask>>> {
    ENCODING.get_or_init(|| Mutex::new(HashMap::new()))
}

fn belongs_to(state: &AppState, key: &Path) -> bool {
    key.parent() == Some(state.data_root.join("primary-playback-v1").as_path())
}

pub(crate) fn has_active(state: &AppState) -> bool {
    active_previews()
        .lock()
        .map_or(true, |guard| guard.keys().any(|key| belongs_to(state, key)))
}

pub(crate) fn cancel_for_shutdown(state: &AppState) {
    if let Ok(active) = active_previews().lock() {
        for (_, cancel) in active.iter().filter(|(key, _)| belongs_to(state, key)) {
            cancel.cancel.store(true, Ordering::Release);
        }
    }
}

struct ActivePreview(PathBuf);

impl Drop for ActivePreview {
    fn drop(&mut self) {
        if let Ok(mut active) = active_previews().lock() {
            active.remove(&self.0);
        }
    }
}

pub(crate) fn has_active_for_project(state: &AppState, project: &str) -> bool {
    active_previews().lock().map_or(true, |active| {
        active
            .iter()
            .any(|(key, task)| task.project == project && belongs_to(state, key))
    })
}

pub(crate) fn enqueue_project(state: Arc<AppState>, project: &Value) {
    let Some(id) = project["id"].as_str() else {
        return;
    };
    let Some(videos) = project["videos"].as_array() else {
        return;
    };
    if let Ok(active) = active_previews().lock() {
        for (key, task) in active.iter() {
            if task.project == id
                && belongs_to(&state, key)
                && !videos
                    .iter()
                    .any(|video| video.as_str() == Some(&task.video))
            {
                task.cancel.store(true, Ordering::Release);
            }
        }
    }
    for video in videos.iter().filter_map(Value::as_str) {
        enqueue(state.clone(), id.to_owned(), video.to_owned(), None);
    }
}

pub(crate) fn enqueue(
    state: Arc<AppState>,
    project: String,
    video: String,
    expected_source: Option<Value>,
) {
    if !state.writes_enabled {
        return;
    }
    let key = scope_root(&state.data_root, &project, &video);
    let Ok(mut running) = active_previews().lock() else {
        eprintln!("Primary preview queue unavailable: lock poisoned");
        return;
    };
    if running.contains_key(&key) {
        return;
    }
    let task = Arc::new(PreviewTask {
        project: project.clone(),
        video: video.clone(),
        cancel: AtomicBool::new(false),
        progress: Mutex::new(("checking".into(), None)),
    });
    running.insert(key.clone(), task.clone());
    drop(running);
    tokio::task::spawn_blocking(move || {
        let _guard = ActivePreview(key);
        let result = (|| -> Result<(), String> {
            let saved = projects::existing_project(&state, &project)
                .map_err(|error| format!("Preview project missing: {error:?}"))?;
            if !saved["videos"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row.as_str() == Some(&video)))
            {
                return Err("Preview video no longer belongs to the project".into());
            }
            let source = projects::canonical_source(&state, &video)
                .map_err(|error| format!("Preview source missing: {error:?}"))?;
            if let Some(recorded) = saved["source_paths"][&video].as_str() {
                if std::path::Path::new(recorded).canonicalize().ok().as_ref() != Some(&source) {
                    return Err("Preview source differs from project source".into());
                }
            }
            if let Some(expected) = expected_source {
                volley_media::preparation::verify_source_provenance(&source, &expected)?;
            }
            let plan = PrimaryPreviewPlan::new(&source, &state.data_root, &project, &video)?;
            volley_media::preparation::primary_preview::encode_with_progress(
                &plan,
                &task.cancel,
                |stage, percent| {
                    if let Ok(mut progress) = task.progress.lock() {
                        *progress = (stage.to_owned(), percent);
                    }
                },
            )
        })();
        if let Err(error) = result {
            eprintln!("Independent primary preview unavailable: {error}");
        }
    });
}

pub(crate) async fn ready(
    state: Arc<AppState>,
    project: &str,
    video: &str,
) -> Result<Option<(PathBuf, String, String)>, ApiError> {
    let project = project.to_owned();
    let video = video.to_owned();
    tokio::task::spawn_blocking(move || {
        let saved = projects::existing_project(&state, &project)?;
        if !saved["videos"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row.as_str() == Some(&video)))
        {
            return Err(storage::bad_request("Video does not belong to project"));
        }
        if !scope_root(&state.data_root, &project, &video).is_dir() {
            return Ok(None);
        }
        let source = projects::canonical_source(&state, &video)?;
        let plan = PrimaryPreviewPlan::new(&source, &state.data_root, &project, &video)
            .map_err(storage::conflict)?;
        Ok(plan
            .ready_media()
            .map(|(path, hash)| (path.to_path_buf(), plan.id.clone(), hash)))
    })
    .await
    .map_err(|e| storage::internal(format!("Primary preview lookup: {e}")))?
}

pub async fn get(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response<Body>, ApiError> {
    let project = query
        .get("project_id")
        .ok_or_else(|| storage::bad_request("Missing project_id"))?;
    let video = query
        .get("video")
        .ok_or_else(|| storage::bad_request("Missing video"))?;
    let found = ready(state, project, video).await?;
    if query.get("media").is_some_and(|value| value == "1") {
        let (path, id, hash) =
            found.ok_or_else(|| storage::conflict("Primary preview is not ready"))?;
        if query.get("preview_id") != Some(&id)
            || query.get("media_sha").is_some_and(|sha| sha != &hash)
        {
            return Err(storage::conflict("Primary preview version changed"));
        }
        let mut response = playback::serve_mp4(path, &headers).await?;
        if query.get("media_sha") == Some(&hash) && response.status().is_success() {
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=60"),
            );
            response.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&format!("\"{hash}\""))
                    .map_err(|error| storage::internal(error.to_string()))?,
            );
        }
        return Ok(response);
    }
    let media_url = found.map(|(_, id, hash)| {
        format!(
            "/api/video-primary-preview?project_id={}&video={}&media=1&preview_id={id}&media_sha={hash}",
            percent_encoding::utf8_percent_encode(project, percent_encoding::NON_ALPHANUMERIC),
            percent_encoding::utf8_percent_encode(video, percent_encoding::NON_ALPHANUMERIC)
        )
    });
    Ok(Json(
        json!({"schema":"volley-primary-playback-status/1","project_id":project,"video":video,
        "state":if media_url.is_some(){"ready"}else{"missing"},"media_url":media_url}),
    )
    .into_response())
}
