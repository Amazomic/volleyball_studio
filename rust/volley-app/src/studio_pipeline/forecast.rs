use super::*;

fn preview_digest(repo: &Path, file: &str) -> Option<String> {
    type Cache = BTreeMap<PathBuf, (SystemTime, u64, String)>;
    static CACHE: OnceLock<std::sync::Mutex<Cache>> = OnceLock::new();
    let path = repo.join("models").join(file);
    let meta = path.metadata().ok()?;
    let time = meta.modified().ok()?;
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if let Some((saved, size, value)) = cache.get(&path) {
        if *saved == time && *size == meta.len() {
            return Some(value.clone());
        }
    }
    let value = inference_full::model_digest(repo, file).ok()?;
    cache.insert(path, (time, meta.len(), value.clone()));
    Some(value)
}

#[derive(Default)]
struct Reuse {
    video: bool,
    ball: bool,
    trajectory: bool,
    contacts: bool,
    rallies: bool,
    players: bool,
    boxes: bool,
    pose: bool,
    tracking: bool,
    touches: bool,
    published: bool,
    identity: bool,
    spatial: bool,
}

impl Reuse {
    fn hit(&self, id: &str) -> bool {
        match id {
            "video" => self.video,
            "ball" => self.ball,
            "ball_stabilizer" => self.trajectory,
            "touch_detector" => self.contacts,
            "rallies" | "serve_detector" | "net_detector" | "sand_detector"
            | "under_net_detector" | "ball_hold_detector" => self.rallies,
            "players" => self.players,
            "boxes" => self.boxes,
            "pose" => self.pose,
            "tracking" => self.tracking,
            "touches" => self.touches,
            "rally_score" | "publish" => self.published,
            "identity" => self.identity,
            "spatial_reconstruction" => self.spatial,
            _ => false,
        }
    }
}

fn estimate(app: &AppState, mut request: StartRequest, changed: &Value) -> Result<Reuse, ApiError> {
    let id = &request.project_id;
    let video = &request.video;
    let path = projects::canonical_source(app, video)?;
    let (bytes, mtime_ns) =
        crate::inference_stream::source_stamp(&path).map_err(storage::bad_request)?;
    request.analysis_range = crate::video_edits::analysis_range(app, id, video)?;
    let proof = if app.writes_enabled {
        volley_media::preparation::source_provenance_cached(&path, &app.data_root)
    } else {
        volley_media::preparation::source_provenance(&path)
    }
    .map_err(storage::bad_request)?;
    let court = crate::video_edits::court_snapshot(app, id, video)?.map(|c| c.revision);
    let mut status = json!({"source_identity":{"bytes":bytes,"mtime_ns":mtime_ns},"original_source":proof,
        "analysis_range":request.analysis_range,"court_revision":court,"profile":{"gpu":request.gpu,"post":request.post}});
    if matches!(request.baseline, Some(AnalysisBaseline::Fresh)) {
        return Ok(Reuse {
            video: reusable_versions(app, &request, &status).video,
            ..Default::default()
        });
    }
    stage_files::record_with(&app.repository_root, &request.gpu, &mut status, |file| {
        preview_digest(&app.repository_root, file)
    });
    status["project_changed_stages"] = changed.clone();
    let versions = reusable_versions(app, &request, &status);
    if let Some(saved) = versions.gpu.as_ref() {
        let full = versions.full.is_some();
        let (tracking, touches, published) = if full {
            (true, true, true)
        } else {
            let (t, c, r) = cached_cpu(app, &request, &status, saved);
            (t.is_some(), c.is_some(), r.is_some())
        };
        let (boxes, pose) = if tracking {
            (true, true)
        } else {
            let crops = cached_crops(app, &request, &status, saved);
            (crops.has_plan(), crops.has_pose())
        };
        let spatial = published
            && stage_files::matches_stage(saved, &status, "spatial_reconstruction")
            && saved["spatial_reconstruction"]["coordinates_state"] == "ready"
            && crate::video_edits::spatial_snapshot(app, id, video)?.is_some_and(|s| {
                saved["spatial_reconstruction"]["calibration_revision"] == s.revision
            });
        return Ok(Reuse {
            video: versions.video,
            ball: true,
            trajectory: true,
            contacts: true,
            rallies: true,
            players: true,
            boxes,
            pose,
            tracking,
            touches,
            published,
            identity: full,
            spatial,
        });
    }
    let mut result = Reuse {
        video: versions.video,
        ..Default::default()
    };
    if let Some(cache) = cached_ball(app, &request, &status, versions.ball.as_ref()) {
        let folder = projects::project_root(app)
            .join(id)
            .join("native_gpu_runs")
            .join(cache.job);
        result.ball = storage::safe_file(&folder, "detections.jsonl", u64::MAX).is_ok();
        result.trajectory = result.ball && cache.mask_sha.is_some();
        result.contacts = result.trajectory && cache.touches;
        result.rallies = result.contacts && cache.rallies.is_some();
    }
    Ok(result)
}

