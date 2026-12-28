use super::*;

const BALL_CACHE_STAGE: &str = "Проверка кэша VBallNet";

pub(super) fn joint_progress(
    path: &Path,
    status: &mut Value,
    checking_ball: bool,
    fraction: f64,
    processed: u64,
    total: u64,
) -> Result<(), String> {
    if checking_ball && fraction == 0.0 && processed == 0 {
        return progress(path, status, BALL_CACHE_STAGE, 8.0);
    }
    let label = if fraction == 0.399999 {
        "ball_stabilizer"
    } else if fraction < 0.4 {
        "GPU · VBallNet: траектория мяча и розыгрыши"
    } else {
        "GPU · RF-DETR: игровые интервалы"
    };
    progress_with_frames(
        path,
        status,
        label,
        8.0 + 72.0 * fraction,
        Some((processed, total)),
    )
}

pub(super) fn finish_timed_stage(status: &mut Value) {
    let now = epoch_ms();
    if let Some(last) = status["stages"]
        .as_array_mut()
        .and_then(|rows| rows.last_mut())
    {
        if last["finished_ms"].is_null() {
            if let Some(start) = last["started_ms"].as_u64() {
                last["duration_ms"] = json!(now.saturating_sub(start));
                last["finished_ms"] = json!(now);
            }
        }
    }
    status["finished_ms"] = json!(now);
}

pub(super) fn pipeline_stage_id(name: &str) -> &'static str {
    if name.starts_with("Ожидание очереди") {
        "other"
    } else if name.contains("Проверка исходного видео")
        || name.contains("Подготовка исходного видео")
    {
        "video"
    } else if name.contains("Ball Stabilizer") || name == "ball_stabilizer" {
        "ball_stabilizer"
    } else if matches!(
        name,
        "Ground Detector" | "ground_detector" | "Rally Detector"
    ) {
        "rallies"
    } else if name == "Serve Detector" {
        "serve_detector"
    } else if name == "Net Detector" {
        "net_detector"
    } else if name == "Under Net Detector" {
        "under_net_detector"
    } else if name == "Ball Hold Detector" {
        "ball_hold_detector"
    } else if name == "Sand Detector" {
        "sand_detector"
    } else if name == "Touch Detector" {
        "touch_detector"
    } else if name.contains("Поиск розыгрышей") {
        "rallies"
    } else if name == BALL_CACHE_STAGE {
        "ball_cache"
    } else if name.contains("VBallNet") && name.contains("GPU") {
        "ball"
    } else if name.contains("Связывание рамок игроков") {
        "boxes"
    } else if name.contains("RTMPose") && !name.contains("RF-DETR") {
        "pose"
    } else if name.contains("RF-DETR") || name.contains("рамки игроков") {
        if name.starts_with("Объединение") {
            "fusion"
        } else {
            "players"
        }
    } else if name.contains("общий поток") {
        "ball"
    } else if name.contains("Объединение") || name.contains("GPU-анализ завершён")
    {
        "fusion"
    } else if name.contains("Track ID") {
        "tracking"
    } else if matches!(name, "Touch Attribution" | "Pose Geometry")
        || name.contains("касания в первичных")
        || name.contains("физические касания")
    {
        "touches"
    } else if name == "Spatial Reconstruction" {
        "spatial_reconstruction"
    } else if name == "Rally Score" {
        "rally_score"
    } else if name.contains("Публикация розыгрышей") {
        "publish"
    } else if name.contains("автоматическая привязка") {
        "identity"
    } else if name.contains("Монтажная временная разметка") {
        "material"
    } else if name.contains("сохранённые версии")
        || name.contains("Сохранённый GPU-анализ")
        || name.contains("сохранённый GPU-анализ")
    {
        "cache"
    } else {
        "other"
    }
}

pub(super) fn progress(
    path: &Path,
    status: &mut Value,
    stage: &str,
    percent: f64,
) -> Result<(), String> {
    progress_with_frames(path, status, stage, percent, None)
}

