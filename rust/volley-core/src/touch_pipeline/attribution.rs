use super::{
    center, pixel_bbox, valid_bbox, PhysicalTouchCandidate, PoseFrame, PosePlayer, TouchFrame,
    TouchSettings,
};

const MIN_OVERLAP: f64 = 0.20;
const MIN_ACTIVE_MOTION: f64 = 0.06;
const MOTION_DOMINANCE: f64 = 1.5;

fn overlap(a: [f64; 4], b: [f64; 4]) -> f64 {
    let area = |r: [f64; 4]| (r[2] - r[0]) * (r[3] - r[1]);
    let intersection =
        (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    intersection / area(a).min(area(b))
}

pub fn attribution_boxes_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    valid_bbox(a) && valid_bbox(b) && overlap(a, b) >= MIN_OVERLAP
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    (values[(values.len() - 1) / 2] + values[values.len() / 2]) * 0.5
}

fn ball_impulse(frames: &[TouchFrame], at: u64, dimensions: (f64, f64)) -> Option<[f64; 2]> {
    let first = frames.partition_point(|f| f.frame_index < at.saturating_sub(8));
    let last = frames.partition_point(|f| f.frame_index <= at.saturating_add(8));
    let samples = |before: bool| {
        frames[first..last]
            .iter()
            .filter_map(|row| {
                if (before && row.frame_index >= at) || (!before && row.frame_index <= at) {
                    return None;
                }
                let ball = row
                    .selected_ball
                    .as_ref()
                    .filter(|b| b.is_trajectory_point())?;
                let [x, y] = center(ball.bbox_xyxy_norm);
                Some((row.frame_index, [x * dimensions.0, y * dimensions.1]))
            })
            .collect::<Vec<_>>()
    };
    let velocity = |samples: &[(u64, [f64; 2])]| {
        let (first, a) = samples.first()?;
        let (last, b) = samples.last()?;
        let dt = (*last - *first) as f64;
        (dt >= 2.0).then(|| [(b[0] - a[0]) / dt, (b[1] - a[1]) / dt])
    };
    let a = velocity(&samples(true))?;
    let b = velocity(&samples(false))?;
    let d = [b[0] - a[0], b[1] - a[1]];
    let norm = d[0].hypot(d[1]);
    (norm > f64::EPSILON).then(|| [d[0] / norm, d[1] / norm])
}

fn limb_motion(
    samples: [&[&PosePlayer]; 3],
    distal: usize,
    proximal: usize,
    scale: (f64, f64),
    confidence: f64,
    impulse: Option<[f64; 2]>,
) -> Option<f64> {
    let relative = |rows: &[&PosePlayer]| {
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for p in rows {
            let a = p.keypoints[distal];
            let b = p.keypoints[proximal];
            if [a, b].iter().all(|q| {
                q.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) && q[2] >= confidence
            }) {
                xs.push((a[0] - b[0]) * scale.0);
                ys.push((a[1] - b[1]) * scale.1);
            }
        }
        (xs.len() >= 2).then(|| [median(&mut xs), median(&mut ys)])
    };
    let a = relative(samples[0])?;
    let b = relative(samples[2])?;
    let directed = |start: [f64; 2], end: [f64; 2]| {
        let d = [end[0] - start[0], end[1] - start[1]];
        let speed = d[0].hypot(d[1]);
        let aligned = impulse.map_or(speed, |i| (d[0] * i[0] + d[1] * i[1]).max(0.0));
        0.25 * speed + 0.75 * aligned
    };
    let full = directed(a, b);
    Some(relative(samples[1]).map_or(full, |impact| {
        full.max(0.9 * directed(a, impact).max(directed(impact, b)))
    }))
}

fn motion_score(
    poses: &[PoseFrame],
    at: u64,
    id: u64,
    scale: (f64, f64),
    confidence: f64,
    impulse: Option<[f64; 2]>,
) -> Option<f64> {
    let samples = |phase: i8| {
        poses
            .iter()
            .filter(|p| {
                let dt = p.frame_index.abs_diff(at);
                match phase {
                    -1 => (3..=8).contains(&dt) && p.frame_index < at,
                    0 => dt <= 2,
                    _ => (3..=8).contains(&dt) && p.frame_index > at,
                }
            })
            .filter_map(|p| {
                p.players
                    .iter()
                    .find(|p| p.track_id == id && !p.interpolated)
            })
            .collect::<Vec<_>>()
    };
    let before = samples(-1);
    let impact = samples(0);
    let after = samples(1);
    let limb = |d, p| limb_motion([&before, &impact, &after], d, p, scale, confidence, impulse);
    let arm = |wrist, shoulder| {
        let w = limb(wrist, shoulder)?;
        let e = limb(wrist - 2, shoulder).unwrap_or(w);
        Some(0.75 * w + 0.25 * e)
    };
    let leg = |ankle, hip| {
        let a = limb(ankle, hip)?;
        let k = limb(ankle - 2, hip).unwrap_or(a);
        Some(0.75 * a + 0.25 * k)
    };
    let paired = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b) + 0.5 * a.min(b)),
        (a, b) => a.or(b),
    };
    [
        paired(arm(9, 5), arm(10, 6)),
        paired(leg(15, 11), leg(16, 12)),
        paired(limb(0, 5), limb(0, 6)),
    ]
    .into_iter()
    .flatten()
    .max_by(f64::total_cmp)
}

