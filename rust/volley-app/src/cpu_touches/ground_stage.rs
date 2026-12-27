use super::*;

pub(crate) const FILE: &str = "ground_detector.json";
const LIMIT: usize = 30_000;

#[derive(Deserialize)]
struct DetectorInterval {
    start: u64,
    end: u64,
    serve_candidate: Option<u64>,
    player_candidates: Vec<u64>,
    sand: Vec<u64>,
    net: Vec<u64>,
}

#[derive(Default)]
struct DetectorContacts {
    players: BTreeSet<u64>,
    serves: BTreeMap<u64, u64>,
    sand: BTreeSet<u64>,
    net: BTreeSet<u64>,
}

fn detector_contacts(mask: &Value, intervals: &[(u64, u64)]) -> Result<DetectorContacts, String> {
    let events = &mask["rally_events"];
    if events["schema"] != "volley-primary-rally-events/1" {
        return Err("Missing Rally Detector contact list".into());
    }
    let rows: Vec<DetectorInterval> = serde_json::from_value(events["intervals"].clone())
        .map_err(|_| "Invalid Rally Detector contacts")?;
    if rows.len() != intervals.len() {
        return Err("Rally Detector interval count mismatch".into());
    }
    let mut contacts = DetectorContacts::default();
    for (row, &(start, end)) in rows.into_iter().zip(intervals) {
        let inside =
            |frame| start <= frame && frame <= end && row.start <= frame && frame <= row.end;
        if row.start < start || row.start > row.end || row.start > end {
            return Err("Rally Detector boundaries mismatch".into());
        }
        if let Some(frame) = row.serve_candidate {
            if !inside(frame) || contacts.serves.insert(start, frame).is_some() {
                return Err("Invalid Rally Detector serve".into());
            }
        }
        for (frames, set) in [
            (row.sand, &mut contacts.sand),
            (row.net, &mut contacts.net),
            (row.player_candidates, &mut contacts.players),
        ] {
            for frame in frames {
                if !inside(frame) || !set.insert(frame) {
                    return Err("Invalid or duplicate Rally Detector contact".into());
                }
            }
        }
    }
    if !contacts.players.is_disjoint(&contacts.sand)
        || !contacts.players.is_disjoint(&contacts.net)
        || contacts
            .serves
            .values()
            .any(|at| contacts.players.contains(at))
    {
        return Err("Conflicting Rally Detector player contact".into());
    }
    Ok(contacts)
}

pub(crate) struct PrimaryTouchDetection {
    pub(super) serves: BTreeMap<u64, u64>,
    pub(super) net: Vec<volley_core::motion::NetContact>,
    pub(crate) breaks: Vec<volley_core::motion::TrajectoryBreak>,
    pub(crate) contacts: Vec<volley_core::motion::GroundContact>,
    pub(crate) summary: Value,
    pub(crate) trajectory_detector_version: String,
}

pub(crate) fn candidates(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    impacts: &[volley_core::motion::TrajectoryBreak],
    intervals: &[(u64, u64)],
    court: Option<&CourtTransform>,
    width: u32,
    height: u32,
    cancel: &AtomicBool,
) -> Result<Vec<volley_core::motion::GroundContact>, String> {
    let Some(court) = court else {
        return Ok(Vec::new());
    };
    if impacts.is_empty() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for impact in impacts {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let Ok(frame) = u64::try_from(impact.frame) else {
            continue;
        };
        let index = intervals.partition_point(|&(_, end)| end < frame);
        let Some(&(start, end)) = intervals.get(index) else {
            continue;
        };
        if frame < start {
            continue;
        }
        if let Some(contact) = classify_impact(motion, impact, court, width, height, end) {
            if result.len() >= LIMIT {
                return Err("Ground candidate limit exceeded".into());
            }
            result.push(contact);
        }
    }
    let mut used_frames = result
        .iter()
        .map(|c| c.frame)
        .collect::<std::collections::BTreeSet<_>>();
    for &(start, end) in intervals {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let from = impacts.partition_point(|b| b.frame < start as i64);
        let to = impacts.partition_point(|b| b.frame <= end as i64);
        if from >= to {
            continue;
        }
        let impacts = &impacts[from..to];
        let detected = |frame: i64| impacts.binary_search_by_key(&frame, |b| b.frame).is_ok();
        let first = (start as usize).saturating_sub(12).min(motion.points.len());
        let last = (end as usize).saturating_add(31).min(motion.points.len());
        let points = motion.points[first..last]
            .iter()
            .enumerate()
            .filter_map(|(offset, point)| {
                let frame = first + offset;
                let [x, y] = (*point)?;
                Some(volley_core::motion::BallObservation {
                    frame: frame as i64,
                    x: x * f64::from(width),
                    y: y * f64::from(height),
                })
            })
            .collect::<Vec<_>>();
        let terminal = volley_core::motion::terminal_ground_contacts_with_context_at(
            &points,
            court,
            width,
            height,
            end,
            last.saturating_sub(1) as u64,
            detected,
        )
        .into_iter()
        .filter(|contact| {
            let frame = contact.frame as usize;
            let available = |i: usize| motion.points.get(i).is_some_and(Option::is_some);
            let direct = available(frame)
                && (frame.saturating_sub(4)..frame)
                    .filter(|&i| available(i))
                    .count()
                    >= 2;
            let bracketed = !available(frame)
                && (frame.saturating_sub(5)..frame)
                    .filter(|&i| available(i))
                    .count()
                    >= 2
                && (frame + 1..=frame + 4).filter(|&i| available(i)).count() >= 2
                && (frame.saturating_sub(3)..frame).any(available)
                && (frame + 1..=frame + 3).any(available);
            (direct || bracketed) && (frame + 1..=frame + 14).filter(|&i| available(i)).count() >= 2
        });
        for mut contact in volley_core::motion::rolling_ground_contacts_at(
            &points, court, width, height, end, detected,
        )
        .into_iter()
        .chain(terminal)
        .chain(volley_core::motion::terminal_loss_ground_contacts_at(
            &points, court, width, height, end, detected,
        )) {
            if !(start..=end).contains(&contact.frame) {
                continue;
            }
            if let Err(index) = impacts.binary_search_by_key(&(contact.frame as i64), |b| b.frame) {
                let Some(impact) = index
                    .checked_sub(1)
                    .and_then(|i| impacts.get(i))
                    .filter(|b| {
                        b.frame >= start as i64
                            && b.frame + 1 == contact.frame as i64
                            && motion.points[contact.frame as usize].is_none()
                    })
                else {
                    continue;
                };
                contact.frame = impact.frame as u64;
            }
            if result.len() >= LIMIT {
                return Err("Ground candidate limit exceeded".into());
            }
            if used_frames
                .range(contact.frame.saturating_sub(6)..=contact.frame.saturating_add(6))
                .next()
                .is_none()
            {
                used_frames.insert(contact.frame);
                result.push(contact);
            }
        }
        for pair in impacts.windows(2) {
            let first = pair[0].frame as usize;
            let second = pair[1].frame as usize;
            let Some(rebounds) = volley_core::motion::consecutive_floor_rebounds(
                &motion.points,
                court,
                first,
                second,
            ) else {
                continue;
            };
            if pair
                .iter()
                .any(|impact| net_contact(motion, impact, court, width, height).is_some())
            {
                continue;
            }
            for contact in rebounds {
                if used_frames
                    .range(contact.frame.saturating_sub(6)..=contact.frame.saturating_add(6))
                    .next()
                    .is_none()
                {
                    if result.len() >= LIMIT {
                        return Err("Ground candidate limit exceeded".into());
                    }
                    used_frames.insert(contact.frame);
                    result.push(contact);
                }
            }
        }
    }
    result.sort_unstable_by_key(|contact| contact.frame);
    Ok(result)
}

