use super::*;

pub(super) fn publish_primary_rally_mask(
    path: &Path,
    status: &mut Value,
    mask: &Value,
    decoded_frames: u64,
) -> Result<(), String> {
    let detected = mask["detected"]
        .as_array()
        .ok_or("GPU rally mask has no detected intervals")?
        .len();
    let merged = mask["merged"]
        .as_array()
        .ok_or("GPU rally mask has no merged intervals")?
        .len();
    let selected = mask["selected_frames"]
        .as_u64()
        .filter(|frames| *frames <= decoded_frames)
        .ok_or("GPU rally mask has invalid selected frame count")?;
    let fallback = mask["fallback_reason"].as_str().unwrap_or("none");
    if status["reused_stages"]["rallies"] != true {
        progress_with_frames(
            path,
            status,
            "Поиск розыгрышей",
            8.0 + 72.0 * 0.3999995,
            Some((decoded_frames, decoded_frames)),
        )?;
    }
    status["gpu_rally_mask"] = mask.clone();
    normalize_rally_touch_count(status);
    status["analysis_frames_processed"] = json!(decoded_frames);
    status["ground_detector"] = mask["ground_detector"].clone();
    save(path, status)?;
    log_event(
        path,
        "Поиск розыгрышей",
        "success",
        &format!(
            "Исходных={detected}, объединённых={merged}, выбранных кадров={selected}/{decoded_frames}, доля для RF-DETR={:.1}%, fallback={fallback}",
            100.0 * selected as f64 / decoded_frames.max(1) as f64,
        ),
    )
}
pub(super) fn parse_primary_rally_scope(
    bytes: &[u8],
    ball_id: &str,
    status: &Value,
) -> Result<(cpu_touches::PrimaryRallyScope, Value), String> {
    let evidence: Value = serde_json::from_slice(bytes)
        .map_err(|_| "Повреждена сохранённая маска розыгрышей первичного анализа")?;
    let mask = &evidence["mask"];
    let frames = mask["source_frame_count"]
        .as_u64()
        .filter(|frames| *frames > 0 && *frames <= 48 * 3600 * 30)
        .ok_or("Некорректная длина первичного анализа розыгрышей")?;
    let intervals: Vec<(u64, u64)> = serde_json::from_value(
        mask.get("rally_intervals")
            .unwrap_or(&mask["merged"])
            .clone(),
    )
    .map_err(|_| "Некорректные границы первичных розыгрышей")?;
    let short_minimum = if matches!(
        mask["ground_boundary_version"].as_str(),
        Some(
            "ground_ends_rally_v6"
                | "ground_ends_rally_v7"
                | "ground_ends_rally_v8"
                | "ground_ends_rally_v9"
                | "ground_ends_rally_v10"
        )
    ) && mask["serve_flight_geometry_available"] == true
    {
        crate::cpu_retrack::ball_track::MIN_CONFIRMED_GROUNDED_RALLY_FRAMES
    } else {
        crate::cpu_retrack::ball_track::MIN_RALLY_FRAMES
    };
    if intervals
        .iter()
        .any(|&(start, end)| start > end || end >= frames || end - start + 1 < short_minimum)
        || intervals.windows(2).any(|pair| pair[0].1 >= pair[1].0)
        || !crate::cpu_retrack::ball_track::movement_filter_supported(
            mask["movement_filter_version"].as_str(),
        )
        || mask["min_rally_seconds"] != 5.0
        || evidence["schema"] != "volley-primary-rally-mask-evidence/1"
        || evidence["ball_job_id"] != ball_id
        || evidence["original_source"] != status["original_source"]
        || evidence["analysis_range"] != status["analysis_range"]
        || evidence["selected_frames"] != mask["selected_frames"]
        || mask["schema"] != "volley-primary-rally-mask/1"
    {
        return Err("Первичные розыгрыши не соответствуют сохранённому GPU-анализу".into());
    }
    Ok((
        cpu_touches::PrimaryRallyScope {
            intervals,
            source_frames: frames,
            ball_job_id: ball_id.to_owned(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
        },
        mask.clone(),
    ))
}

pub(crate) fn load_primary_rally_scope(
    app: &AppState,
    project_id: &str,
    status: &Value,
) -> Result<(cpu_touches::PrimaryRallyScope, Value), String> {
    let ball_id = status["gpu_jobs"]["ball"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or("Сохранённый первичный анализ не содержит VBallNet ID")?;
    let root = projects::project_root(app)
        .join(project_id)
        .join("native_gpu_runs")
        .join(ball_id);
    let file = storage::safe_file(&root, "rally_mask.json", 64 * 1024 * 1024)
        .map_err(|_| "Для этого GPU-анализа нет первичных розыгрышей: повторите первичный анализ с включённым поиском по мячу")?;
    let bytes = fs::read(file).map_err(|e| format!("Чтение первичных розыгрышей: {e}"))?;
    let (scope, mask) = parse_primary_rally_scope(&bytes, ball_id, status)?;
    if !primary_mask_readable(&mask) {
        return Err(
            "Saved first-phase evidence is incomplete or incompatible with the supported format"
                .into(),
        );
    }
    if status["gpu_rally_mask_sha256"]
        .as_str()
        .is_some_and(|sha| sha != scope.sha256)
    {
        return Err("First-phase rally mask changed".into());
    }
    Ok((scope, mask))
}

pub(super) fn require_id(response: &Value, field: &str) -> Result<String, String> {
    response[field]
        .as_str()
        .filter(|value| valid_id(value))
        .map(str::to_owned)
        .ok_or_else(|| format!("Этап не вернул корректный {field}"))
}
