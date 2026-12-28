use super::*;

#[derive(Deserialize)]
pub struct HistoryQuery {
    project_id: String,
    #[serde(default)]
    offset: usize,
}

pub(super) fn hidden_history(root: &Path) -> Result<BTreeSet<String>, ApiError> {
    let path = root.join("history_hidden.json");
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(storage::internal(format!("Read history metadata: {error}"))),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 65536 {
        return Err(storage::bad_request("Повреждены настройки истории"));
    }
    let ids: BTreeSet<String> = serde_json::from_slice(
        &fs::read(path).map_err(|e| storage::internal(format!("Read history: {e}")))?,
    )
    .map_err(|_| storage::bad_request("Повреждены настройки истории"))?;
    if ids.len() > 1500 || ids.iter().any(|id| !valid_id(id)) {
        return Err(storage::bad_request("Повреждены настройки истории"));
    }
    Ok(ids)
}

fn collect_history_rows(
    state: &AppState,
    project_id: &str,
) -> Result<(PathBuf, BTreeSet<String>), ApiError> {
    let root = folder(state, project_id, false)?;
    let ids = history_ids(&root)?;
    Ok((root, ids))
}

pub(super) fn history_ids(root: &Path) -> Result<BTreeSet<String>, ApiError> {
    if !root.exists() {
        return Ok(BTreeSet::new());
    }
    storage::safe_folder(root).map_err(storage::bad_request)?;
    let mut ids = BTreeSet::new();
    for entry in fs::read_dir(root).map_err(|e| storage::internal(format!("Read history: {e}")))? {
        let entry = entry.map_err(|e| storage::internal(format!("Read history entry: {e}")))?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !valid_id(&id) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|e| storage::internal(format!("Read history entry: {e}")))?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            ids.insert(id);
        }
        if ids.len() > 1500 {
            return Err(storage::bad_request("Слишком много запусков анализа"));
        }
    }
    Ok(ids)
}

pub(super) fn persist_hidden_history(
    root: &Path,
    mut ids: BTreeSet<String>,
    active: Option<&str>,
) -> Result<usize, ApiError> {
    if !root.exists() {
        return Ok(0);
    }
    if let Some(active) = active {
        ids.remove(active);
    }
    storage::write_json_atomic(&root.join("history_hidden.json"), &json!(ids))
        .map_err(|e| storage::internal(format!("Save history visibility: {e:?}")))?;
    Ok(ids.len())
}

#[cfg(test)]
pub(super) fn clear_history_rows(
    state: &AppState,
    project_id: &str,
    active: Option<&str>,
) -> Result<usize, ApiError> {
    let (root, ids) = collect_history_rows(state, project_id)?;
    persist_hidden_history(&root, ids, active)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClearHistoryRequest {
    project_id: String,
}

pub async fn clear_history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ClearHistoryRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !state.writes_enabled {
        return Err(storage::conflict(
            "Очистка истории доступна только в рабочем хранилище",
        ));
    }
    storage::project_id(&request.project_id)?;
    let scan_state = state.clone();
    let scan_project = request.project_id.clone();
    let (root, mut ids) =
        tokio::task::spawn_blocking(move || collect_history_rows(&scan_state, &scan_project))
            .await
            .map_err(|e| storage::internal(format!("Scan pipeline history worker: {e}")))??;
    let slot = manager().lock().await;
    let _guard = project_guard::write_guard(&state, &request.project_id)?;
    let active = slot
        .as_ref()
        .filter(|run| run.project_id == request.project_id)
        .map(|run| run.id.as_str());
    if let Some(run) = slot
        .as_ref()
        .filter(|run| run.project_id == request.project_id)
    {
        ids.retain(|id| !run.contains_run(&request.project_id, id));
    }
    let count = persist_hidden_history(&root, ids, active)?;
    Ok(Json(
        json!({"project_id":request.project_id,"hidden":count}),
    ))
}

