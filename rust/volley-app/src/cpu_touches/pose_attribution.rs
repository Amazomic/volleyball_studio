use super::*;

#[cfg(test)]
pub(super) fn pose_frames(
    root: &Path,
    fusion: &str,
    frames: &[TouchFrame],
) -> Result<Vec<PoseFrame>, String> {
    pose_frames_policy(root, fusion, frames, None, &BTreeMap::new())
}

pub(super) fn pose_frames_policy(
    root: &Path,
    fusion: &str,
    frames: &[TouchFrame],
    interpolation: Option<bool>,
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
) -> Result<Vec<PoseFrame>, String> {
    let Some(first) = frames.first() else {
        return Ok(Vec::new());
    };
    let Some(last) = frames.last() else {
        return Ok(Vec::new());
    };
    let mut values: Vec<Value> = frames
        .iter()
        .map(|frame| {
            json!({
                "frame":frame.frame_index,
                "players":frame.players.iter().map(|player| {
                    let mut row = json!({"id":player.track_id,"box":player.bbox_xyxy_norm});
                    if let Some(poses) = refined.get(&frame.frame_index) {
                        if let Some(pose) = poses.iter().find(|pose| pose.track_id == player.track_id) {
                            row["pose"] = json!(pose.keypoints);
                            row["pose_source"] = json!(crate::cpu_retrack::POSE_REFINEMENT_POLICY);
                        } else {
                            row["visible_regions"] = json!([]);
                        }
                    }
                    row
                }).collect::<Vec<_>>()
            })
        })
        .collect();
    if !native_preview_pose::enrich_continuous_policy(
        root,
        fusion,
        first.frame_index,
        last.frame_index + 1,
        &mut values,
        interpolation,
    )? && refined.is_empty()
    {
        return Err("Для выбранного режима необходим сохранённый анализ позы".into());
    }
    Ok(values
        .into_iter()
        .filter_map(|frame| {
            let frame_index = frame["frame"].as_u64()?;
            let players: Vec<PosePlayer> = frame["players"]
                .as_array()?
                .iter()
                .filter_map(|player| {
                    Some(PosePlayer {
                        track_id: player["id"].as_u64()?,
                        keypoints: serde_json::from_value(player.get("pose")?.clone()).ok()?,
                        interpolated: player["pose_interpolated"] == true,
                    })
                })
                .collect();
            (!players.is_empty()).then_some(PoseFrame {
                frame_index,
                players,
            })
        })
        .collect())
}

/// RTMPose is read from the same saved GPU fusion as the selected CPU replay.
/// A single-frame pose overlap cannot promote a candidate to a real Touch:
/// require same-Track-ID body intersection before/at/after a motion-gated hit.
#[cfg(test)]
pub(super) fn refine_pose_events(
    events: &mut Vec<PhysicalTouchCandidate>,
    frames: &[TouchFrame],
    video_width: u32,
    video_height: u32,
    project_root: &Path,
    fusion_id: &str,
    settings: TouchSettings,
) -> Result<(), String> {
    refine_pose_events_policy(
        events,
        frames,
        (video_width, video_height),
        project_root,
        fusion_id,
        settings,
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
        None,
    )
}

pub(super) fn overhead_contact_contradicted(
    pose: &PosePlayer,
    ball_y: f64,
    radius: f64,
    height: f64,
    confidence: f64,
) -> bool {
    if pose.interpolated || height <= 0.0 {
        return false;
    }
    let p = &pose.keypoints;
    [0, 5, 6, 7, 8, 9, 10].iter().all(|&i| {
        p[i].iter()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            && p[i][2] >= confidence
    }) && ball_y + radius < p[0][1] - height * 0.08
        && p[7][1] >= p[5][1]
        && p[9][1] >= p[5][1]
        && p[8][1] >= p[6][1]
        && p[10][1] >= p[6][1]
}

#[derive(Clone)]
pub(super) struct OccludedTouchTrack {
    pub(super) track_id: u64,
    pub(super) full: [f64; 4],
    pub(super) visible: Vec<[f64; 4]>,
    pub(super) fronts: Vec<u64>,
}

