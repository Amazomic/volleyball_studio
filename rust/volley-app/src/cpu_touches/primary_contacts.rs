use super::*;

const PRIMARY_TOUCH_BREAKS_FILE: &str = "touch_detector.json";
pub(super) const PRIMARY_TOUCH_BREAKS_MAX_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) const RALLY_TOUCH_COUNT_BASIS: &str = "confirmed_rally_contacts_v1";

fn confirmed_touch_intervals(mask: &Value) -> Option<Vec<(u64, u64)>> {
    if mask["schema"] != "volley-primary-rally-mask/1" || !mask["fallback_reason"].is_null() {
        return None;
    }
    let intervals: Vec<(u64, u64)> = serde_json::from_value(mask["merged"].clone()).ok()?;
    if intervals.iter().any(|&(start, end)| start > end)
        || intervals.windows(2).any(|pair| pair[0].1 >= pair[1].0)
    {
        return None;
    }
    Some(intervals)
}

pub(crate) fn saved_rally_touch_count(mask: &Value) -> Option<u64> {
    if mask["gameplay_contact_filter_applied"] != true
        || mask["gameplay_contact_filter_version"]
            != crate::inference_full::GAMEPLAY_CONTACT_FILTER_VERSION
    {
        return None;
    }
    let intervals = confirmed_touch_intervals(mask)?;
    let counts: Vec<(u64, u64, u64)> =
        serde_json::from_value(mask["gameplay_contact_counts"].clone()).ok()?;
    let mut by_interval = BTreeMap::new();
    for (start, end, count) in counts {
        if start > end || by_interval.insert((start, end), count).is_some() {
            return None;
        }
    }
    intervals.iter().try_fold(0_u64, |sum, interval| {
        sum.checked_add(*by_interval.get(interval)?)
    })
}

pub(crate) fn confirmed_rally_touch_count(
    mask: &Value,
    break_frames: impl Iterator<Item = i64>,
) -> Result<u64, String> {
    if let Some(count) = saved_rally_touch_count(mask) {
        return Ok(count);
    }
    if mask["gameplay_contact_filter_applied"] == true {
        return Err("Invalid retained rally gameplay contact counts".into());
    }
    let intervals = confirmed_touch_intervals(mask).ok_or("Invalid confirmed rally touch scope")?;
    Ok(break_frames
        .filter_map(|frame| u64::try_from(frame).ok())
        .filter(|&frame| {
            let index = intervals.partition_point(|&(_, end)| end < frame);
            intervals
                .get(index)
                .is_some_and(|&(start, _)| frame >= start)
        })
        .count() as u64)
}

pub(crate) fn trajectory_breaks(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    dimensions: (u32, u32),
    cancel: &AtomicBool,
) -> Result<Vec<volley_core::motion::TrajectoryBreak>, String> {
    trajectory_breaks_report(motion, dimensions, cancel, |_| Ok(()))
}

pub(crate) fn trajectory_breaks_report(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    dimensions: (u32, u32),
    cancel: &AtomicBool,
    mut report: impl FnMut(u64) -> Result<(), String>,
) -> Result<Vec<volley_core::motion::TrajectoryBreak>, String> {
    use volley_core::motion::{trajectory_direction_breaks, BallObservation, DirectionBreakConfig};

    let (width, height) = dimensions;
    if !(64..=16384).contains(&width) || !(64..=16384).contains(&height) {
        return Err("Invalid trajectory analysis video dimensions".into());
    }
    let mut breaks = Vec::new();
    report(0)?;
    for start in (0..motion.points.len()).step_by(CHUNK) {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let end = (start + CHUNK).min(motion.points.len());
        let first = start.saturating_sub(HALO);
        let last = (end + HALO).min(motion.points.len());
        let points = motion.points[first..last]
            .iter()
            .enumerate()
            .filter_map(|(offset, point)| {
                let [x, y] = (*point)?;
                Some(BallObservation {
                    frame: (first + offset) as i64,
                    x: x * width as f64,
                    y: y * height as f64,
                })
            })
            .collect::<Vec<_>>();
        let config = DirectionBreakConfig::default();
        let mut detected = trajectory_direction_breaks(&points, config);
        if height > 1080 {
            let scale = 1080. / f64::from(height);
            let scaled = points
                .iter()
                .map(|p| BallObservation {
                    frame: p.frame,
                    x: p.x * scale,
                    y: p.y * scale,
                })
                .collect::<Vec<_>>();
            let mut frames = detected
                .iter()
                .map(|b| b.frame)
                .collect::<std::collections::BTreeSet<_>>();
            for mut impact in trajectory_direction_breaks(&scaled, config) {
                let f = impact.frame;
                let gap = config.min_separation_frames;
                if !impact.contact_observed
                    || impact.motion.angle < 150.
                    || frames.range(f - gap..=f + gap).next().is_some()
                {
                    continue;
                }
                impact.position = impact.position.map(|p| p / scale);
                impact.motion.speed_before /= scale;
                impact.motion.speed_after /= scale;
                impact.motion.residual /= scale;
                impact.fit_error /= scale;
                frames.insert(f);
                detected.push(impact);
            }
            detected.sort_unstable_by_key(|b| b.frame);
        }
        breaks.extend(
            detected
                .into_iter()
                .filter(|impact| (start as i64..end as i64).contains(&impact.frame)),
        );
        report(breaks.len() as u64)?;
    }
    Ok(breaks)
}