fn classify_impact(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    impact: &volley_core::motion::TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
    end: u64,
) -> Option<volley_core::motion::GroundContact> {
    let first = impact.frame.saturating_sub(32).max(0);
    let last = impact
        .frame
        .saturating_add(60)
        .min(motion.points.len() as i64 - 1);
    let first = first
        .min(*impact.before_frames.first().unwrap_or(&first))
        .max(0);
    let last = last
        .max(*impact.after_frames.last().unwrap_or(&last))
        .min(motion.points.len() as i64 - 1);
    let points = (first..=last)
        .filter_map(|frame| {
            let [x, y] = motion.points.get(usize::try_from(frame).ok()?)?.as_ref()?;
            Some(volley_core::motion::BallObservation {
                frame,
                x: x * f64::from(width),
                y: y * f64::from(height),
            })
        })
        .collect::<Vec<_>>();
    volley_core::motion::classify_ground_contact_with_context(
        &points,
        &points,
        impact,
        court,
        width,
        height,
        (end, last as u64),
    )
}

pub(crate) fn net_contact(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    impact: &volley_core::motion::TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
) -> Option<volley_core::motion::NetContact> {
    classify_net_contact(
        motion,
        impact,
        court,
        width,
        height,
        volley_core::motion::classify_net_deflection,
    )
}

pub(crate) fn net_tape_contact(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    impact: &volley_core::motion::TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
) -> Option<volley_core::motion::NetContact> {
    classify_net_contact(
        motion,
        impact,
        court,
        width,
        height,
        volley_core::motion::classify_net_tape_deflection,
    )
}

fn classify_net_contact(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    impact: &volley_core::motion::TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
    classify: impl FnOnce(
        &[volley_core::motion::BallObservation],
        &volley_core::motion::TrajectoryBreak,
        &CourtTransform,
        u32,
        u32,
    ) -> Option<volley_core::motion::NetContact>,
) -> Option<volley_core::motion::NetContact> {
    let frame = usize::try_from(impact.frame).ok()?;
    let observed = (frame.saturating_sub(10)
        ..=frame
            .saturating_add(10)
            .min(motion.points.len().checked_sub(1)?))
        .filter_map(|index| {
            let [x, y] = motion.points.get(index).copied().flatten()?;
            Some(volley_core::motion::BallObservation {
                frame: index as i64,
                x: x * f64::from(width),
                y: y * f64::from(height),
            })
        })
        .collect::<Vec<_>>();
    classify(&observed, impact, court, width, height)
}

