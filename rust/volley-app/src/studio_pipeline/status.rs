use super::*;

// A pipeline's comparable completed runs cannot change while it is active.
// Compute these once per run rather than rereading up to 25 log files on every
// 1.8-second status poll. The key includes the run ID for automatic invalidation.
fn eta_reference_history(state: &AppState, project: &str, run: &str) -> Result<Value, ApiError> {
    type Cached = Option<(String, String, Value)>;
    static CACHE: OnceLock<std::sync::Mutex<Cached>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((saved_project, saved_run, history)) = guard.as_ref() {
            if saved_project == project && saved_run == run {
                return Ok(history.clone());
            }
        }
    }
    let history = history_rows(state, project, 0)?;
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((project.to_owned(), run.to_owned(), history.clone()));
    }
    Ok(history)
}

// Stage-aware ETA from comparable completed runs on the same source video.
// We use observed GPU throughput only inside the current stage; CPU stages
// have no reliable fractional progress and use their measured durations.
pub(super) fn stage_aware_remaining(current: &Value, history: &Value, now: u64) -> Option<u64> {
    let active = current["stages"].as_array()?.last()?;
    let name = active["name"].as_str()?;
    let elapsed = now.saturating_sub(active["started_ms"].as_u64()?);
    let mut this_stage = Vec::new();
    let mut future = Vec::new();
    for run in history["runs"]
        .as_array()?
        .iter()
        .filter(|run| {
            run["status"] == "complete"
                && run["mode"] == current["mode"]
                && run["video"] == current["video"]
                && run["gpu_reused"] == current["gpu_reused"]
        })
        .take(20)
    {
        let Some(stages) = run["stages"].as_array() else {
            continue;
        };
        let Some(index) = stages.iter().position(|item| item["name"] == name) else {
            continue;
        };
        let Some(duration) = stages[index]["duration_ms"].as_u64() else {
            continue;
        };
        let tail = stages[index + 1..]
            .iter()
            .map(|item| item["duration_ms"].as_u64())
            .collect::<Option<Vec<_>>>();
        let Some(tail) = tail else { continue };
        this_stage.push(duration);
        future.push(tail.into_iter().sum::<u64>());
    }
    fn median(mut values: Vec<u64>) -> Option<u64> {
        if values.is_empty() {
            return None;
        }
        values.sort_unstable();
        Some(values[values.len() / 2])
    }
    let historical_stage = median(this_stage)?;
    let historical_future = median(future)?;
    let mut stage_left = if reid_active(current) {
        reid_stage_remaining(active, now, Some(historical_stage))
    } else {
        historical_stage.saturating_sub(elapsed)
    };
    let target = if name == "Подготовка исходного видео" {
        Some(8.0)
    } else if name == "GPU · VballNet" {
        Some(44.0)
    } else if name.starts_with("GPU · RF-DETR ") {
        Some(80.0)
    } else if name == "GPU · RTMPose-M: позы игроков" || name == "GPU · RTMPose-M" {
        Some(84.5)
    } else {
        None
    };
    if let (Some(target), Some(samples)) = (target, current["stage_samples"].as_array()) {
        if samples.len() >= 2 {
            let newest = samples.last()?;
            let oldest = samples.iter().find(|sample| {
                newest["timestamp_ms"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_sub(sample["timestamp_ms"].as_u64().unwrap_or(0))
                    >= 12_000
            });
            if let Some(oldest) = oldest {
                let change = newest["percent"].as_f64()? - oldest["percent"].as_f64()?;
                let span = newest["timestamp_ms"]
                    .as_u64()?
                    .saturating_sub(oldest["timestamp_ms"].as_u64()?);
                if change >= 0.25 && span >= 12_000 {
                    let projected = ((target - newest["percent"].as_f64()?).max(0.0) * span as f64
                        / change) as u64;
                    let bounded = projected.min(historical_stage.saturating_mul(5).max(30_000));
                    stage_left = ((stage_left as f64 * 0.35) + (bounded as f64 * 0.65)) as u64;
                }
            }
        }
    }
    let remaining = stage_left.saturating_add(historical_future);
    (remaining <= 7 * 24 * 3_600_000).then_some(remaining.max(1000))
}

pub(crate) fn read_queue_rows(
    root: &Path,
    project: &str,
    queue_id: &str,
) -> Result<Vec<Value>, ApiError> {
    read_queue_rows_seeded(root, project, queue_id, None)
}

fn read_queue_rows_seeded(
    root: &Path,
    project: &str,
    queue_id: &str,
    seed: Option<&Value>,
) -> Result<Vec<Value>, ApiError> {
    let first = match seed.filter(|row| row["id"] == queue_id) {
        Some(row) => row.clone(),
        None => read(&status_path(root, queue_id)?)?,
    };
    let ids = first["queue_runs"]
        .as_array()
        .ok_or_else(|| storage::bad_request("Нет списка видео очереди"))?;
    if ids.is_empty() || ids.len() > 100 || ids[0].as_str() != Some(queue_id) {
        return Err(storage::bad_request("Некорректный список очереди"));
    }
    let mut seen = BTreeSet::new();
    ids.iter()
        .map(|value| {
            let id = value
                .as_str()
                .filter(|id| valid_id(id))
                .ok_or_else(|| storage::bad_request("Некорректный ID видео очереди"))?;
            if !seen.insert(id) {
                return Err(storage::bad_request("Повтор ID видео очереди"));
            }
            let row = if id == queue_id {
                first.clone()
            } else if let Some(row) = seed.filter(|row| row["id"] == id) {
                row.clone()
            } else {
                read(&status_path(root, id)?)?
            };
            if row["schema"] != SCHEMA
                || row["project_id"] != project
                || row["id"] != id
                || row["queue_id"] != queue_id
                || row["queue_runs"] != first["queue_runs"]
            {
                return Err(storage::bad_request("Видео принадлежит другой очереди"));
            }
            Ok(row)
        })
        .collect()
}

pub(super) fn pipeline_frames_processed(row: &Value) -> Option<u64> {
    row["analysis_frames_processed"].as_u64().or_else(|| {
        row["stages"].as_array()?.iter().rev().find_map(|stage| {
            if matches!(
                stage["id"].as_str(),
                Some("ball" | "ball_stabilizer" | "rallies")
            ) {
                stage["frames_processed"].as_u64()
            } else {
                None
            }
        })
    })
}

pub(super) fn progress_remaining(elapsed_ms: u64, progress_percent: f64) -> Option<u64> {
    if elapsed_ms < 30_000 || !(1.0..100.0).contains(&progress_percent) {
        return None;
    }
    let estimate = elapsed_ms as f64 * (100.0 - progress_percent) / progress_percent;
    (estimate.is_finite() && estimate <= (7 * 24 * 3_600_000) as f64)
        .then(|| (estimate.round() as u64).max(1000))
}

pub(super) fn queue_reid_remaining(
    rows: &[Value],
    history: &Value,
    now: u64,
    baseline: Option<u64>,
) -> Option<u64> {
    let mut reid_ms = 0u64;
    let mut reid_work = 0.0;
    let mut other_work = 0.0;
    for row in rows.iter().filter(|row| row["status"] != "complete") {
        let weight = row["queue_weight_sec"]
            .as_f64()
            .filter(|w| w.is_finite() && *w > 0.0)
            .unwrap_or(1.0);
        let work = weight
            * (100.0
                - row["progress_percent"]
                    .as_f64()
                    .unwrap_or(0.0)
                    .clamp(0.0, 100.0));
        if reid_active(row) {
            reid_ms = reid_ms.saturating_add(
                stage_aware_remaining(row, history, now)
                    .or_else(|| reid_pipeline_remaining(row, now))?,
            );
            reid_work += work;
        } else {
            other_work += work;
        }
    }
    if reid_ms == 0 {
        return baseline;
    }
    if other_work == 0.0 {
        return Some(reid_ms);
    }
    let baseline = baseline?;
    let other_ms = (baseline as f64 * other_work / (reid_work + other_work)) as u64;
    Some(reid_ms.saturating_add(other_ms))
}

pub(super) fn queue_progress(rows: &[Value], active: bool, now: u64) -> Value {
    let mut weighted_progress = 0.0;
    let mut total_weight = 0.0;
    let mut completed = 0;
    let mut frames_processed = 0_u64;
    let mut rallies_total = 0_u64;
    let mut touch_detector_count = None::<u64>;
    let mut servers = None::<(u64, u64)>;
    let mut touch_attribution_count = None::<u64>;
    let mut rally_score_count = None::<u64>;
    let videos: Vec<Value> = rows
        .iter()
        .map(|row| {
            let weight = row["queue_weight_sec"]
                .as_f64()
                .filter(|weight| weight.is_finite() && *weight > 0.0)
                .unwrap_or(1.0);
            let state = row["status"].as_str().unwrap_or("interrupted");
            let state = if !active && matches!(state, "queued" | "running" | "cancelling") {
                "interrupted"
            } else {
                state
            };
            let percent = if state == "complete" {
                completed += 1;
                100.0
            } else {
                row["progress_percent"]
                    .as_f64()
                    .filter(|value| value.is_finite())
                    .unwrap_or(0.0)
                    .clamp(0.0, 100.0)
            };
            weighted_progress += weight * percent;
            total_weight += weight;
            let rallies = row["rallies_published"]
                .as_u64()
                .or_else(|| row["rally_stage_progress"]["pose"]["rallies_total"].as_u64())
                .or_else(|| row["rally_stage_progress"]["boxes"]["rallies_total"].as_u64())
                .or_else(|| {
                    row["gpu_rally_mask"]["merged"]
                        .as_array()
                        .map(|rallies| rallies.len() as u64)
                });
            let frames = pipeline_frames_processed(row);
            let ball_frames_total = if state == "running" && row["stage_id"] == "ball" {
                row["stages"]
                    .as_array()
                    .and_then(|stages| stages.last())
                    .filter(|stage| stage["id"] == "ball")
                    .and_then(|stage| stage["frames_total"].as_u64())
            } else {
                None
            };
            frames_processed += frames.unwrap_or(0);
            rallies_total += rallies.unwrap_or(0);
            if let Some(count) = row["touch_detector_count"].as_u64() {
                touch_detector_count = Some(touch_detector_count.unwrap_or(0).saturating_add(count));
            }
            if let (Some(assigned),Some(total))=(row["servers_assigned"].as_u64(),row["serves_total"].as_u64()){
                let counts = servers.get_or_insert((0,0));
                counts.0 += assigned;
                counts.1 += total;
            }
            if let Some(count) = row["touch_attribution_count"].as_u64() {
                touch_attribution_count = Some(touch_attribution_count.unwrap_or(0).saturating_add(count));
            }
            if let Some(count) = row["rally_score_count"].as_u64() {
                rally_score_count = Some(rally_score_count.unwrap_or(0).saturating_add(count));
            }
            json!({"id":row["id"],"video":row["video"],"status":state,"progress_percent":percent,
            "frames_processed":frames,"ball_frames_total":ball_frames_total,
            "touch_detector_count":row["touch_detector_count"],
            "servers_assigned":row["servers_assigned"],"serves_total":row["serves_total"],
            "touch_attribution_count":row["touch_attribution_count"],
            "rally_score_count":row["rally_score_count"],
            "stage":row["stage"],"stage_id":row["stage_id"],
            "reid_stage":row["stages"].as_array().and_then(|stages| stages.last()).filter(|stage| state == "running" && stage["id"] == "identity").cloned(),
            "rally_stage_progress":if state == "running" { row["rally_stage_progress"].clone() } else { Value::Null },
            "profile":{"gpu":{"person_detector":row["profile"]["gpu"]["person_detector"]}},
            "rallies_completed":row["rally_stage_progress"]["pose"]["rallies_completed"],
            "analysis_range":row["analysis_range"],"duration_sec":weight,
            "court_revision":row["queued_court_revision"],"rallies_total":rallies,
            "analysis_id":row["analysis_id"],"postprocessing_id":row["postprocessing_id"],
            "error":row["error"]})
        })
        .collect();
    let progress_percent = if total_weight > 0.0 {
        weighted_progress / total_weight
    } else {
        0.0
    };
    let started = rows
        .iter()
        .filter_map(|row| row["started_ms"].as_u64())
        .min();
    let elapsed = if active {
        started.map(|start| now.saturating_sub(start))
    } else {
        None
    };
    let remaining = if active
        && rows.iter().all(|row| {
            matches!(
                row["status"].as_str(),
                Some("queued" | "running" | "complete")
            )
        }) {
        let estimate = elapsed.and_then(|ms| progress_remaining(ms, progress_percent));
        queue_reid_remaining(rows, &Value::Null, now, estimate)
    } else {
        None
    };
    json!({"active":active,"completed_videos":completed,"total_videos":rows.len(),
        "progress_percent":progress_percent,"started_ms":started,"elapsed_ms":elapsed,
        "remaining_ms":remaining,
        "frames_processed":frames_processed,"rallies_total":rallies_total,
        "touch_detector_count":touch_detector_count,"touch_attribution_count":touch_attribution_count,
        "servers_assigned":servers.map(|v|v.0),"serves_total":servers.map(|v|v.1),"rally_score_count":rally_score_count,"videos":videos})
}

pub(super) fn queue_focus(rows: &[Value]) -> Option<&Value> {
    let started_active = |row: &&Value| {
        row["started_ms"].as_u64().is_some()
            && matches!(
                row["status"].as_str(),
                Some("queued" | "running" | "cancelling")
            )
    };
    rows.iter()
        .filter(started_active)
        .find(|row| {
            row["status"] == "running"
                && !row["stage"]
                    .as_str()
                    .is_some_and(|stage| stage.starts_with("Ожидание очереди"))
        })
        .or_else(|| rows.iter().find(started_active))
        .or_else(|| rows.iter().find(|row| row["status"] == "failed"))
        .or_else(|| rows.iter().find(|row| row["status"] == "cancelled"))
        .or_else(|| {
            rows.iter()
                .rfind(|row| row["started_ms"].as_u64().is_some())
        })
}

pub(super) type StatusSnapshot = (String, Value, Option<Vec<Value>>);

pub(super) fn status_snapshot(
    state: &AppState,
    query: &StatusQuery,
) -> Result<Option<StatusSnapshot>, ApiError> {
    let root = folder(state, &query.project_id, false)?;
    if let Some(queue_id) = query.queue_id.as_deref() {
        if query.id.is_some() {
            return Err(storage::bad_request("Укажите запуск или очередь"));
        }
        let rows = read_queue_rows(&root, &query.project_id, queue_id)?;
        let row = queue_focus(&rows)
            .cloned()
            .ok_or_else(|| storage::bad_request("Очередь не запущена"))?;
        let id = row["id"]
            .as_str()
            .ok_or_else(|| storage::bad_request("Нет ID запуска"))?
            .to_owned();
        return Ok(Some((id, row, Some(rows))));
    }
    let id = match query.id.as_deref() {
        Some(id) => id.to_owned(),
        None => {
            if !root.join("latest.json").exists() {
                return Ok(None);
            }
            let latest = read(&root.join("latest.json"))?;
            latest["id"]
                .as_str()
                .filter(|id| valid_id(id))
                .ok_or_else(|| storage::bad_request("Неверный указатель на последний запуск"))?
                .to_owned()
        }
    };
    let result = read(&status_path(&root, &id)?)?;
    if result["schema"] != SCHEMA || result["project_id"] != query.project_id || result["id"] != id
    {
        return Err(storage::bad_request("Статус принадлежит другому проекту"));
    }
    if let Some(queue_id) = result["queue_id"].as_str() {
        let rows = read_queue_rows_seeded(&root, &query.project_id, queue_id, Some(&result))?;
        let focus = if query.id.is_none() {
            queue_focus(&rows)
        } else {
            rows.iter().find(|row| row["id"] == id)
        };
        if let Some(row) = focus {
            let focus_id = row["id"]
                .as_str()
                .ok_or_else(|| storage::bad_request("Missing pipeline ID"))?
                .to_owned();
            return Ok(Some((focus_id, row.clone(), Some(rows))));
        }
        return Ok(Some((id, result, Some(rows))));
    }
    Ok(Some((id, result, None)))
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StatusQuery>,
) -> ApiResult<Value> {
    let project_id = query.project_id.clone();
    let mut attempt = 0;
    let (id, mut result, rows, active, running_cancel) = loop {
        let before = {
            let slot = manager().lock().await;
            slot.as_ref()
                .filter(|entry| entry.project_id == project_id)
                .map(|entry| entry.cancel.clone())
        };
        let read_state = state.clone();
        let read_query = query.clone();
        let snapshot =
            tokio::task::spawn_blocking(move || status_snapshot(&read_state, &read_query))
                .await
                .map_err(|e| storage::internal(format!("Read pipeline status worker: {e}")))??;
        let slot = manager().lock().await;
        let after = slot.as_ref().filter(|entry| entry.project_id == project_id);
        let same_run = match (&before, after) {
            (Some(before), Some(after)) => Arc::ptr_eq(before, &after.cancel),
            (None, None) => true,
            _ => false,
        };
        if !same_run {
            drop(slot);
            if attempt == 1 {
                return Err(storage::conflict(
                    "Состояние анализа изменилось, повторите запрос",
                ));
            }
            attempt += 1;
            continue;
        }
        let Some((id, result, rows)) = snapshot else {
            return Ok(Json(
                json!({"schema":SCHEMA,"status":"idle","project_id":project_id}),
            ));
        };
        let active = result["queue_id"].as_str().is_some_and(|queue_id| {
            after.is_some_and(|entry| entry.contains_run(&project_id, queue_id))
        });
        let running_cancel = after
            .filter(|entry| entry.contains_run(&project_id, &id))
            .map(|entry| entry.cancel.load(Ordering::Acquire));
        break (id, result, rows, active, running_cancel);
    };
    let mut queue_rows = None;
    if let Some(rows) = rows {
        result["project_queue"] = queue_progress(&rows, active, epoch_ms());
        if active && rows.iter().any(reid_active) {
            queue_rows = Some(rows);
        }
    }
    if result["status"] == "running" || result["status"] == "queued" {
        match running_cancel {
            Some(true) => {
                result["status"] = json!("cancelling");
                result["stage"] = json!("Отмена запрошена · остановка текущей операции");
                result["cancel_requested"] = json!(true);
            }
            Some(false) => {}
            None => {
                result["status"] = json!("interrupted");
                result["stage"] = json!("Сервер перезапущен");
                result["error"] = json!("Анализ не завершён до перезапуска сервера");
            }
        }
    }
    // Presentation fields are computed at read time, never persisted as fake
    // progress. Existing (pre-timeline) runs still retain their log history.
    let now = epoch_ms();
    if let Some(start) = result["started_ms"].as_u64() {
        let end = result["finished_ms"].as_u64().unwrap_or(now);
        result["elapsed_ms"] = json!(end.saturating_sub(start));
    }
    if queue_rows.is_some()
        || (["queued", "running", "cancelling"].contains(&result["status"].as_str().unwrap_or(""))
            && result["stages"]
                .as_array()
                .is_some_and(|items| !items.is_empty()))
    {
        let app = state.clone();
        let project = project_id.clone();
        let run = result["queue_id"].as_str().unwrap_or(&id).to_owned();
        if let Ok(Ok(history)) =
            tokio::task::spawn_blocking(move || eta_reference_history(&app, &project, &run)).await
        {
            if result["status"] == "running" {
                result["remaining_ms"] = json!(stage_aware_remaining(&result, &history, now));
            }
            if let Some(rows) = queue_rows.as_ref() {
                if rows.iter().all(|row| {
                    matches!(
                        row["status"].as_str(),
                        Some("queued" | "running" | "complete")
                    )
                }) {
                    let queue = &mut result["project_queue"];
                    let baseline = queue["elapsed_ms"]
                        .as_u64()
                        .zip(queue["progress_percent"].as_f64())
                        .and_then(|(elapsed, progress)| progress_remaining(elapsed, progress));
                    queue["remaining_ms"] =
                        json!(queue_reid_remaining(rows, &history, now, baseline));
                }
            }
        }
    }
    if matches!(result["status"].as_str(), Some("queued" | "running"))
        && result["remaining_ms"].is_null()
    {
        result["remaining_ms"] = json!(reid_pipeline_remaining(&result, now).or_else(|| {
            result["elapsed_ms"]
                .as_u64()
                .zip(result["progress_percent"].as_f64())
                .and_then(|(elapsed, progress)| progress_remaining(elapsed, progress))
        }));
    }
    Ok(Json(result))
}
#[cfg(test)]
mod snapshot_tests {
    use super::*;

    #[test]
    fn seeded_queue_snapshot_uses_supplied_first_row_and_validates_membership() {
        let root = std::env::temp_dir().join(format!("volley-queue-snapshot-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let first = "a".repeat(32);
        let second = "b".repeat(32);
        let project = "abc123def456";
        let ids = vec![first.clone(), second.clone()];
        let head = json!({"schema":SCHEMA,"project_id":project,"id":first,"queue_id":first,"queue_runs":ids,"status":"complete"});
        let mut tail = json!({"schema":SCHEMA,"project_id":project,"id":second,"queue_id":first,"queue_runs":ids,"status":"running","started_ms":1});
        let path = root.join(&second).join("status.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        save(&path, &tail).unwrap();
        let rows = read_queue_rows_seeded(&root, project, &first, Some(&head)).unwrap();
        assert_eq!(rows, vec![head.clone(), tail.clone()]);
        assert_eq!(queue_focus(&rows).unwrap()["id"], second);
        tail["queue_id"] = json!("foreign");
        save(&path, &tail).unwrap();
        assert!(read_queue_rows_seeded(&root, project, &first, Some(&head)).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