pub(super) type OccludedTouchFrames = BTreeMap<u64, Vec<OccludedTouchTrack>>;

#[expect(clippy::too_many_arguments)]
fn visible_rear_contact(
    event: &PhysicalTouchCandidate,
    frame: &TouchFrame,
    pose_frames: &BTreeMap<u64, Vec<PosePlayer>>,
    occluded: &OccludedTouchFrames,
    dimensions: (u32, u32),
    radius: f64,
    confidence: f64,
    eligible: Option<&[u64]>,
) -> Option<u64> {
    let front_id = event.provisional_track_id?;
    let front = frame.players.iter().find(|p| p.track_id == front_id)?;
    let measured = pose_frames.get(&event.frame_index)?;
    let front_pose = measured.iter().find(|p| p.track_id == front_id)?;
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let front_height = front.bbox_xyxy_norm[3] - front.bbox_xyxy_norm[1];
    if !overhead_contact_contradicted(
        front_pose,
        event.ball_y_px / h,
        radius / h,
        front_height,
        confidence,
    ) {
        return None;
    }
    let head_y = front_pose.keypoints[0][1];
    let mut candidates = occluded.get(&event.frame_index)?.iter().filter(|rear| {
        if !rear.fronts.contains(&front_id)
            || eligible.is_some_and(|ids| !ids.contains(&rear.track_id))
            || !frame.players.iter().any(|p| p.track_id == rear.track_id)
        {
            return false;
        }
        let full = rear.full;
        let height = (full[3] - full[1]) * h;
        if !full
            .iter()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            || height < 26.0
            || radius <= 0.0
            || radius > height * 0.20
        {
            return false;
        }
        let exposed_near_ball = rear.visible.iter().any(|r| {
            let dx = (r[0] * w - event.ball_x_px)
                .max(event.ball_x_px - r[2] * w)
                .max(0.0);
            let dy = (r[1] * h - event.ball_y_px)
                .max(event.ball_y_px - r[3] * h)
                .max(0.0);
            r[1] < head_y - 0.08 * front_height
                && (r[3] - r[1]) * h >= 0.15 * height
                && dx.hypot(dy) <= radius + 0.30 * height
                && event.ball_y_px <= r[3] * h
        });
        if !exposed_near_ball {
            return false;
        }
        let nearby_pose = |before: bool| {
            let at = event.frame_index;
            pose_frames
                .range(at.saturating_sub(3)..=at.saturating_add(3))
                .any(|(&f, poses)| {
                    (if before { f < at } else { f > at })
                        && poses.iter().any(|p| {
                            p.track_id == rear.track_id
                                && !p.interpolated
                                && p.keypoints[..7]
                                    .iter()
                                    .filter(|k| {
                                        k.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                                            && k[2] >= confidence
                                            && k[1] < head_y - 0.08 * front_height
                                            && k[0] >= full[0] - 0.01
                                            && k[0] <= full[2] + 0.01
                                    })
                                    .count()
                                    >= 2
                        })
                })
        };
        nearby_pose(true) && nearby_pose(false)
    });
    let selected = candidates.next()?.track_id;
    candidates.next().is_none().then_some(selected)
}