pub(crate) fn reconcile_terminal_net_returns(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    court: &CourtTransform,
    intervals: &[(u64, u64)],
    touches: &[u64],
    detected: impl Fn(u64) -> bool,
    ground: &mut Vec<volley_core::motion::GroundContact>,
    net: &mut Vec<volley_core::motion::NetContact>,
) -> Result<(), String> {
    ground.sort_unstable_by_key(|contact| contact.frame);
    net.sort_unstable_by_key(|contact| contact.frame);
    let mut additional_ground = Vec::new();
    let mut additional_net = Vec::new();
    for &(start, end) in intervals {
        let first = ground.partition_point(|c| c.frame < start);
        let existing_floor = ground.get(first).filter(|c| c.frame <= end);
        let cutoff = existing_floor.map_or(end.saturating_add(1), |c| c.frame);
        let last = touches.partition_point(|&frame| frame < cutoff);
        let Some(touch) = last
            .checked_sub(1)
            .and_then(|i| touches.get(i))
            .copied()
            .filter(|&f| f >= start)
        else {
            continue;
        };
        let Some((contact, floor)) =
            volley_core::motion::terminal_net_return_contacts(&motion.points, court, touch, end)
                .or_else(|| {
                    let floor = existing_floor?;
                    let net = volley_core::motion::terminal_net_contact_with_floor(
                        &motion.points,
                        court,
                        touch,
                        floor,
                    )?;
                    Some((net, floor.clone()))
                })
        else {
            if existing_floor.is_none() && !net.iter().any(|c| touch < c.frame && c.frame <= end) {
                if let Some(contact) = volley_core::motion::terminal_net_contact_without_floor(
                    &motion.points,
                    court,
                    touch,
                    end,
                ) {
                    additional_net.push(contact);
                }
            }
            continue;
        };
        if existing_floor
            .is_some_and(|c| c.frame <= contact.frame || c.frame.abs_diff(floor.frame) > 6)
        {
            continue;
        }
        let floor_frame = existing_floor.map_or(floor.frame, |c| c.frame);
        if touches
            .get(last)
            .is_some_and(|&f| f <= floor.frame.max(floor_frame))
        {
            continue;
        }
        let existing_net = net
            .iter()
            .rev()
            .find(|c| touch < c.frame && c.frame < floor_frame);
        let net_frame = existing_net.map_or(contact.frame, |c| c.frame);
        if floor_frame >= motion.points.len() as u64
            || net.iter().any(|c| c.frame == floor_frame)
            || ((existing_net.is_some() || existing_floor.is_none_or(|c| c.frame != floor.frame))
                && !volley_core::rally_score::failed_net_return(
                    court,
                    &motion.points[net_frame as usize..=floor_frame as usize],
                ))
        {
            continue;
        }
        if existing_net.is_none() {
            additional_net.push(contact);
        }
        if existing_floor.is_none() {
            additional_ground.push(floor);
        }
    }
    if ground.len() + net.len() + additional_ground.len() + additional_net.len() > LIMIT {
        return Err("Surface contact count exceeds limit".into());
    }
    ground.extend(additional_ground.into_iter().filter(|c| detected(c.frame)));
    net.extend(additional_net.into_iter().filter(|c| detected(c.frame)));
    ground.sort_unstable_by_key(|contact| contact.frame);
    net.sort_unstable_by_key(|contact| contact.frame);
    Ok(())
}

pub(crate) fn publish(
    folder: &Path,
    contacts: &[volley_core::motion::GroundContact],
    trajectory_sha: &str,
    dimensions: (u32, u32),
    frames: u64,
    court: Option<&video_edits::CourtSnapshot>,
) -> Result<Value, String> {
    publish_versioned(
        folder,
        contacts,
        trajectory_sha,
        dimensions,
        frames,
        court,
        volley_core::motion::GROUND_DETECTOR_VERSION,
    )
}

fn publish_versioned(
    folder: &Path,
    contacts: &[volley_core::motion::GroundContact],
    trajectory_sha: &str,
    dimensions: (u32, u32),
    frames: u64,
    court: Option<&video_edits::CourtSnapshot>,
    version: &str,
) -> Result<Value, String> {
    let mut summary = json!({
        "schema":"volley-ground-detector/1",
        "version":version,
        "source_trajectory_sha256":trajectory_sha,
        "court_revision":court.map(|c| c.revision.as_str()),
        "calibrated":court.is_some_and(|c| c.transform.is_some()),
        "width":dimensions.0,"height":dimensions.1,"frames":frames,
        "candidate_count":contacts.len(),"file":FILE
    });
    let path = folder.join(FILE);
    if path.exists() {
        return Err("Ground Detector artifact already exists".into());
    }
    storage::write_json_atomic(&path, &json!({"summary":summary,"contacts":contacts}))
        .map_err(|e| format!("Save Ground Detector: {e:?}"))?;
    summary["sha256"] = json!(format!(
        "{:x}",
        Sha256::digest(fs::read(&path).map_err(|e| e.to_string())?)
    ));
    Ok(summary)
}

pub(crate) fn read_contacts(
    mask_folder: &Path,
    primary: &Value,
    frames: u64,
) -> Result<Vec<volley_core::motion::GroundContact>, String> {
    let bytes = fs::read(safe_file(
        mask_folder,
        FILE,
        PRIMARY_TOUCH_BREAKS_MAX_BYTES,
    )?)
    .map_err(|e| e.to_string())?;
    if primary["sha256"] != format!("{:x}", Sha256::digest(&bytes)) {
        return Err("Ground Detector SHA mismatch".into());
    }
    let mut data: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let mut expected = primary.clone();
    expected
        .as_object_mut()
        .ok_or("Invalid Ground Detector summary")?
        .remove("sha256");
    if data["summary"] != expected {
        return Err("Ground Detector summary mismatch".into());
    }
    let rows: Vec<volley_core::motion::GroundContact> =
        serde_json::from_value(data["contacts"].take()).map_err(|e| e.to_string())?;
    if rows.len() > LIMIT
        || primary["candidate_count"] != rows.len()
        || rows.windows(2).any(|w| w[0].frame >= w[1].frame)
        || rows.iter().any(|c| {
            c.frame >= frames
                || !matches!(
                    c.landing.as_str(),
                    "line_uncertain" | "out" | "near_half" | "far_half"
                )
                || c.position
                    .iter()
                    .any(|v| !v.is_finite() || !(-0.5..=1.5).contains(v))
        })
    {
        return Err("Invalid Ground Detector candidates".into());
    }
    Ok(rows)
}