pub fn resolve_touch_player(
    event: &PhysicalTouchCandidate,
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: Option<&[u64]>,
) -> Option<u64> {
    if !event.physical_motion_supported {
        return event.provisional_track_id;
    }
    let at = event.frame_index;
    let row = frames
        .get(frames.partition_point(|f| f.frame_index < at))
        .filter(|f| f.frame_index == at)?;
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let mut candidates = row
        .players
        .iter()
        .filter(|p| {
            valid_bbox(p.bbox_xyxy_norm) && eligible.is_none_or(|ids| ids.contains(&p.track_id))
        })
        .filter_map(|p| {
            let b = pixel_bbox(p.bbox_xyxy_norm, w, h);
            let height = b[3] - b[1];
            let distance = (b[0] - event.ball_x_px)
                .max(event.ball_x_px - b[2])
                .max(0.0)
                .hypot(
                    (b[1] - event.ball_y_px)
                        .max(event.ball_y_px - b[3])
                        .max(0.0),
                );
            (height >= 26.0
                && (distance <= height * settings.max_reach_ratio
                    || Some(p.track_id) == event.provisional_track_id))
                .then_some((p, distance / height, height))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        a.1.total_cmp(&b.1)
            .then_with(|| a.0.track_id.cmp(&b.0.track_id))
    });
    let preferred = candidates
        .iter()
        .find(|p| Some(p.0.track_id) == event.provisional_track_id)
        .or_else(|| candidates.first())?;
    let needs_refinement = candidates.iter().any(|p| {
        p.0.track_id != preferred.0.track_id
            && attribution_boxes_overlap(p.0.bbox_xyxy_norm, preferred.0.bbox_xyxy_norm)
    });
    if !needs_refinement {
        return Some(preferred.0.track_id);
    }
    let impulse = ball_impulse(frames, at, (w, h));
    let first = poses.partition_point(|p| p.frame_index < at.saturating_sub(8));
    let last = poses.partition_point(|p| p.frame_index <= at.saturating_add(8));
    let score = |p: &(&super::TouchPlayer, f64, f64)| {
        motion_score(
            &poses[first..last],
            at,
            p.0.track_id,
            (w / p.2, h / p.2),
            settings.pose_min_confidence,
            impulse,
        )
    };
    let preferred_score = score(preferred);
    let best = candidates
        .iter()
        .filter(|p| {
            p.0.track_id != preferred.0.track_id
                && attribution_boxes_overlap(p.0.bbox_xyxy_norm, preferred.0.bbox_xyxy_norm)
        })
        .filter_map(|p| Some((p, score(p)?)))
        .max_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then_with(|| b.0 .1.total_cmp(&a.0 .1))
                .then_with(|| b.0 .0.track_id.cmp(&a.0 .0.track_id))
        });
    if let Some((best, value)) = best {
        if value >= MIN_ACTIVE_MOTION && value > preferred_score.unwrap_or(0.0) * MOTION_DOMINANCE {
            return Some(best.0.track_id);
        }
    }
    Some(preferred.0.track_id)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::touch_pipeline::{PosePlayer, TouchBall, TouchPlayer};

    fn event(track: Option<u64>) -> PhysicalTouchCandidate {
        PhysicalTouchCandidate {
            frame_index: 10,
            provisional_track_id: track,
            probability: 0.8,
            ball_x_px: 530.0,
            ball_y_px: 400.0,
            motion_frame_index: 10,
            direction_change_deg: 120.0,
            speed_before_px_frame: 10.0,
            speed_after_px_frame: 10.0,
            velocity_residual_px_frame: 18.0,
            technique: "unknown_touch",
            action_prediction: None,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: false,
            contact_landmark: None,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: false,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        }
    }

    fn fixture(overlap: bool) -> (Vec<TouchFrame>, Vec<PoseFrame>) {
        let player = |track_id, bbox_xyxy_norm| TouchPlayer {
            track_id,
            score: 0.9,
            touch_probability: None,
            bbox_xyxy_norm,
        };
        let players = vec![
            player(20, [0.43, 0.22, 0.58, 0.62]),
            player(
                17,
                if overlap {
                    [0.39, 0.35, 0.55, 0.75]
                } else {
                    [0.19, 0.35, 0.34, 0.75]
                },
            ),
        ];
        let frames = (0u64..21)
            .map(|frame_index| {
                let y = 0.4 - frame_index.abs_diff(10) as f64 * 0.01;
                TouchFrame {
                    frame_index,
                    players: players.clone(),
                    selected_ball: Some(TouchBall {
                        source_model: "ball_stabilizer_interpolated".into(),
                        score: 0.1,
                        bbox_xyxy_norm: [0.525, y - 0.005, 0.535, y + 0.005],
                    }),
                }
            })
            .collect();
        let poses = (0u64..21)
            .map(|frame_index| {
                let pose = |track_id, active: bool| {
                    let mut keypoints = [[0.0; 3]; 17];
                    let x = if active { 0.46 } else { 0.52 };
                    let y = if active { 0.48 } else { 0.32 };
                    let travel = if active {
                        frame_index as f64 * 0.009
                    } else {
                        0.0
                    };
                    for (j, dx) in [(5, -0.02), (6, 0.02)] {
                        keypoints[j] = [x + dx, y, 0.9];
                        keypoints[j + 2] = [x + dx, y + 0.08 - travel * 0.45, 0.9];
                        keypoints[j + 4] = [x + dx, y + 0.15 - travel, 0.9];
                    }
                    PosePlayer {
                        track_id,
                        keypoints,
                        interpolated: false,
                    }
                };
                PoseFrame {
                    frame_index,
                    players: vec![pose(20, false), pose(17, true)],
                }
            })
            .collect();
        (frames, poses)
    }

    #[test]
    fn td002_overlapping_active_player_beats_nearest_passive_unknown_touch() {
        let (frames, poses) = fixture(true);
        assert_eq!(
            resolve_touch_player(
                &event(Some(20)),
                &frames,
                &poses,
                (1000, 1000),
                TouchSettings::default(),
                None
            ),
            Some(17)
        );
    }

    #[test]
    fn td002_non_overlapping_and_eligible_tracks_are_preserved() {
        let (frames, poses) = fixture(false);
        assert_eq!(
            resolve_touch_player(
                &event(Some(20)),
                &frames,
                &poses,
                (1000, 1000),
                TouchSettings::default(),
                None
            ),
            Some(20)
        );
        let (frames, poses) = fixture(true);
        assert_eq!(
            resolve_touch_player(
                &event(Some(20)),
                &frames,
                &poses,
                (1000, 1000),
                TouchSettings::default(),
                Some(&[20])
            ),
            Some(20)
        );
    }

    #[test]
    fn td002_unique_player_without_classification_is_assigned() {
        let (frames, _) = fixture(true);
        assert_eq!(
            resolve_touch_player(
                &event(None),
                &frames,
                &[],
                (1000, 1000),
                TouchSettings::default(),
                Some(&[20])
            ),
            Some(20)
        );
    }

    #[test]
    fn td002_motion_through_contact_detects_returning_arm_swing() {
        let (frames, mut poses) = fixture(true);
        for row in &mut poses {
            let pose = &mut row.players[1];
            let lift = if row.frame_index.abs_diff(10) <= 2 {
                0.13
            } else {
                0.0
            };
            for (shoulder, wrist) in [(5, 9), (6, 10)] {
                pose.keypoints[wrist][1] = pose.keypoints[shoulder][1] + 0.15 - lift;
                pose.keypoints[wrist - 2][1] = pose.keypoints[shoulder][1] + 0.08 - lift * 0.5;
            }
        }
        assert_eq!(
            resolve_touch_player(
                &event(Some(20)),
                &frames,
                &poses,
                (1000, 1000),
                TouchSettings::default(),
                None
            ),
            Some(17)
        );
    }

    #[test]
    fn td002_no_source_track_is_not_invented_for_a_ball_break() {
        let (mut frames, poses) = fixture(true);
        frames[10].players.clear();
        assert_eq!(
            resolve_touch_player(
                &event(None),
                &frames,
                &poses,
                (1000, 1000),
                TouchSettings::default(),
                None
            ),
            None
        );
    }
}