fn nearby_event_ball_radius(
    event: &PhysicalTouchCandidate,
    frames: &[TouchFrame],
    dimensions: (u32, u32),
    settings: TouchSettings,
) -> Option<f64> {
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    frames
        .iter()
        .filter(|f| f.frame_index.abs_diff(event.frame_index) <= 2)
        .filter_map(|f| {
            let b = f
                .selected_ball
                .as_ref()
                .filter(|b| b.passes_ball_score(settings.min_ball_score))?;
            let [x1, y1, x2, y2] = b.bbox_xyxy_norm;
            let radius = ((x2 - x1) * w + (y2 - y1) * h) * 0.25;
            let d = ((x1 + x2) * w * 0.5 - event.ball_x_px)
                .hypot((y1 + y2) * h * 0.5 - event.ball_y_px);
            (radius > 0.0
                && d <= radius + 2.0 * event.speed_before_px_frame.max(event.speed_after_px_frame))
            .then_some((d, radius))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|v| v.1)
}

pub(super) fn resolve_overhead_occlusion(
    events: &mut [PhysicalTouchCandidate],
    frames: &[TouchFrame],
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
    occluded: &OccludedTouchFrames,
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: &BTreeMap<u64, Vec<u64>>,
) {
    let h = f64::from(dimensions.1);
    for event in events {
        if !event.physical_motion_supported
            || event.body_contact_supported
            || event.inferred_body_reach_supported
            || event.ball_occluded_at_contact
        {
            continue;
        }
        let Some(id) = event.provisional_track_id else {
            continue;
        };
        let Some(frame) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
            continue;
        };
        let Some(front) = frame.players.iter().find(|p| p.track_id == id) else {
            continue;
        };
        let Some(pose) = refined
            .get(&event.frame_index)
            .and_then(|poses| poses.iter().find(|p| p.track_id == id))
        else {
            continue;
        };
        let Some(radius) = nearby_event_ball_radius(event, frames, dimensions, settings) else {
            continue;
        };
        if !overhead_contact_contradicted(
            pose,
            event.ball_y_px / h,
            radius / h,
            front.bbox_xyxy_norm[3] - front.bbox_xyxy_norm[1],
            settings.pose_min_confidence,
        ) {
            continue;
        }
        let selected = visible_rear_contact(
            event,
            frame,
            refined,
            occluded,
            dimensions,
            radius,
            settings.pose_min_confidence,
            eligible.get(&event.frame_index).map(Vec::as_slice),
        );
        event.provisional_track_id = selected;
        event.action_prediction = None;
        event.court = None;
        event.contact_landmark = None;
        event.contact_pose_sample_frame = None;
    }
}

pub(super) fn refine_motion_linked_overhead(
    events: &mut [PhysicalTouchCandidate],
    frames: &[TouchFrame],
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
    dimensions: (u32, u32),
    settings: TouchSettings,
) {
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let poses = refined
        .iter()
        .map(|(&frame_index, players)| PoseFrame {
            frame_index,
            players: players.clone(),
        })
        .collect::<Vec<_>>();
    for event in events {
        if !event.physical_motion_supported
            || event.ball_occluded_at_contact
            || event.direction_change_deg < 45.0
            || event.velocity_residual_px_frame < 12.0
        {
            continue;
        }
        let Some(id) = event.provisional_track_id else {
            continue;
        };
        let Some(frame) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
            continue;
        };
        let Some(player) = frame.players.iter().find(|p| p.track_id == id) else {
            continue;
        };
        let Some(pose) = refined
            .get(&event.frame_index)
            .and_then(|ps| ps.iter().find(|p| p.track_id == id && !p.interpolated))
        else {
            continue;
        };
        let Some(radius) = nearby_event_ball_radius(event, frames, dimensions, settings) else {
            continue;
        };
        let bbox = player.bbox_xyxy_norm;
        let geometry = event.action_prediction.clone().or_else(|| {
            volley_core::action_prediction::predict(
                volley_core::action_prediction::PositionEvidence {
                    ball_y_px: event.ball_y_px,
                    ball_radius_px: radius,
                    player_bbox_px: [bbox[0] * w, bbox[1] * h, bbox[2] * w, bbox[3] * h],
                    standing_height_px: (bbox[3] - bbox[1]) * h,
                    touch_score: event.probability,
                    track_score: player.score,
                    context: volley_core::action_prediction::CourtContext::Unavailable,
                },
            )
        });
        let Some(geometry) = geometry else {
            continue;
        };
        let evidence = volley_core::pose_classification::PoseEvidence {
            keypoints: pose.keypoints,
            ball_x_norm: event.ball_x_px / w,
            ball_y_norm: event.ball_y_px / h,
            video_width: w,
            video_height: h,
            player_bbox_norm: bbox,
        };
        if let Some(prediction) =
            refine_observed_overhead_motion(&poses, event.frame_index, id, &evidence, &geometry)
        {
            event.action_prediction = Some(prediction);
        }
    }
}