pub(super) fn progress_with_frames(
    path: &Path,
    status: &mut Value,
    stage: &str,
    percent: f64,
    frames: Option<(u64, u64)>,
) -> Result<(), String> {
    let stage_name = stage.split_once(": ").map_or(stage, |(name, _)| name);
    let stage_id = pipeline_stage_id(stage_name);
    let previous = status["stage"].as_str().unwrap_or("");
    let previous_name = previous.split_once(": ").map_or(previous, |(name, _)| name);
    let now = epoch_ms();
    if stage_id != pipeline_stage_id(previous_name)
        || (stage_id == "other" && stage_name != previous_name)
    {
        log_entry(
            path,
            "info",
            "stage_start",
            stage_name,
            "Начало этапа",
            None,
        )?;
        if !status["stages"].is_array() {
            status["stages"] = json!([]);
        }
        if let Some(rows) = status["stages"].as_array_mut() {
            if let Some(last) = rows.last_mut() {
                if last["finished_ms"].is_null() {
                    let start = last["started_ms"].as_u64().unwrap_or(now);
                    last["finished_ms"] = json!(now);
                    last["duration_ms"] = json!(now.saturating_sub(start));
                }
            }
            rows.push(json!({"name":stage_name,"id":stage_id,"started_ms":now,
                "finished_ms":null,"duration_ms":null}));
        }
        status["stage_samples"] = json!([]);
    }
    // A bounded rate window is useful for GPU stages; do not project an
    // entire mixed CPU/GPU pipeline from its global percentage.
    let samples = status["stage_samples"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let previous_sample = samples.last();
    if previous_sample.is_none_or(|last| {
        now.saturating_sub(last["timestamp_ms"].as_u64().unwrap_or(0)) >= 2500
            && (percent - last["percent"].as_f64().unwrap_or(percent)).abs() >= 0.05
    }) {
        let mut updated = samples;
        updated.push(json!({"timestamp_ms":now,"percent":percent}));
        if updated.len() > 45 {
            updated.drain(..updated.len() - 45);
        }
        status["stage_samples"] = json!(updated);
    }
    status["status"] = json!("running");
    status["stage"] = json!(stage);
    status["stage_id"] = json!(stage_id);
    status["progress_percent"] = json!(percent.clamp(0.0, 99.9));
    if let Some((processed, total)) = frames.filter(|(_, total)| *total > 0) {
        if let Some(last) = status["stages"]
            .as_array_mut()
            .and_then(|stages| stages.last_mut())
        {
            last["frames_processed"] = json!(processed.min(total));
            last["frames_total"] = json!(total);
            last["progress_percent"] = json!(100.0 * processed.min(total) as f64 / total as f64);
        }
    }
    save(path, status)
}
pub(super) fn record_reid_progress(status: &mut Value, snapshot: Value, now: u64) -> bool {
    let Some(stage) = status["stages"]
        .as_array_mut()
        .and_then(|rows| rows.last_mut())
    else {
        return false;
    };
    if stage["id"] != "identity" || stage["reid_progress"] == snapshot {
        return false;
    }
    let counts = snapshot["completed"]
        .as_u64()
        .zip(snapshot["total"].as_u64())
        .filter(|(done, total)| *total > 0 && done <= total);
    let same_operation = stage["reid_progress"]["stage"] == snapshot["stage"]
        && stage["reid_progress"]["total"] == snapshot["total"];
    stage["reid_rate"] = match counts {
        Some((done, _))
            if matches!(
                snapshot["stage"].as_str(),
                Some("track_crops" | "compare_photos" | "sample_crops" | "sample_features")
            ) =>
        {
            if same_operation
                && stage["reid_rate"]["completed"]
                    .as_u64()
                    .is_some_and(|previous| done > previous)
            {
                let mut rate = stage["reid_rate"].clone();
                rate["completed"] = json!(done);
                rate["sample_ms"] = json!(now);
                rate
            } else {
                json!({"baseline":done,"started_ms":now,"completed":done,"sample_ms":now})
            }
        }
        _ => Value::Null,
    };
    let fraction = counts.map_or(0.0, |(done, total)| done as f64 / total as f64);
    let previous = stage["progress_percent"].as_f64().unwrap_or(0.0);
    let estimate = match snapshot["stage"].as_str() {
        Some("prepare") => 0.0,
        Some("track_crops") => {
            40.0 * snapshot["track_work_fraction"]
                .as_f64()
                .unwrap_or(0.0)
                .clamp(0.0, 1.0)
        }
        Some("compare_tracks") => {
            40.0 * snapshot["track_work_fraction"]
                .as_f64()
                .unwrap_or(fraction)
                .clamp(0.0, 1.0)
        }
        Some("compare_photos") => 40.0 + 15.0 * fraction,
        Some("prepare_samples") => 55.0,
        Some("sample_crops") => 60.0 + 20.0 * fraction,
        Some("sample_features") => 80.0 + 15.0 * fraction,
        Some("cache_features") => 95.0,
        Some("verify_matches") => 97.0,
        Some("save_matches") => 99.0,
        Some("complete") => 100.0,
        _ => previous,
    };
    stage["progress_percent"] = json!(previous.max(estimate));
    stage["reid_progress"] = snapshot;
    true
}

fn reid_operation_remaining(stage: &Value, now: u64) -> Option<u64> {
    let rate = &stage["reid_rate"];
    let done = rate["completed"].as_u64()?;
    let total = stage["reid_progress"]["total"].as_u64()?;
    let delta = done.checked_sub(rate["baseline"].as_u64()?)?;
    let sample = rate["sample_ms"].as_u64()?;
    let span = sample.checked_sub(rate["started_ms"].as_u64()?)?;
    if delta == 0 || span < 2000 || done >= total {
        return None;
    }
    let estimate = span.saturating_mul(total - done) / delta;
    let age = now.saturating_sub(sample);
    if estimate > 7 * 24 * 3_600_000 || age >= estimate.min(20_000) {
        return None;
    }
    Some(estimate.saturating_sub(age).max(1000))
}

pub(super) fn reid_stage_remaining(stage: &Value, now: u64, historical: Option<u64>) -> u64 {
    let elapsed = now.saturating_sub(stage["started_ms"].as_u64().unwrap_or(now));
    let expected = historical.unwrap_or(60_000);
    let fallback = if elapsed < expected {
        (expected - elapsed).max(10_000)
    } else {
        (elapsed / 3).clamp(15_000, 300_000)
    };
    let operation = reid_operation_remaining(stage, now);
    let final_operation = matches!(
        stage["reid_progress"]["stage"].as_str(),
        Some("verify_matches" | "save_matches" | "complete" | "failed")
    );
    if final_operation {
        fallback.max(5_000)
    } else {
        fallback
            .max(operation.unwrap_or(0).saturating_add(5_000))
            .max(10_000)
    }
}

pub(super) fn reid_pipeline_remaining(status: &Value, now: u64) -> Option<u64> {
    if !reid_active(status) {
        return None;
    }
    let stage = status["stages"].as_array()?.last()?;
    let remaining = reid_stage_remaining(stage, now, None);
    Some(
        remaining.saturating_add(
            if status["stage_id"] == "identity"
                && status["progress_percent"]
                    .as_f64()
                    .is_some_and(|percent| percent >= 98.0)
            {
                5_000
            } else {
                65_000
            },
        ),
    )
}

#[cfg(test)]
#[test]
fn reid_stage_counts_preserve_operation_eta_and_aggregate_progress() {
    let mut status = json!({"status":"running","stage_id":"identity","progress_percent":98.0,
        "started_ms":1000,"stages":[{"id":"identity","started_ms":1000}]});
    assert!(record_reid_progress(
        &mut status,
        json!({"stage":"sample_crops","completed":0,"total":160}),
        1000
    ));
    assert!(record_reid_progress(
        &mut status,
        json!({"stage":"sample_crops","completed":32,"total":160}),
        5000
    ));
    assert_eq!(status["stages"][0]["progress_percent"], 64.0);
    assert_eq!(status["progress_percent"], 98.0);
    assert_eq!(
        reid_operation_remaining(&status["stages"][0], 5000),
        Some(16000)
    );
    assert_eq!(
        reid_operation_remaining(&status["stages"][0], 20000),
        Some(1000)
    );
    assert_eq!(reid_operation_remaining(&status["stages"][0], 21000), None);
    assert!(!record_reid_progress(
        &mut status,
        json!({"stage":"sample_crops","completed":32,"total":160}),
        5000
    ));
    assert!(record_reid_progress(
        &mut status,
        json!({"stage":"save_matches","completed":null,"total":null}),
        7000
    ));
    assert_eq!(status["stages"][0]["progress_percent"], 99.0);
    assert!(reid_active(&status));
    assert!(reid_pipeline_remaining(&status, 60000).is_some_and(|ms| ms >= 10_000));
    assert!(reid_operation_remaining(&status["stages"][0], 7000).is_none());
    assert!(progress_remaining(59000, 98.0).is_some());
    let queue = queue_progress(&[status], true, 60000);
    assert!(queue["remaining_ms"]
        .as_u64()
        .is_some_and(|ms| ms >= 10_000));
    assert_eq!(
        queue["videos"][0]["reid_stage"]["reid_progress"]["stage"],
        "save_matches"
    );
}

#[cfg(test)]
#[test]
fn reid_stage_progress_spans_batches_and_operations() {
    let mut status = json!({"stages":[{"id":"identity"}]});
    let snapshots = [
        json!({"stage":"prepare"}),
        json!({"stage":"compare_tracks","completed":0,"total":96}),
        json!({"stage":"track_crops","completed":48,"total":48,"track_work_fraction":0.25}),
        json!({"stage":"compare_tracks","completed":48,"total":96}),
        json!({"stage":"track_crops","completed":0,"total":48,"track_work_fraction":0.5}),
        json!({"stage":"track_crops","completed":48,"total":48,"track_work_fraction":0.75}),
        json!({"stage":"compare_tracks","completed":96,"total":96}),
        json!({"stage":"compare_photos","completed":0,"total":10}),
        json!({"stage":"compare_photos","completed":10,"total":10}),
        json!({"stage":"prepare_samples"}),
        json!({"stage":"sample_crops","completed":0,"total":0}),
        json!({"stage":"sample_features","completed":5,"total":10}),
        json!({"stage":"verify_matches"}),
        json!({"stage":"save_matches"}),
    ];
    let mut previous = 0.0;
    for snapshot in snapshots {
        record_reid_progress(&mut status, snapshot, 1000);
        let current = status["stages"][0]["progress_percent"].as_f64().unwrap();
        assert!(
            current >= previous && current < 100.0,
            "{previous} -> {current}"
        );
        previous = current;
    }
    record_reid_progress(&mut status, json!({"stage":"failed"}), 1000);
    assert_eq!(status["stages"][0]["progress_percent"], previous);
    record_reid_progress(&mut status, json!({"stage":"complete"}), 1000);
    assert_eq!(status["stages"][0]["progress_percent"], 100.0);
}

pub(super) fn reid_active(status: &Value) -> bool {
    status["status"] == "running"
        && (status["stage_id"] == "identity"
            || status["stage"]
                .as_str()
                .is_some_and(|name| name.starts_with("Ожидание очереди ReID")))
}

pub(super) fn tracking_progress(
    path: &Path,
    status: &mut Value,
    mode: PipelineMode,
    event: cpu_retrack::TrackingProgress,
) -> Result<(), String> {
    match event {
        cpu_retrack::TrackingProgress::BoxesReady(total) => {
            status["player_tracking_stats"]["total_track_ids"] = json!(total);
            save(path, status)
        }
        cpu_retrack::TrackingProgress::PoseSelection => progress(
            path,
            status,
            "RTMPose · Выбор кадров по сохранённым касаниям",
            87.9,
        ),
        cpu_retrack::TrackingProgress::PoseCached(total) => {
            status["pose_frame_progress"] =
                json!({"processed":total,"total":total,"basis":"stable_crop_frames_v1"});
            save(path, status)
        }
        cpu_retrack::TrackingProgress::PoseFrames { processed, total } => {
            status["pose_frame_progress"] =
                json!({"processed":processed,"total":total,"basis":"stable_crop_frames_v1"});
            progress_with_frames(
                path,
                status,
                "GPU · RTMPose по стабилизированным рамкам",
                88.0 + 0.9 * processed as f64 / total.max(1) as f64,
                Some((processed, total)),
            )
        }
        cpu_retrack::TrackingProgress::FinalPass => {
            if mode == PipelineMode::Full {
                progress(path, status, "CPU · Track ID", 89.0)
            } else {
                Ok(())
            }
        }
    }
}

pub(super) fn shared_pose_metrics(status: &Value, pose: &Value) -> Value {
    let player = status["stages"]
        .as_array()
        .and_then(|stages| stages.iter().rev().find(|stage| stage["id"] == "players"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "source_stage_id": "players",
        "sampled_frames": pose["sampled_frames"],
        "eligible_pose_frames": pose["eligible_pose_frames"],
        "inferred_pose_frames": pose["inferred_pose_frames"],
        "player_poses": pose["player_poses"],
        "started_ms": player["started_ms"],
        "finished_ms": player["finished_ms"],
        "duration_ms": player["duration_ms"]
    })
}