pub(crate) fn prepare_touch_detection(
    state: &AppState,
    req: &TouchRequest,
    stabilized: &StabilizedReplay,
    scope: &PrimaryRallyScope,
    cancel: &AtomicBool,
) -> Result<PrimaryTouchDetection, String> {
    let plan = preparation::plan_for_run(
        state,
        &req.project_id,
        &req.video,
        "native_cpu_replays",
        &req.replay_id,
    )
    .map_err(|e| format!("{e:?}"))?;
    let path = plan
        .ready_path()
        .ok_or("Prepared video unavailable for Ground Detector")?;
    let dim = volley_media::probe(path)?;
    let dimensions = (dim.width, dim.height);
    let court = video_edits::court_snapshot(state, &req.project_id, &req.video)
        .map_err(|e| format!("{e:?}"))?;
    let replay_folder = stabilized
        .project_root
        .join("native_cpu_replays")
        .join(&req.replay_id);
    let replay: Value = serde_json::from_slice(
        &fs::read(safe_file(
            &replay_folder,
            "manifest.json",
            MAX_MANIFEST_BYTES,
        )?)
        .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let mask_folder = stabilized
        .project_root
        .join("native_gpu_runs")
        .join(&scope.ball_job_id);
    let bytes = fs::read(safe_file(
        &mask_folder,
        "rally_mask.json",
        PRIMARY_TOUCH_BREAKS_MAX_BYTES,
    )?)
    .map_err(|e| e.to_string())?;
    if scope.sha256 != format!("{:x}", Sha256::digest(&bytes))
        || replay["player_frame_scope_sha256"] != scope.sha256
        || replay["player_frame_scope_ball_job_id"] != scope.ball_job_id
        || replay["sha256"] != stabilized.source_sha256
    {
        return Err("Ground Detector source lineage mismatch".into());
    }
    let mask: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let mut breaks = read_primary_touch_breaks(
        &stabilized.project_root,
        &replay,
        dim.width,
        dim.height,
        stabilized.frames,
    )?;
    let primary = &mask["mask"]["ground_detector"];
    let revision = json!(court.as_ref().map(|c| c.revision.as_str()));
    let version = primary["version"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or("Missing saved Ground Detector version")?;
    let trajectory_detector_version = mask["mask"]["trajectory_detector_version"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or("Missing saved Touch Detector version")?
        .to_owned();
    let reusable = primary["schema"] == "volley-ground-detector/1"
        && primary["file"] == FILE
        && mask["mask"]["ball_stabilizer"]["algorithm"] == stabilized.algorithm_version
        && primary["court_revision"] == revision
        && primary["source_trajectory_sha256"]
            == mask["mask"]["ball_stabilizer"]["trajectory_sha256"]
        && primary["width"] == dim.width
        && primary["height"] == dim.height
        && primary["frames"] == scope.source_frames
        && primary["calibrated"] == court.as_ref().is_some_and(|c| c.transform.is_some());
    let intervals =
        align_primary_intervals(&scope.intervals, scope.source_frames, stabilized.frames)?;
    if !reusable {
        return Err(
            "Saved Ground Detector evidence does not match the trajectory or court calibration"
                .into(),
        );
    }
    let mut contacts = read_contacts(&mask_folder, primary, scope.source_frames)?;
    contacts.retain(|c| c.frame < stabilized.frames);
    let folder = stabilized
        .project_root
        .join("native_cpu_ball_stabilizer")
        .join(&stabilized.artifact_id);
    let mut summary = publish_versioned(
        &folder,
        &contacts,
        &stabilized.trajectory_sha256,
        dimensions,
        stabilized.frames,
        court.as_ref(),
        version,
    )?;
    summary["primary_reused"] = json!(true);
    summary["primary_breaks_reused"] = json!(true);
    let accepted = detector_contacts(&mask["mask"], &intervals)?;
    contacts.retain(|contact| accepted.sand.contains(&contact.frame));
    let net = breaks
        .iter()
        .filter(|impact| accepted.net.contains(&(impact.frame as u64)))
        .map(|impact| volley_core::motion::NetContact {
            frame: impact.frame as u64,
            position: [
                impact.position[0] / f64::from(dim.width),
                impact.position[1] / f64::from(dim.height),
            ],
        })
        .collect::<Vec<_>>();
    breaks.retain(|impact| accepted.players.contains(&(impact.frame as u64)));
    if breaks.len() != accepted.players.len()
        || net.len() != accepted.net.len()
        || contacts.len() != accepted.sand.len()
    {
        return Err("Saved evidence does not cover Rally Detector contacts".into());
    }
    summary["scoped_candidate_count"] = json!(contacts.len());
    Ok(PrimaryTouchDetection {
        serves: accepted.serves,
        net,
        breaks,
        contacts,
        summary,
        trajectory_detector_version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_damped_rebounds_are_floor_contacts() {
        let court = CourtTransform::new([[0.1, 0.9], [0.2, 0.3], [0.8, 0.3], [0.9, 0.9]]).unwrap();
        let knots = [
            (0, [0.24, 0.23]),
            (12, [0.28, 0.30]),
            (22, [0.30, 0.25]),
            (28, [0.31, 0.24]),
            (32, [0.32, 0.25]),
            (42, [0.35, 0.278]),
            (45, [0.345, 0.265]),
            (56, [0.35, 0.267]),
        ];
        let mut points = vec![None; 130];
        for pair in knots.windows(2) {
            let [(start, a), (end, b)] = [pair[0], pair[1]];
            for (offset, point) in points[start..=end].iter_mut().enumerate() {
                let t = offset as f64 / (end - start) as f64;
                *point = Some(std::array::from_fn(|i| a[i] + t * (b[i] - a[i])));
            }
        }
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            interpolated: vec![false; points.len()],
            points,
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 57,
            observed_frames: 57,
        };
        let cancel = AtomicBool::new(false);
        let run = |motion: &volley_core::ball_interpolation::StabilizedBallMotion| {
            let impacts = [12, 42].map(|frame| {
                let [x, y] = motion.points[frame].unwrap();
                volley_core::motion::TrajectoryBreak {
                    frame: frame as i64,
                    position: [x * 2160.0, y * 3840.0],
                    motion: Default::default(),
                    fit_error: 0.0,
                    before_frames: Vec::new(),
                    after_frames: Vec::new(),
                    contact_observed: true,
                }
            });
            candidates(
                motion,
                &impacts,
                &[(0, 100)],
                Some(&court),
                2160,
                3840,
                &cancel,
            )
            .unwrap()
            .into_iter()
            .map(|contact| contact.frame)
            .collect::<Vec<_>>()
        };
        assert_eq!(run(&motion), [12, 42]);
        motion.interpolated[12..45].fill(true);
        assert_eq!(run(&motion), [12, 42]);
        let tail = motion.points[52];
        motion.points[52] = Some([0.40, 0.21]);
        assert!(run(&motion).is_empty());
        motion.points[52] = tail;
        motion.points[28] = None;
        motion.points[29] = None;
        motion.points[30] = None;
        assert!(run(&motion).is_empty());
    }

    #[test]
    fn detector_contacts_keep_adjacent_events_and_separate_surfaces() {
        let mask = json!({"rally_events":{"schema":"volley-primary-rally-events/1","intervals":[
            {"start":95,"end":234,"serve_candidate":95,"player_candidates":[110,111,144],"net":[150,234],"sand":[234]},
            {"start":55916,"end":56049,"serve_candidate":55916,"player_candidates":[55944,55995],"net":[],"sand":[]}
        ]}});
        let accepted = detector_contacts(&mask, &[(80, 234), (55901, 56049)]).unwrap();
        assert_eq!(
            accepted.players,
            BTreeSet::from([110, 111, 144, 55944, 55995])
        );
        assert_eq!(accepted.serves, BTreeMap::from([(80, 95), (55901, 55916)]));
        assert_eq!(accepted.net, BTreeSet::from([150, 234]));
        assert_eq!(accepted.sand, BTreeSet::from([234]));
    }

    #[test]
    fn tape_impact_is_classified_from_canonical_points_before_player_attribution() {
        let court = CourtTransform::new([[0.10, 0.96], [0.35, 0.30], [0.65, 0.30], [0.90, 0.96]])
            .unwrap()
            .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
            .unwrap();
        let points = (0..=8)
            .map(|i| {
                Some([
                    0.40 + 0.012 * i as f64,
                    [
                        0.300, 0.287, 0.273, 0.259, 0.249, 0.275, 0.274, 0.273, 0.271,
                    ][i],
                ])
            })
            .collect::<Vec<_>>();
        let motion = volley_core::ball_interpolation::StabilizedBallMotion {
            interpolated: vec![false; points.len()],
            points,
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 9,
            observed_frames: 9,
        };
        let impact = volley_core::motion::TrajectoryBreak {
            frame: 4,
            position: [0.448 * 2160.0, 0.249 * 3840.0],
            motion: volley_core::motion::MotionEvidence {
                motion_frame: 4,
                speed_before: 49.0,
                speed_after: 25.0,
                angle: 50.0,
                residual: 40.0,
            },
            fit_error: 4.0,
            before_frames: vec![0, 1, 2, 3],
            after_frames: vec![5, 6, 7, 8],
            contact_observed: true,
        };
        assert_eq!(
            net_tape_contact(&motion, &impact, &court, 2160, 3840)
                .unwrap()
                .frame,
            4
        );
        assert!(candidates(
            &motion,
            &[impact],
            &[(0, 8)],
            Some(&court),
            2160,
            3840,
            &AtomicBool::new(false)
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn terminal_net_return_merges_surfaces_without_overwriting_floor_or_touches() {
        let court = CourtTransform::new([[0.10, 0.96], [0.35, 0.30], [0.65, 0.30], [0.90, 0.96]])
            .unwrap()
            .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
            .unwrap();
        let [a, b] = court.zones().unwrap().ground_divider;
        let floor_y = (a[1] + b[1]) / 2.0;
        let mut points = Vec::new();
        for i in 0..=6 {
            points.push(Some([0.48 + 0.003 * i as f64, 0.31 - 0.009 * i as f64]));
        }
        for i in 1..=5 {
            points.push(Some([0.498 + 0.0004 * i as f64, 0.268 + 0.001 * i as f64]));
        }
        for i in 1..=12 {
            points.push(Some([
                0.50,
                0.273 + (floor_y + 0.02 - 0.273) * i as f64 / 12.0,
            ]));
        }
        for i in 1..=6 {
            points.push(Some([
                0.50 - 0.001 * i as f64,
                floor_y + 0.02 - 0.002 * i as f64,
            ]));
        }
        let mut joined = points.clone();
        joined.extend(points.iter().copied());
        let motion = volley_core::ball_interpolation::StabilizedBallMotion {
            interpolated: vec![false; joined.len()],
            points: joined,
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 60,
            observed_frames: 60,
        };
        let original = volley_core::motion::GroundContact {
            frame: 21,
            position: points[21].unwrap(),
            landing: "far_half".into(),
        };
        let mut ground = vec![original.clone()];
        let mut net = Vec::new();
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 29), (30, 59)],
            &[0, 30],
            |_| false,
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert_eq!(ground, vec![original.clone()]);
        assert!(net.is_empty());
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 29), (30, 59)],
            &[0, 30],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert_eq!(ground[0], original);
        assert_eq!(ground[1].frame, 53);
        assert_eq!(net.iter().map(|c| c.frame).collect::<Vec<_>>(), vec![6, 36]);
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 29), (30, 59)],
            &[0, 30],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert_eq!(ground.len(), 2);
        assert_eq!(net.len(), 2);
        let mut ground = vec![original];
        let mut net = Vec::new();
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 29), (30, 59)],
            &[0, 12, 30, 45],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert_eq!(ground.len(), 1);
        assert!(net.is_empty());
    }
    #[test]
    fn terminal_tape_stall_preserves_independent_floor_without_rebound() {
        let court = CourtTransform::new([[0.08, 0.98], [0.34, 0.30], [0.62, 0.30], [0.91, 0.98]])
            .unwrap()
            .with_net(Some([[0.23, 0.28], [0.71, 0.28]]))
            .unwrap();
        let mut points = (0..15)
            .map(|i| Some([0.70 - 0.0045 * i as f64, 0.54 - 0.015 * i as f64]))
            .collect::<Vec<_>>();
        points.extend((0..7).map(|i| Some([0.632 + 0.0004 * i as f64, 0.305])));
        points.extend((1..=13).map(|i| Some([0.634, 0.305 + 0.007 * i as f64])));
        points.extend([None; 10]);
        let floor = volley_core::motion::GroundContact {
            frame: 34,
            position: [0.634, 0.402],
            landing: "far_half".into(),
        };
        let motion = volley_core::ball_interpolation::StabilizedBallMotion {
            interpolated: vec![false; points.len()],
            points,
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 35,
            observed_frames: 35,
        };
        let mut ground = vec![floor.clone()];
        let mut net = Vec::new();
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 44)],
            &[0],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert_eq!(ground, vec![floor.clone()]);
        assert_eq!(net.len(), 1);
        assert!((14..=16).contains(&net[0].frame));

        let mut crossing = motion.clone();
        crossing.points[18] = Some([0.634, 0.26]);
        let mut net = Vec::new();
        reconcile_terminal_net_returns(
            &crossing,
            &court,
            &[(0, 44)],
            &[0],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert!(net.is_empty());

        let mut net = Vec::new();
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 44)],
            &[0, 25],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert!(net.is_empty());

        let mut ground = Vec::new();
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 44)],
            &[0],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert!(ground.is_empty());
        assert!(net.is_empty());
    }

    #[test]
    fn terminal_mesh_stall_without_floor_retains_only_net_contact() {
        let court = CourtTransform::new([[0.10, 0.96], [0.35, 0.30], [0.65, 0.30], [0.90, 0.96]])
            .unwrap()
            .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
            .unwrap();
        let mut points = (0..=16)
            .map(|i| Some([0.40 + 0.008 * i as f64, 0.35 - 0.005 * i as f64]))
            .collect::<Vec<_>>();
        points.extend([
            Some([0.533, 0.270]),
            Some([0.534, 0.270]),
            Some([0.532, 0.286]),
            Some([0.530, 0.293]),
        ]);
        points.extend([None; 15]);
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            interpolated: vec![false; points.len()],
            points,
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 21,
            observed_frames: 21,
        };
        let mut ground = Vec::new();
        let mut net = Vec::new();
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 35)],
            &[0],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert!(ground.is_empty());
        assert_eq!(net.len(), 1);
        assert!((16..=17).contains(&net[0].frame));
        net.clear();
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 35)],
            &[0, 20],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert!(net.is_empty());
        motion.points[16] = Some([0.528, 0.23]);
        reconcile_terminal_net_returns(
            &motion,
            &court,
            &[(0, 35)],
            &[0],
            |frame| matches!(frame, 6 | 36 | 53 | 14..=17),
            &mut ground,
            &mut net,
        )
        .unwrap();
        assert!(net.is_empty());
    }

    #[test]
    fn short_rally_tail_has_observation_context_after_preliminary_end() {
        let court =
            CourtTransform::new([[0.05, 0.99], [0.33, 0.28], [0.62, 0.28], [0.92, 0.99]]).unwrap();
        let mut points = (0..=15)
            .map(|frame| {
                Some([
                    0.41 + 0.0022 * f64::from(frame),
                    0.35 + 0.0072 * f64::from(frame),
                ])
            })
            .collect::<Vec<_>>();
        let peak = points[15].unwrap();
        for rise in [0.004, 0.020, 0.0245, 0.0245] {
            points.push(Some([peak[0], peak[1] - rise]));
        }
        points.resize(100, None);
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points,
            interpolated: vec![false; 100],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 20,
            observed_frames: 20,
        };
        let run = |motion: &volley_core::ball_interpolation::StabilizedBallMotion| {
            candidates(
                motion,
                &super::super::trajectory_breaks(motion, (3840, 2160), &AtomicBool::new(false))
                    .unwrap(),
                &[(0, 19)],
                Some(&court),
                3840,
                2160,
                &AtomicBool::new(false),
            )
            .unwrap()
        };
        assert!(run(&motion).iter().any(|c| c.frame == 15));
        motion.points[20] = Some([peak[0] + 0.01, peak[1] - 0.04]);
        assert!(run(&motion).is_empty());
    }

    #[test]
    fn stabilized_trajectory_detects_floor_before_player_analysis() {
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: [46., 55., 65., 75., 103., 97., 91., 85., 79.]
                .into_iter()
                .map(|y| Some([0.1, y / 200.]))
                .collect(),
            interpolated: vec![false; 9],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 9,
            observed_frames: 9,
        };
        let impact = volley_core::motion::TrajectoryBreak {
            frame: 4,
            position: [100., 103.],
            motion: Default::default(),
            fit_error: 0.5,
            before_frames: vec![0, 1, 2, 3],
            after_frames: vec![5, 6, 7, 8],
            contact_observed: true,
        };
        let cancel = AtomicBool::new(false);
        let events = candidates(
            &motion,
            std::slice::from_ref(&impact),
            &[(0, 8)],
            Some(&court),
            1000,
            200,
            &cancel,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].landing, "line_uncertain");
        assert_eq!(events[0].frame, 4);
        assert!(candidates(
            &motion,
            std::slice::from_ref(&impact),
            &[(0, 8)],
            None,
            1000,
            200,
            &cancel
        )
        .unwrap()
        .is_empty());
        cancel.store(true, Ordering::Release);
        assert!(candidates(
            &motion,
            &[impact],
            &[(0, 8)],
            Some(&court),
            1000,
            200,
            &cancel
        )
        .is_err());
    }

    #[test]
    fn early_in_court_player_like_rebound_is_not_a_ground_boundary() {
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: [46., 55., 65., 75., 103., 97., 91., 85., 79.]
                .into_iter()
                .map(|y| Some([0.3, y / 200.]))
                .collect(),
            interpolated: vec![false; 9],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 9,
            observed_frames: 9,
        };
        motion.points.resize(100, None);
        motion.interpolated.resize(100, false);
        let impact = volley_core::motion::TrajectoryBreak {
            frame: 4,
            position: [300., 103.],
            motion: Default::default(),
            fit_error: 0.5,
            before_frames: vec![0, 1, 2, 3],
            after_frames: vec![5, 6, 7, 8],
            contact_observed: true,
        };
        let cancel = AtomicBool::new(false);
        let events = candidates(
            &motion,
            std::slice::from_ref(&impact),
            &[(0, 99)],
            Some(&court),
            1000,
            200,
            &cancel,
        )
        .unwrap();
        assert!(
            events.is_empty(),
            "early in-court rebound must not end a rally: {events:?}"
        );
        let near_end = candidates(
            &motion,
            std::slice::from_ref(&impact),
            &[(0, 49)],
            Some(&court),
            1000,
            200,
            &cancel,
        )
        .unwrap();
        assert_eq!(near_end.len(), 1);
        assert_eq!(near_end[0].frame, 4);
        assert_eq!(near_end[0].landing, "near_half");
        let just_too_early = candidates(
            &motion,
            std::slice::from_ref(&impact),
            &[(0, 50)],
            Some(&court),
            1000,
            200,
            &cancel,
        )
        .unwrap();
        assert!(just_too_early.is_empty());
        let outside_scope = candidates(
            &motion,
            std::slice::from_ref(&impact),
            &[(5, 99)],
            Some(&court),
            1000,
            200,
            &cancel,
        )
        .unwrap();
        assert!(outside_scope.is_empty());
        let mut line_impact = impact;
        line_impact.position[0] = 100.;
        for point in motion.points.iter_mut().flatten() {
            point[0] = 0.1;
        }
        let line = candidates(
            &motion,
            std::slice::from_ref(&line_impact),
            &[(0, 99)],
            Some(&court),
            1000,
            200,
            &cancel,
        )
        .unwrap();
        assert_eq!(line[0].landing, "line_uncertain");
        line_impact.contact_observed = false;
        let unobserved_line = candidates(
            &motion,
            &[line_impact],
            &[(0, 99)],
            Some(&court),
            1000,
            200,
            &cancel,
        )
        .unwrap();
        assert!(unobserved_line.is_empty());
    }

    #[test]
    fn rolling_ball_requires_a_touch_break() {
        let court = CourtTransform::new([[0.06, 1.02], [0.34, 0.294], [0.60, 0.288], [0.89, 1.03]])
            .unwrap();
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: vec![None; 240],
            interpolated: vec![false; 240],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 10,
            observed_frames: 10,
        };
        for (frame, x, y) in [
            (40, 0.35, 0.25),
            (41, 0.35, 0.26),
            (42, 0.35, 0.27),
            (43, 0.35, 0.28),
            (44, 0.35, 0.295),
            (56, 0.358, 0.267),
            (57, 0.358, 0.267),
            (58, 0.360, 0.264),
            (63, 0.362, 0.243),
            (64, 0.368, 0.240),
        ] {
            motion.points[frame] = Some([x, y]);
        }
        let cancel = AtomicBool::new(false);
        assert!(
            candidates(&motion, &[], &[(0, 239)], Some(&court), 3840, 2160, &cancel)
                .unwrap()
                .is_empty()
        );
        let contacts = candidates(
            &motion,
            &super::super::trajectory_breaks(&motion, (3840, 2160), &cancel).unwrap(),
            &[(0, 239)],
            Some(&court),
            3840,
            2160,
            &cancel,
        )
        .unwrap();
        assert_eq!(contacts.len(), 1);
        assert!((44..=46).contains(&contacts[0].frame));
        assert!(contacts[0].position[1] > 0.29);
        assert!(
            candidates(&motion, &[], &[(0, 239)], None, 3840, 2160, &cancel)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn weak_terminal_rebound_uses_stabilized_brackets() {
        let court =
            CourtTransform::new([[0.06, 1.02], [0.34, 0.29], [0.60, 0.29], [0.89, 1.03]]).unwrap();
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: vec![None; 60],
            interpolated: vec![false; 60],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 20,
            observed_frames: 16,
        };
        let coords = [
            (0, 0.416, 0.350),
            (2, 0.421, 0.361),
            (3, 0.422, 0.365),
            (4, 0.427, 0.369),
            (5, 0.428, 0.375),
            (6, 0.430, 0.379),
            (7, 0.432, 0.382),
            (8, 0.433, 0.389),
            (9, 0.435, 0.399),
            (10, 0.437, 0.403),
            (11, 0.439, 0.420),
            (12, 0.441, 0.424),
            (13, 0.443, 0.426),
            (14, 0.445, 0.428),
            (15, 0.447, 0.428),
            (16, 0.449, 0.426),
            (17, 0.451, 0.424),
            (18, 0.453, 0.420),
            (19, 0.457, 0.417),
            (50, 0.5, 0.3),
        ];
        for (frame, x, y) in coords {
            motion.points[frame] = Some([x, y]);
        }
        motion.interpolated[13..=16].fill(true);
        let cancel = AtomicBool::new(false);
        let run = |m: &volley_core::ball_interpolation::StabilizedBallMotion| {
            candidates(
                m,
                &super::super::trajectory_breaks(m, (3840, 2160), &cancel).unwrap(),
                &[(0, 35)],
                Some(&court),
                3840,
                2160,
                &cancel,
            )
            .unwrap()
        };
        let hits = run(&motion);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].frame, 15);
        motion.interpolated[17..=19].fill(true);
        assert_eq!(run(&motion), hits);
        motion.interpolated[17..=19].fill(false);
        motion.interpolated[10..=12].fill(true);
        assert_eq!(run(&motion), hits);
    }
    #[test]
    fn short_roll_uses_stabilized_descent_and_tail() {
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: vec![None; 300],
            interpolated: vec![false; 300],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 8,
            observed_frames: 7,
        };
        for frame in 100..=104 {
            motion.points[frame] = Some([0.51, 0.52 + (frame - 100) as f64 * 0.03]);
        }
        motion.interpolated[102] = true;
        motion.points[105] = Some([0.508, 0.644]);
        motion.points[107] = Some([0.505, 0.644]);
        motion.points[170] = Some([0.4, 0.3]);
        let cancel = AtomicBool::new(false);
        let run = |motion: &volley_core::ball_interpolation::StabilizedBallMotion| {
            candidates(
                motion,
                &super::super::trajectory_breaks(motion, (1000, 1000), &cancel).unwrap(),
                &[(0, 239)],
                Some(&court),
                1000,
                1000,
                &cancel,
            )
            .unwrap()
        };
        let contacts = run(&motion);
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].frame, 104);
        motion.interpolated[105] = true;
        motion.interpolated[107] = true;
        assert_eq!(run(&motion), contacts);
        motion.interpolated[105] = false;
        motion.interpolated[107] = false;
        motion.points[110] = Some([0.505, 0.58]);
        assert!(run(&motion).is_empty());
    }

    #[test]
    fn visible_pickup_after_sand_settle_keeps_original_ground_frame() {
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: vec![None; 100],
            interpolated: vec![false; 100],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 41,
            observed_frames: 37,
        };
        for frame in 0..=4 {
            motion.points[frame] = Some([0.51, 0.52 + frame as f64 * 0.03]);
        }
        for frame in 5..=24 {
            motion.points[frame] = Some([0.51 + (frame - 4) as f64 * 0.0003, 0.64]);
        }
        for frame in 25..=40 {
            motion.points[frame] = Some([0.516, 0.64 - (frame - 24) as f64 * 0.02]);
        }
        motion.interpolated[9..13].fill(true);
        let cancel = AtomicBool::new(false);
        let run = |motion: &volley_core::ball_interpolation::StabilizedBallMotion| {
            candidates(
                motion,
                &super::super::trajectory_breaks(motion, (1000, 1000), &cancel).unwrap(),
                &[(0, 99)],
                Some(&court),
                1000,
                1000,
                &cancel,
            )
            .unwrap()
        };
        let contacts = run(&motion);
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].frame, 4);
        motion.interpolated[5..=18].fill(true);
        assert_eq!(run(&motion), contacts);
    }

    #[test]
    fn stage_persists_separate_floor_evidence_and_checksum() {
        let folder = std::env::temp_dir().join(format!("ground-stage-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let contacts = vec![
            volley_core::motion::GroundContact {
                frame: 1412,
                position: [0.28, 0.64],
                landing: "line_uncertain".into(),
            },
            volley_core::motion::GroundContact {
                frame: 1433,
                position: [0.21, 0.67],
                landing: "out".into(),
            },
        ];
        let summary = publish_versioned(
            &folder,
            &contacts,
            &"a".repeat(64),
            (1920, 1080),
            1737,
            None,
            "court_ball_roll_v21",
        )
        .unwrap();
        let bytes = fs::read(folder.join(FILE)).unwrap();
        let artifact: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(summary["sha256"], format!("{:x}", Sha256::digest(&bytes)));
        assert_eq!(summary["source_trajectory_sha256"], "a".repeat(64));
        assert_eq!(summary["candidate_count"], 2);
        assert_eq!(summary["version"], "court_ball_roll_v21");
        assert_eq!(artifact["summary"]["version"], "court_ball_roll_v21");
        let restored: Vec<volley_core::motion::GroundContact> =
            serde_json::from_value(artifact["contacts"].clone()).unwrap();
        assert_eq!(restored, contacts);
        assert!(publish(
            &folder,
            &contacts,
            &"b".repeat(64),
            (1920, 1080),
            1737,
            None
        )
        .is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn distant_out_rebound_uses_stabilized_context_outside_fit_anchors() {
        let court =
            CourtTransform::new([[0.1, 0.9], [0.35, 0.28], [0.6, 0.28], [0.9, 0.9]]).unwrap();
        let mut motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: vec![None; 100],
            interpolated: vec![false; 100],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 60,
            observed_frames: 60,
        };
        for frame in 2..=64 {
            let y = match frame {
                2..=14 => 0.14 + (frame - 2) as f64 * 0.012,
                15..=20 => 0.284 + (frame - 14) as f64 * 0.0015,
                21 => 0.285,
                22..=35 => 0.278 - (frame - 22) as f64 * 0.0045,
                36..=56 => 0.2195 + (frame - 35) as f64 * 0.0034,
                _ => 0.279,
            };
            motion.points[frame] = Some([0.69 - frame.saturating_sub(20) as f64 * 0.0005, y]);
        }
        motion.interpolated[20] = true;
        motion.interpolated[21] = true;
        let impact = volley_core::motion::TrajectoryBreak {
            frame: 20,
            position: [690.0, 293.0],
            motion: Default::default(),
            fit_error: 0.5,
            before_frames: vec![16, 17, 18, 19],
            after_frames: vec![22, 23, 24, 25],
            contact_observed: false,
        };
        let cancel = AtomicBool::new(false);
        let contacts = candidates(
            &motion,
            &[impact],
            &[(0, 99)],
            Some(&court),
            1000,
            1000,
            &cancel,
        )
        .unwrap();
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].frame, 20);
        assert_eq!(contacts[0].landing, "out");
    }
}