pub(super) fn resolve_nearest_occluded_track(
    events: &mut [PhysicalTouchCandidate],
    frames: &[TouchFrame],
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
    occluded: &OccludedTouchFrames,
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: &BTreeMap<u64, Vec<u64>>,
) {
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    for event in events {
        if !event.physical_motion_supported
            || event.body_contact_supported
            || event.inferred_body_reach_supported
            || event.ball_occluded_at_contact
            || event.direction_change_deg < 75.0
            || event.velocity_residual_px_frame < 18.0
        {
            continue;
        }
        let Some(frame) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
            continue;
        };
        let Some(rears) = occluded.get(&event.frame_index) else {
            continue;
        };
        let Some(radius) = nearby_event_ball_radius(event, frames, dimensions, settings) else {
            continue;
        };
        let point = [event.ball_x_px, event.ball_y_px];
        let gap = |bbox: [f64; 4]| {
            (bbox[0] * w - point[0])
                .max(point[0] - bbox[2] * w)
                .max(0.0)
        };
        let plausible = |bbox: [f64; 4]| {
            let height = (bbox[3] - bbox[1]) * h;
            height >= 26.0
                && radius > 0.0
                && radius <= height * 0.20
                && point[1] <= bbox[1] * h + 0.25 * height
                && bbox[1] * h - point[1] <= radius + 0.45 * height
        };
        let measured = refined.get(&event.frame_index);
        let mut candidates = rears.iter().filter(|rear| {
            if event
                .provisional_track_id
                .is_some_and(|id| id != rear.track_id && !rear.fronts.contains(&id))
                || eligible
                    .get(&event.frame_index)
                    .is_some_and(|ids| !ids.contains(&rear.track_id))
                || !frame.players.iter().any(|p| p.track_id == rear.track_id)
                || !plausible(rear.full)
                || gap(rear.full) > radius
            {
                return false;
            }
            let at = event.frame_index;
            let support = |before: bool| {
                refined
                    .range(at.saturating_sub(15)..=at.saturating_add(15))
                    .any(|(&f, poses)| {
                        (if before { f < at } else { f > at })
                            && poses.iter().any(|p| {
                                p.track_id == rear.track_id
                                    && !p.interpolated
                                    && p.keypoints[..7]
                                        .iter()
                                        .filter(|q| {
                                            q[2] >= settings.pose_min_confidence
                                                && q.iter().all(|v| {
                                                    v.is_finite() && (0.0..=1.0).contains(v)
                                                })
                                                && q[0] >= rear.full[0] - 0.02
                                                && q[0] <= rear.full[2] + 0.02
                                        })
                                        .count()
                                        >= 2
                            })
                    })
            };
            if !support(true) || !support(false) {
                return false;
            }
            !frame
                .players
                .iter()
                .filter(|p| p.track_id != rear.track_id)
                .any(|other| {
                    let bbox = other.bbox_xyxy_norm;
                    let height = (bbox[3] - bbox[1]) * h;
                    let direct = measured
                        .and_then(|ps| {
                            ps.iter()
                                .find(|p| p.track_id == other.track_id && !p.interpolated)
                        })
                        .and_then(|p| {
                            volley_core::pose_contact::sampled_body_contact(
                                p.keypoints,
                                point,
                                (w, h),
                                height,
                                radius,
                                settings.pose_min_confidence,
                                settings.pose_max_distance,
                            )
                        })
                        .is_some();
                    direct || (plausible(bbox) && gap(bbox) <= gap(rear.full) + 0.5 * radius)
                })
        });
        let Some(candidate) = candidates.next() else {
            continue;
        };
        if candidates.next().is_some() || event.provisional_track_id == Some(candidate.track_id) {
            continue;
        }
        event.provisional_track_id = Some(candidate.track_id);
        event.action_prediction = None;
        event.court = None;
        event.contact_landmark = None;
        event.contact_pose_sample_frame = None;
    }
}