fn summary(rows: &[Reuse], pose_enabled: bool) -> Value {
    let mut stages = json!({});
    for &(id, _, _) in stage_files::GRAPH {
        if id == "pose" && !pose_enabled {
            continue;
        }
        let action = if rows.iter().all(|row| row.hit(id)) {
            "reuse"
        } else {
            "compute"
        };
        stages[id] = json!({"action":action});
    }
    json!({"stages":stages,"videos":rows.len()})
}

pub(crate) async fn preview(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<StartRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    storage::project_id(&request.project_id)?;
    storage::video_name(&request.video)?;
    validate_start_profile(&request)?;
    if request.mode != PipelineMode::Full || request.baseline.is_none() {
        return Err(storage::bad_request("Missing analysis baseline"));
    }
    let project = projects::existing_project(&app, &request.project_id)?;
    let videos = queue_video_order(&project, &request.video)?;
    validate_queue_profiles(&request, &videos, videos.len() > 1)?;
    tokio::task::spawn_blocking(move || {
        let changed = if matches!(request.baseline, Some(AnalysisBaseline::Launch(_))) {
            stage_files::project_changes(&folder(&app, &request.project_id, false)?, &request)?
        } else {
            json!([])
        };
        let mut rows = Vec::new();
        for video in videos {
            rows.push(estimate(&app, request.scoped_to_video(&video), &changed)?);
        }
        Ok(Json(summary(&rows, request.gpu.pose_enabled)))
    })
    .await
    .map_err(|e| storage::internal(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pose_changes_do_not_invalidate_saved_rosters() {
        let cached = Reuse {
            boxes: true,
            ..Default::default()
        };
        assert!(cached.hit("boxes"));
        assert!(!cached.hit("pose"));
        assert!(!cached.hit("tracking"));
    }

    #[test]
    fn forecast_requires_reuse_for_the_whole_project() {
        let fresh = summary(&[Reuse::default()], false);
        assert!(fresh["stages"].get("pose").is_none());
        assert_eq!(fresh["stages"]["ball"]["action"], "compute");
        let prepared = Reuse {
            video: true,
            ..Default::default()
        };
        assert_eq!(
            summary(std::slice::from_ref(&prepared), false)["stages"]["video"]["action"],
            "reuse"
        );
        assert_eq!(
            summary(&[prepared, Reuse::default()], false)["stages"]["video"]["action"],
            "compute"
        );
        let grouped = summary(
            &[
                Reuse {
                    ball: true,
                    trajectory: true,
                    ..Default::default()
                },
                Reuse {
                    ball: true,
                    ..Default::default()
                },
            ],
            true,
        );
        assert_eq!(grouped["stages"]["ball"]["action"], "reuse");
        assert_eq!(grouped["stages"]["ball_stabilizer"]["action"], "compute");
        assert!(grouped["stages"]
            .as_object()
            .unwrap()
            .values()
            .all(|stage| matches!(stage["action"].as_str(), Some("reuse" | "compute"))));
    }
}