pub(super) fn history_rows(
    state: &AppState,
    project_id: &str,
    offset: usize,
) -> Result<Value, ApiError> {
    if offset > 1500 {
        return Err(storage::bad_request("Недопустимая страница истории"));
    }
    let root = folder(state, project_id, false)?;
    if !root.exists() {
        return Ok(
            json!({"schema":"volley-studio-pipeline-history/1","project_id":project_id,"runs":[],"next_offset":0,"has_more":false}),
        );
    }
    let hidden = hidden_history(&root)?;
    let mut rows = Vec::new();
    let mut candidates = Vec::new();
    for entry in
        fs::read_dir(&root).map_err(|e| storage::internal(format!("List pipeline history: {e}")))?
    {
        let entry = entry.map_err(|e| storage::internal(format!("Read pipeline history: {e}")))?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !valid_id(&id) || hidden.contains(&id) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let created = meta.created().or_else(|_| meta.modified()).ok();
        candidates.push((created, id));
        if candidates.len() > 1500 {
            return Err(storage::bad_request("Слишком много запусков анализа"));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let total = candidates.len();
    let next_offset = (offset + 25).min(total);
    for (_, id) in candidates.into_iter().skip(offset).take(25) {
        let Ok(path) = status_path(&root, &id) else {
            continue;
        };
        let Ok(status) = read(&path) else { continue };
        if status["schema"] != SCHEMA || status["project_id"] != project_id || status["id"] != id {
            continue;
        }
        rows.push(history_row(&path, &id, &status));
    }
    rows.sort_by(|a, b| {
        b["started_ms"]
            .as_u64()
            .cmp(&a["started_ms"].as_u64())
            .then_with(|| b["id"].as_str().cmp(&a["id"].as_str()))
    });
    let has_more = next_offset < total;
    Ok(
        json!({"schema":"volley-studio-pipeline-history/1","project_id":project_id,"runs":rows,
        "next_offset":next_offset,"has_more":has_more}),
    )
}

pub(super) fn history_row(path: &Path, id: &str, status: &Value) -> Value {
    let log_path = path.with_file_name("events.jsonl");
    let records: Vec<Value> = match fs::symlink_metadata(&log_path) {
        Ok(meta)
            if meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= MAX_LOG_BYTES =>
        {
            fs::read(&log_path)
                .ok()
                .map(|bytes| {
                    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
                    bytes[..end]
                        .split(|b| *b == b'\n')
                        .take(MAX_LOG_ENTRIES)
                        .filter_map(|line| serde_json::from_slice(line).ok())
                        .collect()
                })
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let started = records.first().and_then(|row| row["timestamp_ms"].as_u64());
    let finished =
        if ["complete", "failed", "cancelled"].contains(&status["status"].as_str().unwrap_or("")) {
            records.last().and_then(|row| row["timestamp_ms"].as_u64())
        } else {
            None
        };
    let starts: Vec<_> = records
        .iter()
        .filter(|row| row["kind"] == "stage_start")
        .filter_map(|row| Some((row["stage"].as_str()?, row["timestamp_ms"].as_u64()?)))
        .collect();
    let stages: Vec<Value> = starts
        .iter()
        .enumerate()
        .map(|(index, (name, start))| {
            let end = starts.get(index + 1).map(|(_, time)| *time).or(finished);
            json!({"name":name,"started_ms":start,"finished_ms":end,
                "duration_ms":end.and_then(|time| time.checked_sub(*start)),
                "active":end.is_none() && ["queued","running","cancelling"].contains(
                    &status["status"].as_str().unwrap_or(""))})
        })
        .collect();
    let stages = status["stages"]
        .as_array()
        .filter(|items| !items.is_empty())
        .cloned()
        .unwrap_or(stages);
    let mut row = json!({"id":id,"project_id":status["project_id"],"video":status["video"],"mode":status["mode"],
        "status":status["status"],"stage":status["stage"],"error":status["error"],
        "started_ms":started,"duration_ms":started.zip(finished).and_then(|(a,b)| b.checked_sub(a)),
        "gpu_reused":status["gpu_reused"],"result_reused":status["result_reused"],
        "stage_id":status["stage_id"],"analysis_id":status["analysis_id"],
        "gpu_jobs":status["gpu_jobs"],"cpu_runs":status["cpu_runs"],
        "primary_tracking":status["primary_tracking"],
        "rally_event_counts":status["gpu_rally_mask"]["rally_events"]["counts"],
        "gpu_rally_count":status["gpu_rally_mask"]["merged"].as_array().map(Vec::len),
        "touch_detector_count":status["touch_detector_count"],
        "touch_attribution_count":status["touch_attribution_count"],
        "servers_assigned":status["servers_assigned"],"serves_total":status["serves_total"],
        "rally_score_count":status["rally_score_count"],
        "rallies_published":status["rallies_published"],
        "shared_pose":status["shared_pose"],
        "pose_frame_progress":status["pose_frame_progress"],
        "cached_stage_results":status["cached_stage_results"],
        "automatic_identity_count":status["automatic_identity"]["automatic_count"],
        "gpu_ball_stabilizer":status["gpu_rally_mask"]["ball_stabilizer"],
        "rally_stage_progress":status["rally_stage_progress"],
        "player_tracking_stats":status["player_tracking_stats"],
        "ball_stabilizer":status["ball_stabilizer"],
        "spatial_reconstruction":status["spatial_reconstruction"],
        "completion_quality":status["completion_quality"],
        "automatic_identity_available":status["automatic_identity"].is_object(),
        "profile":{"gpu":{
            "person_detector":status["profile"]["gpu"]["person_detector"],
            "pose_enabled":status["profile"]["gpu"]["pose_enabled"]
        }},
        "stages":stages});
    for key in [
        "stage_files",
        "stage_checksums",
        "stage_phases",
        "ball_reused",
        "reused_stages",
    ] {
        row[key] = status[key].clone();
    }
    row
}

pub(super) fn archived_history_rows(
    state: &AppState,
    project_id: &str,
    offset: usize,
    active_ids: &BTreeSet<String>,
) -> Result<Value, ApiError> {
    if offset > 1500 {
        return Err(storage::bad_request("Invalid history page"));
    }
    let (root, ids) = collect_history_rows(state, project_id)?;
    let hidden = hidden_history(&root)?;
    let mut launches = Vec::new();
    for id in ids {
        if hidden.contains(&id) || active_ids.contains(&id) {
            continue;
        }
        let Ok(path) = status_path(&root, &id) else {
            continue;
        };
        let Ok(head) = read(&path) else { continue };
        if head["schema"] != SCHEMA || head["project_id"] != project_id || head["id"] != id {
            continue;
        }
        let members = if let Some(queue_id) = head["queue_id"].as_str() {
            if queue_id != id {
                continue;
            }
            let Ok(members) = read_queue_rows(&root, project_id, queue_id) else {
                continue;
            };
            if members
                .iter()
                .any(|row| row["id"].as_str().is_some_and(|id| active_ids.contains(id)))
            {
                continue;
            }
            members
        } else {
            vec![head]
        };
        let started = members
            .iter()
            .filter_map(|row| row["started_ms"].as_u64())
            .min();
        launches.push((started, id, members));
    }
    launches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let total = launches.len();
    let next_offset = (offset + 25).min(total);
    let mut rows = Vec::new();
    for (started, id, members) in launches.into_iter().skip(offset).take(25) {
        let mut videos = Vec::new();
        let mut finished = None;
        for mut status in members {
            if matches!(
                status["status"].as_str(),
                Some("queued" | "running" | "cancelling")
            ) {
                status["status"] = json!("interrupted");
            }
            if let Some(end) = status["finished_ms"].as_u64() {
                finished = Some(finished.map_or(end, |previous: u64| previous.max(end)));
            }
            let Some(member_id) = status["id"].as_str() else {
                continue;
            };
            let Ok(path) = status_path(&root, member_id) else {
                continue;
            };
            let mut row = history_row(&path, member_id, &status);
            if let Some(start) = status["started_ms"].as_u64() {
                row["started_ms"] = json!(start);
                if let Some(end) = status["finished_ms"].as_u64() {
                    row["duration_ms"] = json!(end.checked_sub(start));
                }
            }
            videos.push(row);
        }
        let Some(mut row) = videos.first().cloned() else {
            continue;
        };
        if row["id"].as_str() != Some(id.as_str()) {
            continue;
        }
        if videos.len() > 1 {
            let outcome = ["failed", "interrupted", "cancelled"]
                .into_iter()
                .find_map(|kind| videos.iter().find(|row| row["status"] == kind));
            if let Some(outcome) = outcome {
                row["status"] = outcome["status"].clone();
                row["error"] = outcome["error"].clone();
            }
            for quality in ["identity_failed", "identity_review_required"] {
                if videos
                    .iter()
                    .any(|row| row["completion_quality"] == quality)
                {
                    row["completion_quality"] = json!(quality);
                    break;
                }
            }
            row["started_ms"] = json!(started.or_else(|| videos
                .iter()
                .filter_map(|row| row["started_ms"].as_u64())
                .min()));
            row["duration_ms"] = json!(started
                .zip(finished)
                .and_then(|(start, end)| end.checked_sub(start)));
            row["result_reused"] = json!(videos.iter().all(|row| row["result_reused"] == true));
            row["gpu_reused"] = json!(videos.iter().all(|row| row["gpu_reused"] == true));
            row["videos"] = json!(videos);
        }
        rows.push(row);
    }
    Ok(
        json!({"schema":"volley-studio-pipeline-history/1","project_id":project_id,"runs":rows,
        "next_offset":next_offset,"has_more":next_offset < total}),
    )
}

pub async fn history(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HistoryQuery>,
) -> ApiResult<Value> {
    let active_ids = {
        let slot = manager().lock().await;
        slot.as_ref()
            .filter(|entry| entry.project_id == query.project_id)
            .map(|entry| entry.queue_runs.iter().cloned().collect::<BTreeSet<_>>())
            .unwrap_or_default()
    };
    let result = tokio::task::spawn_blocking(move || {
        archived_history_rows(&state, &query.project_id, query.offset, &active_ids)
    })
    .await
    .map_err(|e| storage::internal(format!("Pipeline history worker: {e}")))??;
    Ok(Json(result))
}

pub(crate) fn project_launches(project_root: &Path, project: &str) -> Result<Vec<Value>, ApiError> {
    let root = project_root.join("native_studio_pipelines");
    if !root.exists() {
        return Ok(Vec::new());
    }
    storage::safe_folder(&root).map_err(storage::bad_request)?;
    let names = storage::read_json(&project_root.join("native_analysis_names.json"))?
        .unwrap_or_else(|| json!({}));
    let mut launches = Vec::new();
    let mut count = 0;
    for entry in fs::read_dir(&root)
        .map_err(|error| storage::internal(format!("Read project launches: {error}")))?
    {
        let entry = entry.map_err(|error| storage::internal(format!("Read launch: {error}")))?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !valid_id(&id) {
            continue;
        }
        count += 1;
        if count > 1500 {
            return Err(storage::bad_request("Too many project launch records"));
        }
        let Ok(path) = status_path(&root, &id) else {
            continue;
        };
        let Ok(head) = read(&path) else { continue };
        if head["schema"] != SCHEMA
            || head["project_id"] != project
            || head["id"] != id
            || !(head["mode"] == "full"
                || (head["mode"] == "post"
                    && head["source_launch_id"].as_str().is_some_and(valid_id)))
            || head["queue_id"] != id
        {
            continue;
        }
        let Ok(rows) = read_queue_rows(&root, project, &id) else {
            continue;
        };
        let mut videos = BTreeSet::new();
        if rows.iter().any(|row| {
            row["mode"] != head["mode"]
                || row["source_launch_id"] != head["source_launch_id"]
                || !row["video"]
                    .as_str()
                    .is_some_and(|video| storage::video_name(video).is_ok() && videos.insert(video))
        }) {
            continue;
        }
        let members: Vec<_> = rows
            .iter()
            .map(|row| {
                let jobs: BTreeSet<_> = [
                    &row["gpu_jobs"]["ball"],
                    &row["gpu_jobs"]["players"],
                    &row["current_gpu_job_id"],
                ]
                .into_iter()
                .filter_map(Value::as_str)
                .filter(|id| valid_id(id))
                .collect();
                json!({"video":row["video"],"analysis_id":row["analysis_id"],
                "postprocessing_id":row["postprocessing_id"],"gpu_job_ids":jobs})
            })
            .collect();
        if !members.iter().any(|row| {
            row["analysis_id"].as_str().is_some_and(valid_id)
                || row["gpu_job_ids"]
                    .as_array()
                    .is_some_and(|ids| !ids.is_empty())
        }) {
            continue;
        }
        let created_at = head["started_ms"]
            .as_u64()
            .map(|ms| ms / 1000)
            .or_else(|| {
                entry
                    .metadata()
                    .ok()?
                    .created()
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|t| t.as_secs())
            })
            .unwrap_or_default();
        launches.push(json!({
            "id":id,"created_at":created_at,"members":members,
            "source_launch_id":head["source_launch_id"],
            "display_name":names[format!("launch:{id}")],
            "hidden":names[format!("hidden_launch:{id}")] == true
                || head["source_launch_id"].as_str().is_some_and(|parent| names[format!("hidden_launch:{parent}")] == true),
            "post_hidden":names[format!("hidden_post:{id}")] == true
        }));
    }
    launches.sort_by(|a, b| {
        a["created_at"]
            .as_u64()
            .cmp(&b["created_at"].as_u64())
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    Ok(launches)
}