pub(super) fn finalize_contact_type(
    event: &mut PhysicalTouchCandidate,
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    dimensions: (u32, u32),
    settings: TouchSettings,
) {
    use volley_core::action_prediction::{self, ActionKind, CourtContext, PositionEvidence};
    use volley_core::pose_classification::PoseEvidence;

    let prior = event.action_prediction.take();
    if !event.physical_motion_supported {
        return;
    }
    let Some(id) = event.provisional_track_id else {
        return;
    };
    let Some(row) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
        return;
    };
    let Some(player) = row.players.iter().find(|p| p.track_id == id) else {
        return;
    };
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let bbox = player.bbox_xyxy_norm;
    let evidence = PoseEvidence {
        keypoints: [[0.0; 3]; 17],
        ball_x_norm: event.ball_x_px / w,
        ball_y_norm: event.ball_y_px / h,
        video_width: w,
        video_height: h,
        player_bbox_norm: bbox,
    };
    if let Some(contextual) = prior
        .as_ref()
        .filter(|p| matches!(p.kind, ActionKind::Serve | ActionKind::Block))
    {
        event.action_prediction =
            refine_observed_pose_motion(poses, event.frame_index, id, &evidence, contextual);
        return;
    }
    let radius = row
        .selected_ball
        .as_ref()
        .filter(|b| b.is_trajectory_point())
        .map(|b| {
            let [x1, y1, x2, y2] = b.bbox_xyxy_norm;
            ((x2 - x1) * w + (y2 - y1) * h) * 0.25
        })
        .or_else(|| nearby_event_ball_radius(event, frames, dimensions, settings));
    let geometry = radius
        .and_then(|radius| {
            action_prediction::predict(PositionEvidence {
                ball_y_px: event.ball_y_px,
                ball_radius_px: radius,
                player_bbox_px: [bbox[0] * w, bbox[1] * h, bbox[2] * w, bbox[3] * h],
                standing_height_px: (bbox[3] - bbox[1]) * h,
                touch_score: event.probability,
                track_score: player.score,
                context: CourtContext::Unavailable,
            })
        })
        .or(prior);
    if let Some(geometry) = geometry {
        event.action_prediction =
            refine_observed_pose_motion(poses, event.frame_index, id, &evidence, &geometry);
    }
}
#[expect(clippy::too_many_arguments)]
pub(super) fn resolve_motion_attribution(
    event: &PhysicalTouchCandidate,
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: &[u64],
    court: Option<&CourtTransform>,
    prior: Option<(u64, CourtSide)>,
) -> PhysicalTouchCandidate {
    let mut resolved = event.clone();
    let constrained = court.and_then(|calibration| {
        court_touch::incoming_attribution_tracks(
            event,
            frames,
            calibration,
            eligible,
            dimensions,
            settings,
            prior,
        )
    });
    let resolve = |ids: &[u64]| {
        volley_core::touch_pipeline::resolve_touch_player(
            event,
            frames,
            poses,
            dimensions,
            settings,
            Some(ids),
        )
    };
    let Some(track) = constrained
        .as_deref()
        .and_then(resolve)
        .or_else(|| resolve(eligible))
    else {
        return resolved;
    };
    if event.provisional_track_id == Some(track) {
        return resolved;
    }
    let Some(frame) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
        return resolved;
    };
    let (width, height) = dimensions;
    resolved.provisional_track_id = Some(track);
    resolved.body_contact_supported = false;
    resolved.contact_landmark = None;
    resolved.contact_pose_sample_frame = None;
    resolved.inferred_body_reach_supported = false;
    resolved.action_prediction = None;
    resolved.court = None;
    if event.ball_occluded_at_contact {
        resolved.provisional_track_id = None;
        let confirmed =
            nearby_event_ball_radius(event, frames, dimensions, settings).is_some_and(|radius| {
                volley_core::touch_pipeline::refine_occluded_touch(
                    &mut resolved,
                    frames,
                    poses,
                    dimensions,
                    settings,
                    Some(&[track]),
                    radius,
                )
            });
        if !confirmed {
            return event.clone();
        }
    } else {
        attach_touch_source_evidence(
            std::slice::from_mut(&mut resolved),
            frames,
            width,
            height,
            settings.max_reach_ratio,
            |_, id| id == track,
        );
        let geometry = resolved.action_prediction.take();
        if let Some((evidence, landmark, sample)) =
            pose_contact_at_frame(frames, poses, frame, track, width, height, settings)
                .map(|(e, p)| (e, p, None))
                .or_else(|| {
                    pose_contact_from_nearby_sample(
                        frames, poses, frame, track, width, height, settings,
                    )
                    .map(|(e, p, s)| (e, p, Some(s)))
                })
        {
            resolved.body_contact_supported = true;
            resolved.contact_landmark = Some(landmark);
            resolved.contact_pose_sample_frame = sample;
            resolved.action_prediction = geometry.as_ref().and_then(|g| {
                volley_core::touch_pipeline::refine_contact_pose_motion(
                    poses,
                    event.frame_index,
                    sample,
                    track,
                    &evidence,
                    g,
                )
            });
        }
    }
    if let Some(calibration) = court {
        court_touch::annotate(std::slice::from_mut(&mut resolved), frames, calibration);
    }
    resolved
}