pub(crate) fn publish_primary_touch_breaks(
    folder: &Path,
    impacts: &[volley_core::motion::TrajectoryBreak],
    trajectory_sha: &str,
    dimensions: (u32, u32),
    frames: u64,
) -> Result<String, String> {
    let path = folder.join(PRIMARY_TOUCH_BREAKS_FILE);
    if path.exists() {
        return Err("Primary Touch Detector artifact already exists".into());
    }
    let artifact = json!({
        "trajectory_detector_version":volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION,
        "source_trajectory_sha256":trajectory_sha,
        "width":dimensions.0,"height":dimensions.1,"frames":frames,
        "breaks":impacts
    });
    storage::write_json_atomic(&path, &artifact)
        .map_err(|e| format!("Publish primary Touch Detector: {e:?}"))?;
    Ok(format!(
        "{:x}",
        Sha256::digest(fs::read(path).map_err(|e| e.to_string())?)
    ))
}

pub(crate) fn read_primary_touch_breaks(
    project: &Path,
    replay: &Value,
    width: u32,
    height: u32,
    frames: u64,
) -> Result<Vec<volley_core::motion::TrajectoryBreak>, String> {
    let (folder, evidence) = verified_primary_ball_mask(project, replay)?
        .ok_or("Missing first-phase Touch Detector source")?;

    let checksum = &evidence["mask"]["touch_detector_sha256"];
    if !checksum
        .as_str()
        .is_some_and(volley_core::contracts::sha256)
    {
        return Err(
            "Missing first-phase Touch Detector; run the first analysis phase again".into(),
        );
    }
    let bytes = fs::read(safe_file(
        &folder,
        PRIMARY_TOUCH_BREAKS_FILE,
        PRIMARY_TOUCH_BREAKS_MAX_BYTES,
    )?)
    .map_err(|e| e.to_string())?;
    if *checksum != format!("{:x}", Sha256::digest(&bytes)) {
        return Err("Primary Touch Detector SHA mismatch".into());
    }
    let mut artifact: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let version = &evidence["mask"]["trajectory_detector_version"];
    if !version.as_str().is_some_and(|v| !v.is_empty())
        || artifact["trajectory_detector_version"] != *version
        || artifact["source_trajectory_sha256"]
            != evidence["mask"]["ball_stabilizer"]["trajectory_sha256"]
    {
        return Err(
            "Incompatible first-phase Touch Detector; run the first analysis phase again".into(),
        );
    }
    if artifact["width"] != width
        || artifact["height"] != height
        || !artifact["frames"]
            .as_u64()
            .is_some_and(|count| (frames..=frames + 8).contains(&count))
    {
        return Err("Primary Touch Detector dimensions or frame count mismatch".into());
    }
    let impacts: Vec<volley_core::motion::TrajectoryBreak> =
        serde_json::from_value(artifact["breaks"].take()).map_err(|e| e.to_string())?;
    if impacts
        .windows(2)
        .any(|pair| pair[0].frame >= pair[1].frame)
    {
        return Err("Primary Touch Detector frames out of order".into());
    }
    Ok(impacts)
}