#[expect(clippy::too_many_arguments)]
pub(super) fn refine_pose_events_policy(
    events: &mut Vec<PhysicalTouchCandidate>,
    frames: &[TouchFrame],
    dimensions: (u32, u32),
    project_root: &Path,
    fusion_id: &str,
    settings: TouchSettings,
    interpolation: Option<bool>,
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
    eligible_tracks: &BTreeMap<u64, Vec<u64>>,
    court: Option<&CourtTransform>,
) -> Result<(), String> {
    let (video_width, video_height) = dimensions;
    if events.is_empty() || frames.is_empty() {
        return Ok(());
    }
    if refined.is_empty() && native_preview_pose::source_info(project_root, fusion_id)?.is_none() {
        if settings.require_pose {
            return Err("Для выбранного режима необходим сохранённый анализ позы".into());
        }
        return Ok(());
    }
    let poses = pose_frames_policy(project_root, fusion_id, frames, interpolation, refined)?;
    let first = frames[0].frame_index;
    let mut supported = vec![false; events.len()];
    for (index, event) in events.iter_mut().enumerate() {
        if !event.physical_motion_supported {
            continue;
        }
        let original_track_id = event.provisional_track_id;
        let Some(frame) = event
            .frame_index
            .checked_sub(first)
            .and_then(|offset| frames.get(usize::try_from(offset).ok()?))
            .filter(|frame| frame.frame_index == event.frame_index)
        else {
            continue;
        };
        if event.ball_occluded_at_contact && event.provisional_track_id.is_none() {
            if let Some(radius) = nearby_event_ball_radius(event, frames, dimensions, settings) {
                supported[index] = volley_core::touch_pipeline::refine_occluded_touch(
                    event,
                    frames,
                    &poses,
                    dimensions,
                    settings,
                    eligible_tracks.get(&frame.frame_index).map(Vec::as_slice),
                    radius,
                );
            }
            continue;
        }
        let Some(ball) = frame
            .selected_ball
            .as_ref()
            .filter(|ball| ball.is_trajectory_point())
        else {
            continue;
        };
        let w = video_width as f64;
        let h = video_height as f64;
        let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
        let center = [(x1 + x2) * 0.5 * w, (y1 + y2) * 0.5 * h];
        let radius = ((x2 - x1) * w + (y2 - y1) * h) * 0.25;
        // A stored event may not borrow a different ball's location.
        let inside_observed_box = (x1 * w..=x2 * w).contains(&event.ball_x_px)
            && (y1 * h..=y2 * h).contains(&event.ball_y_px);
        if !inside_observed_box
            && (event.ball_x_px - center[0]).hypot(event.ball_y_px - center[1]) > radius.max(2.0)
        {
            continue;
        }
        let contact = frame
            .players
            .iter()
            .filter(|player| {
                eligible_tracks
                    .get(&event.frame_index)
                    .is_none_or(|ids| ids.contains(&player.track_id))
            })
            .filter_map(|player| {
                let id = player.track_id;
                pose_contact_at_frame(
                    frames,
                    &poses,
                    frame,
                    id,
                    video_width,
                    video_height,
                    settings,
                )
                .map(|(evidence, point)| (id, evidence, point, None))
                .or_else(|| {
                    if event.ball_occluded_at_contact
                        || event.motion_frame_index.abs_diff(event.frame_index) > 3
                    {
                        return None;
                    }
                    pose_contact_from_nearby_sample(
                        frames,
                        &poses,
                        frame,
                        id,
                        video_width,
                        video_height,
                        settings,
                    )
                    .map(|(evidence, point, sample_frame)| {
                        (id, evidence, point, Some(sample_frame))
                    })
                })
            })
            .min_by(|a, b| a.2.priority_distance().total_cmp(&b.2.priority_distance()));
        let Some((mut selected_track, evidence, mut point, mut sample_frame)) = contact else {
            let eligible = eligible_tracks.get(&event.frame_index).map(Vec::as_slice);
            if let Some((track, point, sample, prediction)) = original_track_id
                .filter(|id| eligible.is_none_or(|ids| ids.contains(id)))
                .and_then(|id| {
                    volley_core::touch_pipeline::overlapping_forearm_receive(
                        event, frames, &poses, id, dimensions, settings, eligible,
                    )
                })
            {
                supported[index] = true;
                event.provisional_track_id = Some(track);
                event.body_contact_supported = true;
                event.contact_landmark = Some(point);
                event.contact_pose_sample_frame = Some(sample);
                event.inferred_body_reach_supported = false;
                event.action_prediction = None;
                attach_touch_source_evidence(
                    std::slice::from_mut(event),
                    frames,
                    video_width,
                    video_height,
                    settings.max_reach_ratio,
                    |_, id| id == track,
                );
                event.action_prediction = prediction;
                continue;
            }
            if let Some(id) = original_track_id {
                let measured = poses
                    .iter()
                    .find(|p| p.frame_index == event.frame_index)
                    .and_then(|p| {
                        p.players
                            .iter()
                            .find(|p| p.track_id == id && !p.interpolated)
                    });
                let height = frame
                    .players
                    .iter()
                    .find(|p| p.track_id == id)
                    .map(|p| (p.bbox_xyxy_norm[3] - p.bbox_xyxy_norm[1]) * h);
                if measured.zip(height).is_some_and(|(pose, height)| {
                    height >= 26.0
                        && radius > 0.0
                        && radius <= height * 0.2
                        && [0, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
                            .iter()
                            .all(|&i| {
                                let [x, y, c] = pose.keypoints[i];
                                (0.0..=1.0).contains(&x)
                                    && (0.0..=1.0).contains(&y)
                                    && (settings.pose_min_confidence..=1.0).contains(&c)
                            })
                        && volley_core::pose_contact::sampled_body_contact(
                            pose.keypoints,
                            center,
                            (w, h),
                            height,
                            radius,
                            settings.pose_min_confidence,
                            settings.pose_max_distance,
                        )
                        .is_none()
                }) {
                    event.provisional_track_id = None;
                    event.action_prediction = None;
                    event.court = None;
                    event.body_contact_supported = false;
                    event.contact_landmark = None;
                    event.contact_pose_sample_frame = None;
                    event.inferred_body_reach_supported = false;
                }
            }
            continue;
        };
        let mut override_prediction = None;
        let overhead = overlapping_overhead_release(
            event,
            frames,
            &poses,
            selected_track,
            dimensions,
            settings,
            eligible_tracks.get(&event.frame_index).map(Vec::as_slice),
        )
        .map(|(track, contact, prediction)| {
            selected_track = track;
            point = contact;
            sample_frame = Some(frame.frame_index);
            prediction
        });
        if overhead.is_none() {
            if let Some((track, contact, sample, prediction)) = overlapping_active_contact(
                event,
                frames,
                &poses,
                selected_track,
                dimensions,
                settings,
                eligible_tracks.get(&event.frame_index).map(Vec::as_slice),
            ) {
                selected_track = track;
                point = contact;
                sample_frame = Some(sample);
                override_prediction = Some(prediction);
            }
        }
        supported[index] = true;
        event.provisional_track_id = Some(selected_track);
        event.body_contact_supported = true;
        event.contact_landmark = Some(point);
        event.contact_pose_sample_frame = sample_frame;
        if Some(selected_track) != original_track_id || event.action_prediction.is_none() {
            event.action_prediction = None;
            attach_touch_source_evidence(
                std::slice::from_mut(event),
                frames,
                video_width,
                video_height,
                settings.max_reach_ratio,
                |_, id| id == selected_track,
            );
        }
        event.action_prediction = override_prediction.unwrap_or_else(|| {
            overhead.or_else(|| {
                event.action_prediction.as_ref().and_then(|geometry| {
                    volley_core::touch_pipeline::refine_contact_pose_motion(
                        &poses,
                        event.frame_index,
                        sample_frame,
                        selected_track,
                        &evidence,
                        geometry,
                    )
                })
            })
        });
    }
    if let Some(court) = court {
        for (index, event) in events.iter_mut().enumerate() {
            if court_touch::recognize_jump_block(
                event,
                frames,
                &poses,
                court,
                dimensions,
                settings,
                eligible_tracks.get(&event.frame_index).map(Vec::as_slice),
            ) {
                supported[index] = true;
            }
        }
    }
    if settings.require_pose {
        retain_refined_pose_candidates(events, &supported);
    }
    Ok(())
}

/// Match manually named motions only after independent same-Track-ID ball/body
/// evidence. Training cannot create touches or invent athlete identities.
#[expect(clippy::too_many_arguments)]
pub(super) fn apply_training(
    events: &mut [PhysicalTouchCandidate],
    frames: &[TouchFrame],
    pose_source: Option<(&Path, &str, bool)>,
    width: u32,
    height: u32,
    settings: TouchSettings,
    training: &[training_samples::Example],
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
) -> Result<(), String> {
    if events.is_empty() || training.is_empty() {
        return Ok(());
    }
    let Some((root, fusion, interpolation)) = pose_source else {
        return Ok(());
    };
    let poses = pose_frames_policy(root, fusion, frames, Some(interpolation), refined)?;
    let Some(first) = frames.first().map(|f| f.frame_index) else {
        return Ok(());
    };
    for event in events {
        if !event.physical_motion_supported
            || !event.body_contact_supported
            || event.action_prediction.as_ref().is_some_and(|p| {
                p.kind == volley_core::action_prediction::ActionKind::Block
                    && p.method
                        == volley_core::action_prediction::PredictionMethod::CourtPoseMotionV1
            })
        {
            continue;
        }
        let Some(track_id) = event.provisional_track_id else {
            continue;
        };
        let Some(frame) = event
            .frame_index
            .checked_sub(first)
            .and_then(|n| frames.get(n as usize))
            .filter(|f| f.frame_index == event.frame_index)
        else {
            continue;
        };
        let Some((evidence, _)) =
            pose_contact_at_frame(frames, &poses, frame, track_id, width, height, settings)
        else {
            continue;
        };
        let Some(geometry) = event.action_prediction.as_ref() else {
            continue;
        };
        let movement = poses
            .iter()
            .filter_map(|sample| {
                if sample.frame_index.abs_diff(event.frame_index) > 6 {
                    return None;
                }
                let pose = sample.players.iter().find(|p| p.track_id == track_id)?;
                let current = sample
                    .frame_index
                    .checked_sub(first)
                    .and_then(|index| frames.get(index as usize))?;
                let player = current.players.iter().find(|p| p.track_id == track_id)?;
                let ball = current
                    .selected_ball
                    .as_ref()
                    .filter(|b| b.is_trajectory_point())
                    .map(|b| {
                        let bb = b.bbox_xyxy_norm;
                        [(bb[0] + bb[2]) * 0.5, (bb[1] + bb[3]) * 0.5]
                    });
                Some(training_samples::MotionSample {
                    offset: (sample.frame_index as i64 - event.frame_index as i64) as i16,
                    keypoints: pose.keypoints,
                    bbox: player.bbox_xyxy_norm,
                    ball,
                })
            })
            .collect::<Vec<_>>();
        if let Some(prediction) =
            training_samples::predict(&evidence, geometry, training, &movement)
        {
            event.action_prediction = Some(prediction);
        }
    }
    Ok(())
}
