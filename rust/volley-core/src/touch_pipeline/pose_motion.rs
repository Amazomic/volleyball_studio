use super::{
    center, geometry, pixel_bbox, standing_height, PhysicalTouchCandidate, TouchFrame,
    TouchSettings,
};
use crate::{
    action_prediction::{self, CourtContext, PositionEvidence},
    motion::{ball_motion_change, BallObservation, TOUCH_MOTION_CONFIG},
    pose_classification::{self, PoseEvidence},
    pose_contact::{self, ContactSample, ContactTrajectory},
};

fn pose_motion_config(settings: TouchSettings) -> crate::motion::MotionConfig {
    crate::motion::MotionConfig {
        max_gap_frames: 9,
        velocity_window: settings.smooth.max(2),
        ..TOUCH_MOTION_CONFIG
    }
}

#[derive(Clone, Debug)]
pub struct PosePlayer {
    pub track_id: u64,
    pub keypoints: [[f64; 3]; 17],
    pub interpolated: bool,
}

#[derive(Clone, Debug)]
pub struct PoseFrame {
    pub frame_index: u64,
    pub players: Vec<PosePlayer>,
}

pub type PoseMotionSamples = ([[f64; 3]; 17], [[f64; 3]; 17]);

pub fn observed_pose_motion(
    poses: &[PoseFrame],
    frame: u64,
    track_id: u64,
) -> Option<PoseMotionSamples> {
    observed_pose_motion_offset(poses, frame, track_id, 1)
}

const CONTACT_POSE_RADIUS: usize = 8;
const CONTACT_POSE_FRAMES: usize = 2 * CONTACT_POSE_RADIUS + 1;
const CONTACT_POSE_CONFIDENCE: f64 = 0.35;
type JointWindow = [[[f64; 3]; 17]; CONTACT_POSE_FRAMES];

fn contact_joint_window(
    poses: &[PoseFrame],
    frame: u64,
    track_id: u64,
    confidence: f64,
) -> JointWindow {
    let mut window = [[[0.0; 3]; 17]; CONTACT_POSE_FRAMES];
    let start = frame.saturating_sub(CONTACT_POSE_RADIUS as u64);
    let end = frame.saturating_add(CONTACT_POSE_RADIUS as u64);
    let first = poses.partition_point(|p| p.frame_index < start);
    for row in poses[first..].iter().take_while(|p| p.frame_index <= end) {
        let index = (i128::from(row.frame_index) - i128::from(frame) + CONTACT_POSE_RADIUS as i128)
            as usize;
        if let Some(player) = row
            .players
            .iter()
            .find(|p| p.track_id == track_id && !p.interpolated)
        {
            for (dst, src) in window[index].iter_mut().zip(player.keypoints) {
                if src.iter().all(|v| (0.0..=1.0).contains(v)) && src[2] >= confidence {
                    *dst = src;
                }
            }
        }
    }
    for joint in 0..17 {
        let mut previous: Option<usize> = None;
        for next in 0..CONTACT_POSE_FRAMES {
            if window[next][joint][2] < confidence {
                continue;
            }
            if let Some(left) = previous {
                let a = window[left][joint];
                let b = window[next][joint];
                for (i, row) in window.iter_mut().enumerate().take(next).skip(left + 1) {
                    let t = (i - left) as f64 / (next - left) as f64;
                    row[joint] = [
                        a[0] + t * (b[0] - a[0]),
                        a[1] + t * (b[1] - a[1]),
                        a[2].min(b[2]),
                    ];
                }
            }
            previous = Some(next);
        }
    }
    window
}

fn observed_pose_motion_offset(
    poses: &[PoseFrame],
    frame: u64,
    track_id: u64,
    offset: u64,
) -> Option<PoseMotionSamples> {
    let offset = usize::try_from(offset).ok()?;
    if !(1..=CONTACT_POSE_RADIUS).contains(&offset) {
        return None;
    }
    let window = contact_joint_window(poses, frame, track_id, CONTACT_POSE_CONFIDENCE);
    let a = window[CONTACT_POSE_RADIUS - offset];
    let b = window[CONTACT_POSE_RADIUS + offset];
    (a.iter().any(|j| j[2] > 0.0) && b.iter().any(|j| j[2] > 0.0)).then_some((a, b))
}

#[derive(Default)]
struct MotionPhase {
    displacement: [f64; 2],
    distance: f64,
    amplitude: f64,
    peak_speed: f64,
    peak_acceleration: f64,
    samples: usize,
}

fn motion_phase(points: &[Option<[f64; 2]>]) -> MotionPhase {
    let mut phase = MotionPhase::default();
    let mut previous_velocity: Option<[f64; 2]> = None;
    for pair in points.windows(2) {
        let (Some(a), Some(b)) = (pair[0], pair[1]) else {
            break;
        };
        let v = [b[0] - a[0], b[1] - a[1]];
        let speed = v[0].hypot(v[1]);
        phase.displacement[0] += v[0];
        phase.displacement[1] += v[1];
        phase.distance += speed;
        phase.amplitude = phase
            .amplitude
            .max(phase.displacement[0].hypot(phase.displacement[1]));
        phase.peak_speed = phase.peak_speed.max(speed);
        if let Some(previous) = previous_velocity {
            phase.peak_acceleration = phase
                .peak_acceleration
                .max((v[0] - previous[0]).hypot(v[1] - previous[1]));
        }
        previous_velocity = Some(v);
        phase.samples += 1;
    }
    phase
}

fn joint_motion(
    window: &JointWindow,
    joint: usize,
    shoulder: usize,
    evidence: &PoseEvidence,
) -> Option<(MotionPhase, MotionPhase)> {
    let height =
        (evidence.player_bbox_norm[3] - evidence.player_bbox_norm[1]) * evidence.video_height;
    if !height.is_finite() || height < 26.0 {
        return None;
    }
    let points = window.each_ref().map(|row| {
        let a = row[joint];
        let b = row[shoulder];
        (a[2] >= CONTACT_POSE_CONFIDENCE && b[2] >= CONTACT_POSE_CONFIDENCE).then_some([
            (a[0] - b[0]) * evidence.video_width / height,
            (a[1] - b[1]) * evidence.video_height / height,
        ])
    });
    let prior = points[..=CONTACT_POSE_RADIUS]
        .iter()
        .rev()
        .copied()
        .collect::<Vec<_>>();
    let mut before = motion_phase(&prior);
    before.displacement = before.displacement.map(|v| -v);
    let after = motion_phase(&points[CONTACT_POSE_RADIUS..]);
    (before.samples > 0 && after.samples > 0).then_some((before, after))
}

fn trajectory_supports(
    window: &JointWindow,
    evidence: &PoseEvidence,
    kind: action_prediction::ActionKind,
) -> bool {
    use action_prediction::ActionKind;
    let height =
        (evidence.player_bbox_norm[3] - evidence.player_bbox_norm[1]) * evidence.video_height;
    let impact = &window[CONTACT_POSE_RADIUS];
    let near = |joint: usize| {
        let [x, y, c] = impact[joint];
        c >= CONTACT_POSE_CONFIDENCE
            && ((x - evidence.ball_x_norm) * evidence.video_width)
                .hypot((y - evidence.ball_y_norm) * evidence.video_height)
                <= height * 0.30
    };
    let arm_support = |shoulder: usize, elbow: usize, wrist: usize| {
        if !near(elbow) && !near(wrist) {
            return false;
        }
        [elbow, wrist].into_iter().any(|joint| {
            let Some((before, after)) = joint_motion(window, joint, shoulder, evidence) else {
                return false;
            };
            let amplitude = before.amplitude.max(after.amplitude);
            let phase_change = (after.displacement[0] / after.samples as f64
                - before.displacement[0] / before.samples as f64)
                .hypot(
                    after.displacement[1] / after.samples as f64
                        - before.displacement[1] / before.samples as f64,
                );
            let acceleration = before
                .peak_acceleration
                .max(after.peak_acceleration)
                .max(phase_change);
            let speed = before.peak_speed.max(after.peak_speed);
            let moving = before.distance + after.distance >= 0.055
                && speed > 0.0
                && (amplitude >= 0.035 || acceleration >= 0.035);
            moving
                && match kind {
                    ActionKind::Attack => {
                        joint == wrist
                            && near(wrist)
                            && before.distance >= 0.035
                            && after.displacement[1] >= 0.025
                    }
                    ActionKind::OverheadPass
                    | ActionKind::Dig
                    | ActionKind::Serve
                    | ActionKind::Block => true,
                    _ => false,
                }
        })
    };
    let left = arm_support(5, 7, 9);
    let right = arm_support(6, 8, 10);
    match kind {
        ActionKind::Attack | ActionKind::Dig | ActionKind::Serve => left || right,
        ActionKind::OverheadPass | ActionKind::Block => left && right,
        _ => false,
    }
}
fn measured_arm_window(
    poses: &[PoseFrame],
    frame: u64,
    track_id: u64,
    confidence: f64,
) -> Option<[[[f64; 3]; 17]; 3]> {
    let measured = |row: &PoseFrame| {
        row.players
            .iter()
            .find(|p| p.track_id == track_id && !p.interpolated)
            .filter(|p| {
                [0, 5, 6, 7, 8, 9, 10].iter().all(|&joint| {
                    let v = p.keypoints[joint];
                    v.iter().all(|x| x.is_finite() && (0.0..=1.0).contains(x)) && v[2] >= confidence
                })
            })
            .map(|p| p.keypoints)
    };
    let index = poses.partition_point(|p| p.frame_index < frame);
    let current = poses
        .get(index)
        .filter(|p| p.frame_index == frame)
        .and_then(measured)?;
    let before = poses[..index]
        .iter()
        .rev()
        .take_while(|p| frame - p.frame_index <= 6)
        .filter(|p| frame - p.frame_index >= 3)
        .find_map(measured)?;
    let after = poses[index..]
        .iter()
        .take_while(|p| p.frame_index <= frame.saturating_add(6))
        .filter(|p| p.frame_index >= frame.saturating_add(3))
        .find_map(measured)?;
    Some([before, current, after])
}

#[must_use]
pub fn overlapping_overhead_release(
    event: &PhysicalTouchCandidate,
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    passive_track: u64,
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: Option<&[u64]>,
) -> Option<(
    u64,
    pose_contact::BodyContact,
    action_prediction::ActionPrediction,
)> {
    if !event.physical_motion_supported
        || event.ball_occluded_at_contact
        || event.direction_change_deg < 75.0
        || event.velocity_residual_px_frame < 18.0
        || event.motion_frame_index.abs_diff(event.frame_index) > 3
    {
        return None;
    }
    let current = frames
        .get(frames.partition_point(|f| f.frame_index < event.frame_index))
        .filter(|f| f.frame_index == event.frame_index)?;
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let ball = current
        .selected_ball
        .as_ref()
        .filter(|b| b.passes_ball_score(settings.min_ball_score))?;
    let ball_norm = center(ball.bbox_xyxy_norm);
    let ball_px = [ball_norm[0] * w, ball_norm[1] * h];
    let radius = ((ball.bbox_xyxy_norm[2] - ball.bbox_xyxy_norm[0]) * w
        + (ball.bbox_xyxy_norm[3] - ball.bbox_xyxy_norm[1]) * h)
        * 0.25;
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let at = current.frame_index;
    let first = frames.partition_point(|f| f.frame_index < at.saturating_sub(6));
    let last = frames.partition_point(|f| f.frame_index <= at.saturating_add(6));
    let flight = |before: bool| {
        frames[first..last].iter().any(|f| {
            (if before {
                f.frame_index < at
            } else {
                f.frame_index > at
            }) && f.frame_index.abs_diff(at) >= 2
                && f.selected_ball.as_ref().is_some_and(|b| {
                    b.passes_ball_score(settings.min_ball_score)
                        && center(b.bbox_xyxy_norm)[1] * h < ball_px[1] - radius * 0.5
                })
        })
    };
    if !flight(true) || !flight(false) {
        return None;
    }
    let passive = current
        .players
        .iter()
        .find(|p| p.track_id == passive_track)?;
    let pb = passive.bbox_xyxy_norm;
    let ph = (pb[3] - pb[1]) * h;
    let confidence = settings.pose_min_confidence.max(0.28);
    let p = measured_arm_window(poses, at, passive_track, confidence)?;
    let relative = |k: &[[f64; 3]; 17], wrist: usize| {
        [
            (k[wrist][0] - k[wrist - 4][0]) * w,
            (k[wrist][1] - k[wrist - 4][1]) * h,
        ]
    };
    if ph < 26.0
        || ![9usize, 10].iter().all(|&j| {
            let v = p.each_ref().map(|k| relative(k, j));
            v.iter().all(|r| r[1] > 0.03 * ph)
                && v.iter()
                    .all(|r| (r[0] - v[1][0]).hypot(r[1] - v[1][1]) <= 0.08 * ph)
        })
    {
        return None;
    }
    let mut candidates = current.players.iter().filter_map(|player| {
        let id = player.track_id;
        let bb = player.bbox_xyxy_norm;
        let height = (bb[3] - bb[1]) * h;
        if id == passive_track
            || eligible.is_some_and(|ids| !ids.contains(&id))
            || height < 26.0
            || radius > height * 0.2
            || pb[0].max(bb[0]) >= pb[2].min(bb[2])
            || pb[1].max(bb[1]) >= pb[3].min(bb[3])
        {
            return None;
        }
        let [before, impact, after] = measured_arm_window(poses, at, id, confidence)?;
        if ball_px[1] > impact[0][1] * h + 0.04 * height {
            return None;
        }
        let mut nearest = None;
        let mut min_conf = 1.0_f64;
        let mut pre_rise = 0.0_f64;
        let mut elbow_at_impact = false;
        for wrist in [9usize, 10] {
            let shoulder = wrist - 4;
            let elbow = wrist - 2;
            let a = relative(&before, wrist)[1];
            let b = relative(&impact, wrist)[1];
            let c = relative(&after, wrist)[1];
            let point = [impact[wrist][0] * w, impact[wrist][1] * h];
            let distance = (point[0] - ball_px[0]).hypot(point[1] - ball_px[1]);
            if b > -0.08 * height
                || c > -0.12 * height
                || a - b < 0.01 * height
                || b - c < 0.02 * height
                || a - c < 0.07 * height
                || (after[shoulder][1] - after[elbow][1]) * h < 0.04 * height
                || distance > radius + 0.14 * height
            {
                return None;
            }
            elbow_at_impact |= (impact[shoulder][1] - impact[elbow][1]) * h >= 0.04 * height;
            pre_rise = pre_rise.max(a - b);
            min_conf = min_conf.min(impact[wrist][2]);
            let contact = pose_contact::BodyContact {
                joint_indices: [wrist as u8; 2],
                point_px: point,
                distance_px: distance,
                normalized_distance: (distance - radius).max(0.0) / height,
            };
            if nearest
                .as_ref()
                .is_none_or(|old: &pose_contact::BodyContact| distance < old.distance_px)
            {
                nearest = Some(contact);
            }
        }
        let point = nearest?;
        if !elbow_at_impact
            || pre_rise < 0.025 * height
            || point.distance_px > radius + height * settings.pose_max_distance.min(0.07)
        {
            return None;
        }
        let mut prediction = action_prediction::predict(PositionEvidence {
            ball_y_px: ball_px[1],
            ball_radius_px: radius,
            player_bbox_px: pixel_bbox(bb, w, h),
            standing_height_px: height,
            touch_score: event.probability,
            track_score: player.score,
            context: CourtContext::Unavailable,
        })?;
        prediction.kind = action_prediction::ActionKind::OverheadPass;
        prediction.method = action_prediction::PredictionMethod::PoseKeypointsMotionV1;
        prediction.evidence_score *= min_conf * (1.0 - point.normalized_distance);
        Some((id, point, prediction))
    });
    let candidate = candidates.next()?;
    candidates.next().is_none().then_some(candidate)
}

pub type ActiveContact = (
    u64,
    pose_contact::BodyContact,
    u64,
    Option<action_prediction::ActionPrediction>,
);

#[must_use]
pub fn overlapping_active_contact(
    event: &PhysicalTouchCandidate,
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    passive_track: u64,
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: Option<&[u64]>,
) -> Option<ActiveContact> {
    overlapping_active_contact_impl(
        event,
        frames,
        poses,
        passive_track,
        dimensions,
        settings,
        eligible,
        true,
    )
}

pub fn overlapping_forearm_receive(
    event: &PhysicalTouchCandidate,
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    passive_track: u64,
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: Option<&[u64]>,
) -> Option<ActiveContact> {
    overlapping_active_contact_impl(
        event,
        frames,
        poses,
        passive_track,
        dimensions,
        settings,
        eligible,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn overlapping_active_contact_impl(
    event: &PhysicalTouchCandidate,
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    passive_track: u64,
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: Option<&[u64]>,
    allow_legacy: bool,
) -> Option<ActiveContact> {
    if !event.physical_motion_supported
        || event.ball_occluded_at_contact
        || event.direction_change_deg < 75.0
        || event.velocity_residual_px_frame < 18.0
        || event.motion_frame_index.abs_diff(event.frame_index) > 3
    {
        return None;
    }
    let at = event.frame_index;
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let frame_at = |index: u64| {
        frames
            .get(frames.partition_point(|f| f.frame_index < index))
            .filter(|f| f.frame_index == index)
    };
    let current = frame_at(at)?;
    let ball = current
        .selected_ball
        .as_ref()
        .filter(|b| b.is_trajectory_point())?;
    let b = center(ball.bbox_xyxy_norm);
    let ball_px = [b[0] * w, b[1] * h];
    let radius = ((ball.bbox_xyxy_norm[2] - ball.bbox_xyxy_norm[0]) * w
        + (ball.bbox_xyxy_norm[3] - ball.bbox_xyxy_norm[1]) * h)
        * 0.25;
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let first = poses.partition_point(|p| p.frame_index < at.saturating_sub(9));
    let last = poses.partition_point(|p| p.frame_index <= at.saturating_add(9));
    let rows = &poses[first..last];
    let measured = |id: u64| {
        rows.iter()
            .filter_map(|row| {
                let pose = row
                    .players
                    .iter()
                    .find(|p| p.track_id == id && !p.interpolated)?;
                let player = frame_at(row.frame_index)?
                    .players
                    .iter()
                    .find(|p| p.track_id == id)?;
                Some((row.frame_index, pose, player.bbox_xyxy_norm))
            })
            .collect::<Vec<_>>()
    };
    let joint = |p: &PosePlayer, j: usize| {
        let [x, y, c] = p.keypoints[j];
        (x.is_finite()
            && y.is_finite()
            && c.is_finite()
            && (0.0..=1.0).contains(&x)
            && (0.0..=1.0).contains(&y)
            && (settings.pose_min_confidence.max(0.28)..=1.0).contains(&c))
        .then_some([x * w, y * h])
    };
    let relative = |p: &PosePlayer, j: usize| {
        let s = joint(p, j - 4)?;
        let r = joint(p, j)?;
        Some([r[0] - s[0], r[1] - s[1]])
    };
    let body_center = |bb: [f64; 4]| {
        let p = center(bb);
        [p[0] * w, p[1] * h]
    };
    let passive = current
        .players
        .iter()
        .find(|p| p.track_id == passive_track)?;
    let pb = passive.bbox_xyxy_norm;
    let ph = (pb[3] - pb[1]) * h;
    if ph < 26.0 || radius > ph * 0.2 {
        return None;
    }
    let forearm_receive = |player: &super::TouchPlayer| -> Option<ActiveContact> {
        let id = player.track_id;
        let bb = player.bbox_xyxy_norm;
        let height = (bb[3] - bb[1]) * h;
        if eligible.is_some_and(|ids| !ids.contains(&id))
            || height < 26.0
            || radius > height * 0.2
            || (pb[0].max(bb[0]) - pb[2].min(bb[2])).max(0.0) * w > 0.12 * height.max(ph)
            || (pb[1].max(bb[1]) - pb[3].min(bb[3])).max(0.0) * h > 0.12 * height.max(ph)
        {
            return None;
        }
        let samples = measured(id);
        let mut best: Option<(
            pose_contact::BodyContact,
            u64,
            action_prediction::ActionPrediction,
        )> = None;
        for &(sample, pose, sample_bb) in samples.iter().filter(|r| r.0.abs_diff(at) <= 2) {
            let sample_height = (sample_bb[3] - sample_bb[1]) * h;
            if sample_height < 26.0 || !(0.65..=1.5).contains(&(sample_height / height)) {
                continue;
            }
            for wrist in [9usize, 10] {
                let (Some(shoulder), Some(elbow), Some(hand), Some(rel)) = (
                    joint(pose, wrist - 4),
                    joint(pose, wrist - 2),
                    joint(pose, wrist),
                    relative(pose, wrist),
                ) else {
                    continue;
                };
                let upper = distance(shoulder, elbow);
                let lower = distance(elbow, hand);
                if upper.min(lower) < 0.04 * sample_height
                    || upper + lower < 0.16 * sample_height
                    || distance(shoulder, hand) < 0.92 * (upper + lower)
                    || !(0.03..=0.65).contains(&(rel[1] / sample_height))
                {
                    continue;
                }
                let supports = |before: bool| {
                    samples
                        .iter()
                        .filter(|row| {
                            if before {
                                row.0 <= at.saturating_sub(4)
                            } else {
                                row.0 >= at.saturating_add(4)
                            }
                        })
                        .filter(|row| {
                            let (Some(old_hand), Some(old_rel)) =
                                (joint(row.1, wrist), relative(row.1, wrist))
                            else {
                                return false;
                            };
                            let movement = distance(old_rel, rel) / sample_height;
                            let separation = (distance(old_hand, ball_px)
                                - distance(hand, ball_px))
                                / sample_height;
                            if before {
                                movement >= 0.12 && separation >= 0.07
                            } else {
                                movement >= 0.06 && separation >= 0.045
                            }
                        })
                        .take(2)
                        .count()
                        >= 2
                };
                if !supports(true) || !supports(false) {
                    continue;
                }
                let mut arm = [[0.0; 3]; 17];
                arm[wrist] = pose.keypoints[wrist];
                arm[wrist - 2] = pose.keypoints[wrist - 2];
                let Some(contact) = pose_contact::sampled_body_contact(
                    arm,
                    ball_px,
                    (w, h),
                    sample_height,
                    radius,
                    settings.pose_min_confidence.max(0.28),
                    settings.pose_max_distance,
                ) else {
                    continue;
                };
                let evidence = PoseEvidence {
                    keypoints: pose.keypoints,
                    ball_x_norm: b[0],
                    ball_y_norm: b[1],
                    video_width: w,
                    video_height: h,
                    player_bbox_norm: sample_bb,
                };
                let Some(mut prediction) = action_prediction::predict(PositionEvidence {
                    ball_y_px: ball_px[1],
                    ball_radius_px: radius,
                    player_bbox_px: pixel_bbox(sample_bb, w, h),
                    standing_height_px: sample_height,
                    touch_score: event.probability,
                    track_score: player.score,
                    context: CourtContext::Unavailable,
                })
                .and_then(|geometry| pose_classification::refine(&evidence, &geometry))
                .filter(|prediction| prediction.kind == action_prediction::ActionKind::Dig) else {
                    continue;
                };
                prediction.method = action_prediction::PredictionMethod::PoseKeypointsMotionV1;
                if best.as_ref().is_none_or(|old| {
                    contact.normalized_distance + 0.012 * (sample.abs_diff(at) as f64)
                        < old.0.normalized_distance + 0.012 * old.1.abs_diff(at) as f64
                }) {
                    best = Some((contact, sample, prediction));
                }
            }
        }
        let (contact, sample, prediction) = best?;
        Some((id, contact, sample, Some(prediction)))
    };
    let distal_contact = event.provisional_track_id == Some(passive_track)
        && event.contact_landmark.is_some_and(|point| {
            point.joint_indices.iter().all(|j| (7..=10).contains(j))
                && point.normalized_distance <= 0.03
        });
    if !distal_contact && forearm_receive(passive).is_none() {
        let mut active = current
            .players
            .iter()
            .filter(|p| p.track_id != passive_track)
            .filter_map(forearm_receive);
        if let Some(candidate) = active.next() {
            if active.next().is_none() {
                return Some(candidate);
            }
        }
    }
    if !allow_legacy {
        return None;
    }
    let passive_rows = measured(passive_track);
    let prior = passive_rows
        .iter()
        .rev()
        .find(|r| r.0 <= at.saturating_sub(3))?;
    let later = passive_rows.iter().find(|r| r.0 >= at.saturating_add(3))?;
    if !passive_rows.iter().any(|r| r.0.abs_diff(at) <= 2) {
        return None;
    }
    // Body translation alone does not establish a strike. For moving
    // bystanders, require independent elevation of the rival's striking arm.
    let mut passive_moving = false;
    for row in passive_rows
        .iter()
        .filter(|r| r.0 >= prior.0 && r.0 <= later.0)
    {
        passive_moving |= distance(body_center(prior.2), body_center(row.2)) > 0.08 * ph
            || (prior.2[3] - row.2[3]).abs() * h > 0.08 * ph;
        for wrist in [9usize, 10] {
            let a = relative(prior.1, wrist)?;
            let b = relative(row.1, wrist)?;
            if distance(a, b) > 0.08 * ph || b[1] < -0.02 * ph {
                return None;
            }
        }
    }
    let mut candidates = current.players.iter().filter_map(|player| {
        let id = player.track_id;
        let bb = player.bbox_xyxy_norm;
        let height = (bb[3] - bb[1]) * h;
        if id == passive_track
            || eligible.is_some_and(|ids| !ids.contains(&id))
            || height < 26.0
            || radius > height * 0.2
            || (pb[0].max(bb[0]) - pb[2].min(bb[2])).max(0.0) * w > 0.12 * height.max(ph)
        {
            return None;
        }
        let samples = measured(id);
        let before = samples
            .iter()
            .filter(|r| r.0 <= at.saturating_sub(4))
            .collect::<Vec<_>>();
        let mut best: Option<(pose_contact::BodyContact, u64, PoseEvidence)> = None;
        for &(sample_frame, pose, sample_bb) in samples.iter().filter(|r| r.0.abs_diff(at) <= 3) {
            let sample_height = (sample_bb[3] - sample_bb[1]) * h;
            if sample_height < 26.0 || !(0.65..=1.5).contains(&(sample_height / height)) {
                continue;
            }
            for wrist in [9usize, 10] {
                let (Some(hand), Some(rel)) = (joint(pose, wrist), relative(pose, wrist)) else {
                    continue;
                };
                if !before.iter().any(|r| {
                    let (Some(old_hand), Some(old_rel)) = (joint(r.1, wrist), relative(r.1, wrist))
                    else {
                        return false;
                    };
                    let approach = distance(old_hand, ball_px) - distance(hand, ball_px);
                    let body_approach = distance(body_center(r.2), ball_px)
                        - distance(body_center(sample_bb), ball_px);
                    let rise = (r.2[3] - sample_bb[3]) * h;
                    approach >= 0.06 * height
                        && if passive_moving {
                            rel[1] < -0.08 * height && old_rel[1] - rel[1] >= 0.055 * height
                        } else {
                            distance(old_rel, rel) >= 0.055 * height
                                || body_approach >= 0.06 * height
                                || rise >= 0.06 * height
                        }
                }) {
                    continue;
                }
                let mut arm = [[0.0; 3]; 17];
                arm[wrist] = pose.keypoints[wrist];
                arm[wrist - 2] = pose.keypoints[wrist - 2];
                let Some(contact) = pose_contact::sampled_body_contact(
                    arm,
                    ball_px,
                    (w, h),
                    sample_height,
                    radius,
                    settings.pose_min_confidence.max(0.28),
                    settings.pose_max_distance,
                ) else {
                    continue;
                };
                let evidence = PoseEvidence {
                    keypoints: pose.keypoints,
                    ball_x_norm: b[0],
                    ball_y_norm: b[1],
                    video_width: w,
                    video_height: h,
                    player_bbox_norm: sample_bb,
                };
                if best.as_ref().is_none_or(|old| {
                    let rank =
                        contact.priority_distance() + 0.004 * sample_frame.abs_diff(at) as f64;
                    rank < old.0.priority_distance() + 0.004 * old.1.abs_diff(at) as f64
                }) {
                    best = Some((contact, sample_frame, evidence));
                }
            }
        }
        let (contact, sample, evidence) = best?;
        let prediction = action_prediction::predict(PositionEvidence {
            ball_y_px: ball_px[1],
            ball_radius_px: radius,
            player_bbox_px: pixel_bbox(evidence.player_bbox_norm, w, h),
            standing_height_px: height,
            touch_score: event.probability,
            track_score: player.score,
            context: CourtContext::Unavailable,
        })
        .and_then(|geometry| {
            let mut prediction = pose_classification::refine(&evidence, &geometry)?;
            if prediction.kind == action_prediction::ActionKind::Attack {
                return refine_observed_pose_motion(poses, sample, id, &evidence, &geometry);
            }
            prediction.method = action_prediction::PredictionMethod::PoseKeypointsMotionV1;
            Some(prediction)
        });
        Some((id, contact, sample, prediction))
    });
    let best = candidates.next()?;
    candidates.next().is_none().then_some(best)
}
pub fn refine_observed_overhead_motion(
    poses: &[PoseFrame],
    frame: u64,
    track_id: u64,
    evidence: &PoseEvidence,
    geometry: &crate::action_prediction::ActionPrediction,
) -> Option<crate::action_prediction::ActionPrediction> {
    let window = contact_joint_window(poses, frame, track_id, CONTACT_POSE_CONFIDENCE);
    classify_joint_window(&window, evidence, geometry, true)
}

pub fn refine_contact_pose_motion(
    poses: &[PoseFrame],
    frame: u64,
    _sample_frame: Option<u64>,
    track_id: u64,
    evidence: &PoseEvidence,
    geometry: &crate::action_prediction::ActionPrediction,
) -> Option<crate::action_prediction::ActionPrediction> {
    refine_observed_pose_motion(poses, frame, track_id, evidence, geometry)
}

pub fn refine_observed_pose_motion(
    poses: &[PoseFrame],
    frame: u64,
    track_id: u64,
    evidence: &PoseEvidence,
    geometry: &crate::action_prediction::ActionPrediction,
) -> Option<crate::action_prediction::ActionPrediction> {
    let window = contact_joint_window(poses, frame, track_id, CONTACT_POSE_CONFIDENCE);
    classify_joint_window(&window, evidence, geometry, false)
}

fn forearm_receive_platform(
    window: &JointWindow,
    evidence: &PoseEvidence,
    geometry: &action_prediction::ActionPrediction,
) -> Option<action_prediction::ActionPrediction> {
    use action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
    let height =
        (evidence.player_bbox_norm[3] - evidence.player_bbox_norm[1]) * evidence.video_height;
    if !geometry.valid()
        || !height.is_finite()
        || height < 26.0
        || !evidence.video_width.is_finite()
        || evidence.video_width < 64.0
    {
        return None;
    }
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let point = |row: &[[f64; 3]; 17], i: usize| {
        let [x, y, c] = row[i];
        (c >= CONTACT_POSE_CONFIDENCE && row[i].iter().all(|v| (0.0..=1.0).contains(v))).then_some(
            [
                x * evidence.video_width / height,
                y * evidence.video_height / height,
            ],
        )
    };
    let platform = |row: &[[f64; 3]; 17]| {
        let left = point(row, 9)?;
        let right = point(row, 10)?;
        if distance(left, right) > 0.15 {
            return None;
        }
        let arm = |s, el, w| {
            let shoulder = point(row, s)?;
            let elbow = point(row, el)?;
            let wrist = point(row, w)?;
            let upper = distance(shoulder, elbow);
            let lower = distance(elbow, wrist);
            let length = upper + lower;
            (upper >= 0.015 && lower >= 0.015).then_some((
                wrist[1] - shoulder[1],
                length,
                distance(shoulder, wrist) / length,
            ))
        };
        Some([arm(5, 7, 9)?, arm(6, 8, 10)?])
    };
    let impact = &window[CONTACT_POSE_RADIUS];
    let arms = platform(impact)?;
    let straight = |arm: (f64, f64, f64)| arm.1 >= 0.16 && arm.2 >= 0.94;
    if !arms.into_iter().all(straight) {
        return None;
    }
    let at = arms.map(|arm| arm.0);
    let ball = [
        evidence.ball_x_norm * evidence.video_width / height,
        evidence.ball_y_norm * evidence.video_height / height,
    ];
    if !ball.iter().all(|v| v.is_finite()) {
        return None;
    }
    let near = [(7, 9), (8, 10)]
        .into_iter()
        .filter_map(|(el, w)| {
            let a = point(impact, el)?;
            let b = point(impact, w)?;
            let d = [b[0] - a[0], b[1] - a[1]];
            let t = (((ball[0] - a[0]) * d[0] + (ball[1] - a[1]) * d[1])
                / (d[0] * d[0] + d[1] * d[1]))
                .clamp(0.0, 1.0);
            Some(distance(ball, [a[0] + t * d[0], a[1] + t * d[1]]))
        })
        .fold(f64::INFINITY, f64::min);
    if near > 0.22 {
        return None;
    }
    let stable_platform =
        |row: &[[f64; 3]; 17]| platform(row).filter(|arms| arms.iter().copied().all(straight));
    let supported_after = window[CONTACT_POSE_RADIUS + 1..]
        .iter()
        .take(2)
        .all(|row| stable_platform(row).is_some());
    let mut supported_before = 0;
    let mut lower_preparation = at.into_iter().all(|y| y >= -0.07);
    let mut previous = at;
    for row in window[..CONTACT_POSE_RADIUS].iter().rev() {
        let Some(p) = stable_platform(row) else { break };
        let positions = p.map(|arm| arm.0);
        if (0..2).any(|i| positions[i] + 0.025 < previous[i]) {
            break;
        }
        supported_before += 1;
        lower_preparation |= positions.into_iter().all(|y| y >= -0.07);
        previous = positions;
    }
    let held_or_raised_platform = supported_before >= 2 && supported_after && lower_preparation;

    let mut before = at;
    let mut after = at;
    let mut prior_count = 0;
    let mut next_count = 0;
    let mut prior_extended = false;
    let mut preparation_extended = false;
    for row in window[..CONTACT_POSE_RADIUS].iter().rev() {
        let Some(p) = platform(row) else { break };
        if (0..2)
            .any(|i| p[i].0 + 0.025 < before[i] || (p[i].2 < 0.90 && p[i].1 > 0.65 * arms[i].1))
        {
            break;
        }
        prior_extended |= p.into_iter().all(straight);
        preparation_extended |=
            p.into_iter().any(|arm| arm.2 >= 0.94) && p.into_iter().all(|arm| arm.0 >= -0.07);
        before = p.map(|arm| arm.0);
        prior_count += 1;
    }
    for row in &window[CONTACT_POSE_RADIUS + 1..] {
        let Some(p) = platform(row) else { break };
        if !p.into_iter().all(straight) || (0..2).any(|i| p[i].0 > after[i] + 0.025) {
            break;
        }
        after = p.map(|arm| arm.0);
        next_count += 1;
    }
    let perspective_shortened_rise = prior_count >= 2
        && next_count >= 2
        && prior_extended
        && preparation_extended
        && (0..2).all(|i| {
            before[i] >= -0.07
                && before[i] - at[i] >= 0.06
                && before[i] - after[i] >= 0.12
                && after[i] <= at[i] + 0.025
        });
    if !held_or_raised_platform && !perspective_shortened_rise {
        return None;
    }
    Some(ActionPrediction {
        kind: ActionKind::Dig,
        method: PredictionMethod::PoseKeypointsMotionV1,
        evidence_score: (geometry.evidence_score
            * impact[9][2].min(impact[10][2])
            * (1.0 - near / 0.6))
            .clamp(0.0, 1.0),
        ..geometry.clone()
    })
}
fn classify_joint_window(
    window: &JointWindow,
    evidence: &PoseEvidence,
    geometry: &crate::action_prediction::ActionPrediction,
    overhead_only: bool,
) -> Option<crate::action_prediction::ActionPrediction> {
    let impact = PoseEvidence {
        keypoints: window[CONTACT_POSE_RADIUS],
        ..*evidence
    };
    let accept = |p: action_prediction::ActionPrediction| {
        trajectory_supports(window, &impact, p.kind).then_some(p)
    };
    if matches!(
        geometry.kind,
        action_prediction::ActionKind::Serve | action_prediction::ActionKind::Block
    ) {
        return (!overhead_only
            && geometry.valid()
            && geometry.method == action_prediction::PredictionMethod::CourtPoseMotionV1
            && trajectory_supports(window, &impact, geometry.kind))
        .then(|| geometry.clone());
    }
    if let Some(prediction) = forearm_receive_platform(window, &impact, geometry) {
        return (!overhead_only).then_some(prediction);
    }
    let offsets = [4, 2, 1, 6, 8, 3, 5, 7];
    let samples = |offset: usize| {
        (
            &window[CONTACT_POSE_RADIUS - offset],
            &window[CONTACT_POSE_RADIUS + offset],
        )
    };
    if !overhead_only {
        if let Some(prediction) = offsets.into_iter().find_map(|offset| {
            let (before, after) = samples(offset);
            pose_classification::refine_waist_rise(&impact, geometry, before, after)
                .and_then(accept)
        }) {
            return Some(prediction);
        }
    }
    let overhead = offsets.into_iter().find_map(|offset| {
        let (before, after) = samples(offset);
        pose_classification::refine_overhead_peak(&impact, geometry, before, after).and_then(accept)
    });
    if overhead_only || overhead.is_some() {
        return overhead;
    }
    if let Some(prediction) = offsets.into_iter().find_map(|offset| {
        let (before, after) = samples(offset);
        pose_classification::refine_platform_receive(&impact, geometry, before, after)
            .and_then(accept)
    }) {
        return Some(prediction);
    }
    if let Some(prediction) = offsets.into_iter().find_map(|offset| {
        let (before, after) = samples(offset);
        pose_classification::refine_single_arm_peak(&impact, geometry, before, after)
            .and_then(accept)
    }) {
        return Some(prediction);
    }
    offsets.into_iter().find_map(|offset| {
        let (before, after) = samples(offset);
        pose_classification::refine_with_motion(&impact, geometry, before, after).and_then(accept)
    })
}
/// One rebound may create several nearby gravity-compensated motion peaks.
/// For the same Track ID, only the strongest physical discontinuity survives
/// the longer (up to 0.4s) impact window, not the strongest neural Touch score.
fn deduplicate_pose_events(
    mut events: Vec<PhysicalTouchCandidate>,
    settings: TouchSettings,
) -> Vec<PhysicalTouchCandidate> {
    events.sort_by(|a, b| {
        b.velocity_residual_px_frame
            .total_cmp(&a.velocity_residual_px_frame)
            .then_with(|| b.probability.total_cmp(&a.probability))
            .then_with(|| a.frame_index.cmp(&b.frame_index))
    });
    let gap =
        ((settings.min_interval_sec * 30.0).round().max(1.0) as u64).max(settings.min_gap as u64);
    let same_player_gap = gap.saturating_mul(2).max(10);
    let mut unique: Vec<PhysicalTouchCandidate> = Vec::new();
    for event in events {
        if unique.iter().all(|old| {
            let distance = old.frame_index.abs_diff(event.frame_index);
            distance > gap
                && (old.provisional_track_id != event.provisional_track_id
                    || distance > same_player_gap)
        }) {
            unique.push(event);
        }
    }
    unique.sort_by_key(|event| event.frame_index);
    unique
}

/// Source-matched RTMPose interpolation + ball/limb temporal coincidence.
/// Both pose samples bracket the same video frame within 9 frames and must
/// belong to the candidate's existing CPU Track ID.
#[must_use]
pub fn pose_contact_at_frame(
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    current: &TouchFrame,
    track_id: u64,
    width: u32,
    height: u32,
    settings: TouchSettings,
) -> Option<(PoseEvidence, pose_contact::BodyContact)> {
    pose_contact_with_ball(
        frames,
        poses,
        current,
        track_id,
        (width, height),
        settings,
        None,
    )
}

/// The override is only used after a dual-sided observed VBallNet trajectory
/// fit. An inferred contact point is not an observed ball detection.
fn pose_contact_with_ball(
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    current: &TouchFrame,
    track_id: u64,
    dimensions: (u32, u32),
    settings: TouchSettings,
    inferred_ball: Option<([f64; 2], f64)>,
) -> Option<(PoseEvidence, pose_contact::BodyContact)> {
    let (width, height) = dimensions;
    let first = frames.first()?.frame_index;
    let (w, h) = (width as f64, height as f64);
    let player = current.players.iter().find(|p| p.track_id == track_id)?;
    let player_height = (player.bbox_xyxy_norm[3] - player.bbox_xyxy_norm[1]) * h;
    if player_height < 26.0 || !player_height.is_finite() {
        return None;
    }
    let (point, radius) = if let Some((position, radius)) = inferred_ball {
        if position.iter().any(|v| !v.is_finite())
            || !(0.0..=w).contains(&position[0])
            || !(0.0..=h).contains(&position[1])
            || !radius.is_finite()
            || radius <= 0.0
        {
            return None;
        }
        ([position[0] / w, position[1] / h], radius)
    } else {
        let ball = current
            .selected_ball
            .as_ref()
            .filter(|b| b.is_trajectory_point())?;
        let radius = ((ball.bbox_xyxy_norm[2] - ball.bbox_xyxy_norm[0]) * w
            + (ball.bbox_xyxy_norm[3] - ball.bbox_xyxy_norm[1]) * h)
            * 0.25;
        (center(ball.bbox_xyxy_norm), radius)
    };
    // RTMPose and VBallNet are sampled independently. A missing VBallNet
    // observation on the exact pose frame must not invalidate an otherwise
    // real contact. Use a nearby observed ball, never a synthetic or unsupported-source one;
    // keep the observation on the same side of the impact.
    let sample_ball = |sample: &PoseFrame, before_impact: bool| -> Option<[f64; 2]> {
        let impact = current.frame_index;
        let (lo, hi) = if before_impact {
            (
                sample.frame_index.saturating_sub(3),
                sample
                    .frame_index
                    .saturating_add(3)
                    .min(impact.saturating_sub(1)),
            )
        } else {
            (
                sample
                    .frame_index
                    .saturating_sub(3)
                    .max(impact.saturating_add(1)),
                sample.frame_index.saturating_add(3),
            )
        };
        if lo > hi {
            return None;
        }
        (lo..=hi)
            .filter_map(|at| {
                let offset = at.checked_sub(first)?;
                let frame = frames.get(usize::try_from(offset).ok()?)?;
                if frame.frame_index != at {
                    return None;
                }
                let ball = frame.selected_ball.as_ref().filter(|b| {
                    b.is_trajectory_point()
                        && (inferred_ball.is_none() || b.passes_ball_score(settings.min_ball_score))
                })?;
                let [x, y] = center(ball.bbox_xyxy_norm);
                Some((at.abs_diff(sample.frame_index), [x * w, y * h]))
            })
            .min_by_key(|v| v.0)
            .map(|v| v.1)
    };
    let before = poses.iter().rev().find(|p| {
        p.frame_index < current.frame_index
            && current.frame_index - p.frame_index <= 9
            && p.players
                .iter()
                .any(|v| v.track_id == track_id && !v.interpolated)
            && sample_ball(p, true).is_some()
    })?;
    let after = poses.iter().find(|p| {
        p.frame_index > current.frame_index
            && p.frame_index - current.frame_index <= 9
            && p.players
                .iter()
                .any(|v| v.track_id == track_id && !v.interpolated)
            && sample_ball(p, false).is_some()
    })?;
    let prior = before.players.iter().find(|v| v.track_id == track_id)?;
    let next = after.players.iter().find(|v| v.track_id == track_id)?;
    let fraction = (current.frame_index - before.frame_index) as f64
        / (after.frame_index - before.frame_index) as f64;
    let observed = poses
        .iter()
        .find(|p| p.frame_index == current.frame_index)
        .and_then(|p| p.players.iter().find(|v| v.track_id == track_id));
    let mut interpolated = [[0.0; 3]; 17];
    for (joint, target) in interpolated.iter_mut().enumerate() {
        let (a, b) = (prior.keypoints[joint], next.keypoints[joint]);
        if a.iter().chain(b.iter()).any(|v| !v.is_finite())
            || a[0..2]
                .iter()
                .chain(b[0..2].iter())
                .any(|v| !(0.0..=1.0).contains(v))
            || a[2] < settings.pose_min_confidence
            || b[2] < settings.pose_min_confidence
            || a[2] > 1.0
            || b[2] > 1.0
        {
            continue;
        }
        let estimate = [
            a[0] + fraction * (b[0] - a[0]),
            a[1] + fraction * (b[1] - a[1]),
            a[2].min(b[2]),
        ];
        *target = observed
            .map(|pose| pose.keypoints[joint])
            .filter(|v| {
                v.iter().all(|n| n.is_finite() && (0.0..=1.0).contains(n))
                    && v[2] >= settings.pose_min_confidence
            })
            .unwrap_or(estimate);
    }
    let evidence = ContactTrajectory {
        before: ContactSample {
            keypoints: prior.keypoints,
            ball_px: sample_ball(before, true)?,
        },
        impact: ContactSample {
            keypoints: interpolated,
            ball_px: [point[0] * w, point[1] * h],
        },
        after: ContactSample {
            keypoints: next.keypoints,
            ball_px: sample_ball(after, false)?,
        },
        video_width: w,
        video_height: h,
        player_height_px: player_height,
        ball_radius_px: radius,
        min_confidence: settings.pose_min_confidence,
        max_distance_ratio: settings.pose_max_distance,
    };
    let separation = pose_contact::trajectory_body_contact(&evidence)?;
    Some((
        PoseEvidence {
            keypoints: interpolated,
            ball_x_norm: point[0],
            ball_y_norm: point[1],
            video_width: w,
            video_height: h,
            player_bbox_norm: player.bbox_xyxy_norm,
        },
        separation,
    ))
}

#[must_use]
pub fn attribute_unique_rebound_without_pose(
    event: &mut PhysicalTouchCandidate,
    frames: &[TouchFrame],
    source_frame: &TouchFrame,
    poses: &[PosePlayer],
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: Option<&[u64]>,
) -> bool {
    if !event.physical_motion_supported
        || event.provisional_track_id.is_some()
        || event.body_contact_supported
        || event.direction_change_deg < 120.0
        || event.velocity_residual_px_frame < 18.0
        || event.probability < 0.65
        || event.motion_frame_index != event.frame_index
        || source_frame.frame_index != event.frame_index
    {
        return false;
    }
    let Some(frame) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
        return false;
    };
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let point = [event.ball_x_px, event.ball_y_px];
    if !event.ball_occluded_at_contact {
        let Some(ball) = frame
            .selected_ball
            .as_ref()
            .filter(|ball| ball.passes_ball_score(settings.min_ball_score))
        else {
            return false;
        };
        let [x1, y1, x2, y2] = pixel_bbox(ball.bbox_xyxy_norm, w, h);
        if !(x1..=x2).contains(&point[0]) || !(y1..=y2).contains(&point[1]) {
            return false;
        }
    }
    let anchors = frames.iter().filter_map(|row| {
        if row.frame_index.abs_diff(event.frame_index) > 9 || row.frame_index == event.frame_index {
            return None;
        }
        let ball = row
            .selected_ball
            .as_ref()
            .filter(|ball| ball.passes_ball_score(settings.min_ball_score))?;
        let [x1, y1, x2, y2] = pixel_bbox(ball.bbox_xyxy_norm, w, h);
        let radius = ((x2 - x1) + (y2 - y1)) * 0.25;
        (radius.is_finite() && radius > 0.0).then_some((row.frame_index, radius))
    });
    let mut before = 0;
    let mut after = 0;
    let mut radius: f64 = 0.0;
    for (at, r) in anchors {
        if at < event.frame_index {
            before += 1;
        } else {
            after += 1;
        }
        radius = radius.max(r);
    }
    if before < 2 || after < 2 {
        return false;
    }
    let mut candidates = source_frame.players.iter().filter(|p| {
        let [x1, y1, x2, y2] = pixel_bbox(p.bbox_xyxy_norm, w, h);
        let height = y2 - y1;
        height >= 26.0
            && radius <= height * 0.20
            && (x1..=x2).contains(&point[0])
            && (y1..=y1 + 0.80 * height).contains(&point[1])
    });
    let Some(player) = candidates.next() else {
        return false;
    };
    if candidates.next().is_some()
        || eligible.is_some_and(|ids| !ids.contains(&player.track_id))
        || !frame.players.iter().any(|p| p.track_id == player.track_id)
    {
        return false;
    }
    let height = (player.bbox_xyxy_norm[3] - player.bbox_xyxy_norm[1]) * h;
    if source_frame.players.iter().any(|other| {
        if other.track_id == player.track_id {
            return false;
        }
        let [x1, y1, x2, y2] = pixel_bbox(other.bbox_xyxy_norm, w, h);
        let dx = (x1 - point[0]).max(point[0] - x2).max(0.0);
        let dy = (y1 - point[1]).max(point[1] - y2).max(0.0);
        dx.hypot(dy) <= radius + 0.25 * height.max(y2 - y1)
    }) || poses.iter().any(|pose| {
        pose.track_id == player.track_id
            && !pose.interpolated
            && [9, 10].into_iter().all(|i| {
                let [x, y, confidence] = pose.keypoints[i];
                (0.0..=1.0).contains(&x)
                    && (0.0..=1.0).contains(&y)
                    && (settings.pose_min_confidence..=1.0).contains(&confidence)
            })
    }) {
        return false;
    }
    event.provisional_track_id = Some(player.track_id);
    event.inferred_body_reach_supported = event.ball_occluded_at_contact;
    event.action_prediction = None;
    event.contact_landmark = None;
    event.contact_pose_sample_frame = None;
    true
}

#[must_use]
pub fn refine_occluded_touch(
    event: &mut PhysicalTouchCandidate,
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: Option<&[u64]>,
    radius: f64,
) -> bool {
    if !event.physical_motion_supported
        || !event.ball_occluded_at_contact
        || event.provisional_track_id.is_some()
        || event.body_contact_supported
        || event.direction_change_deg < 75.0
        || event.velocity_residual_px_frame < 18.0
        || event.motion_frame_index.abs_diff(event.frame_index) > 3
    {
        return false;
    }
    let Some(index) = frames
        .iter()
        .position(|f| f.frame_index == event.frame_index)
    else {
        return false;
    };
    let frame = &frames[index];
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let precise = TouchSettings {
        pose_max_distance: settings.pose_max_distance.min(0.06),
        ..settings
    };
    let mut contacts = frame.players.iter().filter_map(|player| {
        let id = player.track_id;
        if eligible.is_some_and(|ids| !ids.contains(&id))
            || !poses.iter().any(|row| {
                row.frame_index == frame.frame_index
                    && row
                        .players
                        .iter()
                        .any(|p| p.track_id == id && !p.interpolated)
            })
        {
            return None;
        }
        let (evidence, landmark) = pose_contact_with_ball(
            frames,
            poses,
            frame,
            id,
            dimensions,
            precise,
            Some(([event.ball_x_px, event.ball_y_px], radius)),
        )?;
        landmark
            .joint_indices
            .iter()
            .all(|i| (7..=10).contains(i))
            .then_some((player, evidence, landmark, None))
    });
    let direct = contacts.next();
    if contacts.next().is_some() {
        return false;
    }
    let Some((player, evidence, landmark, sample_frame)) = direct.or_else(|| {
        let observed = |row: &TouchFrame| {
            row.selected_ball
                .as_ref()
                .is_some_and(|ball| ball.passes_ball_score(settings.min_ball_score))
        };
        if !frames[..index].iter().rev().take(9).any(observed)
            || !frames[index + 1..].iter().take(9).any(observed)
        {
            return None;
        }
        let impact = [event.ball_x_px, event.ball_y_px];
        let mut candidates = frame.players.iter().filter_map(|player| {
            let id = player.track_id;
            if eligible.is_some_and(|ids| !ids.contains(&id)) {
                return None;
            }
            let height = (player.bbox_xyxy_norm[3] - player.bbox_xyxy_norm[1]) * h;
            let nearby = || {
                poses
                    .iter()
                    .filter(|row| row.frame_index.abs_diff(event.frame_index) <= 3)
                    .filter_map(|row| {
                        let source = frames.get(
                            usize::try_from(
                                row.frame_index.checked_sub(frames.first()?.frame_index)?,
                            )
                            .ok()?,
                        )?;
                        let track = source.players.iter().find(|p| p.track_id == id)?;
                        let pose = row
                            .players
                            .iter()
                            .find(|p| p.track_id == id && !p.interpolated)?;
                        Some((row.frame_index, track, pose))
                    })
            };
            [(7, 9), (8, 10)]
                .into_iter()
                .filter_map(|(elbow, wrist)| {
                    let wrist_px = |pose: &PosePlayer| {
                        let [x, y, confidence] = pose.keypoints[wrist];
                        (x.is_finite()
                            && y.is_finite()
                            && (0.0..=1.0).contains(&x)
                            && (0.0..=1.0).contains(&y)
                            && (settings.pose_min_confidence..=1.0).contains(&confidence))
                        .then_some([x * w, y * h])
                    };
                    let before = nearby()
                        .filter(|(at, _, _)| *at < event.frame_index)
                        .find_map(|(_, _, pose)| wrist_px(pose))?;
                    let after = nearby()
                        .filter(|(at, _, _)| *at > event.frame_index)
                        .rev()
                        .find_map(|(_, _, pose)| wrist_px(pose))?;
                    if (before[0] - after[0]).hypot(before[1] - after[1]) < height * 0.10 {
                        return None;
                    }
                    let mut samples = nearby()
                        .filter(|(at, _, _)| at.abs_diff(event.frame_index) <= 2)
                        .filter_map(|(at, track, pose)| {
                            wrist_px(pose)?;
                            let mut arm = [[0.0; 3]; 17];
                            arm[elbow] = pose.keypoints[elbow];
                            arm[wrist] = pose.keypoints[wrist];
                            let sample_height =
                                (track.bbox_xyxy_norm[3] - track.bbox_xyxy_norm[1]) * h;
                            let landmark = pose_contact::sampled_body_contact(
                                arm,
                                impact,
                                (w, h),
                                sample_height,
                                radius,
                                settings.pose_min_confidence,
                                precise.pose_max_distance,
                            )?;
                            Some((
                                PoseEvidence {
                                    keypoints: pose.keypoints,
                                    ball_x_norm: impact[0] / w,
                                    ball_y_norm: impact[1] / h,
                                    video_width: w,
                                    video_height: h,
                                    player_bbox_norm: track.bbox_xyxy_norm,
                                },
                                landmark,
                                at,
                            ))
                        });
                    let first = samples.next()?;
                    let second = samples.find(|sample| sample.2 != first.2)?;
                    [first, second].into_iter().min_by(|a, b| {
                        a.1.priority_distance()
                            .total_cmp(&b.1.priority_distance())
                            .then_with(|| {
                                a.2.abs_diff(event.frame_index)
                                    .cmp(&b.2.abs_diff(event.frame_index))
                            })
                    })
                })
                .min_by(|a, b| a.1.priority_distance().total_cmp(&b.1.priority_distance()))
                .map(|best| (player, best.0, best.1, Some(best.2)))
        });
        let candidate = candidates.next()?;
        candidates.next().is_none().then_some(candidate)
    }) else {
        return false;
    };
    if !landmark.joint_indices.iter().all(|i| (7..=10).contains(i)) {
        return false;
    }
    let sample = sample_frame.unwrap_or(event.frame_index);
    let prediction = standing_height(frames, index, player.track_id, h)
        .and_then(|standing_height_px| {
            action_prediction::predict(PositionEvidence {
                ball_y_px: evidence.ball_y_norm * h,
                ball_radius_px: radius,
                player_bbox_px: pixel_bbox(evidence.player_bbox_norm, w, h),
                standing_height_px,
                touch_score: event.probability,
                track_score: player.score,
                context: CourtContext::Unavailable,
            })
        })
        .and_then(|geometry| {
            refine_observed_pose_motion(poses, sample, player.track_id, &evidence, &geometry)
        });
    event.provisional_track_id = Some(player.track_id);
    event.action_prediction = prediction;
    event.body_contact_supported = true;
    event.inferred_body_reach_supported = false;
    event.contact_landmark = Some(landmark);
    event.contact_pose_sample_frame = sample_frame;
    true
}

#[must_use]
pub fn pose_contact_from_nearby_sample(
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    current: &TouchFrame,
    track_id: u64,
    width: u32,
    height: u32,
    settings: TouchSettings,
) -> Option<(PoseEvidence, pose_contact::BodyContact, u64)> {
    let first = frames.first()?.frame_index;
    let (w, h) = (width as f64, height as f64);
    let current_player = current.players.iter().find(|p| p.track_id == track_id)?;
    let current_box = current_player.bbox_xyxy_norm;
    let player_height = (current_box[3] - current_box[1]) * h;
    if player_height < 26.0 || !player_height.is_finite() {
        return None;
    }
    let ball = current
        .selected_ball
        .as_ref()
        .filter(|b| b.passes_ball_score(settings.min_ball_score))?;
    let ball_point = center(ball.bbox_xyxy_norm);
    let ball_px = [ball_point[0] * w, ball_point[1] * h];
    let radius = ((ball.bbox_xyxy_norm[2] - ball.bbox_xyxy_norm[0]) * w
        + (ball.bbox_xyxy_norm[3] - ball.bbox_xyxy_norm[1]) * h)
        * 0.25;
    let mut best: Option<(f64, PoseEvidence, pose_contact::BodyContact, u64)> = None;
    for sample in poses
        .iter()
        .filter(|p| p.frame_index.abs_diff(current.frame_index) <= 3)
    {
        let Some(pose) = sample.players.iter().find(|p| p.track_id == track_id) else {
            continue;
        };
        let Some(sample_player) = sample
            .frame_index
            .checked_sub(first)
            .and_then(|i| frames.get(i as usize))
            .filter(|f| f.frame_index == sample.frame_index)
            .and_then(|f| f.players.iter().find(|p| p.track_id == track_id))
        else {
            continue;
        };
        let bbox = sample_player.bbox_xyxy_norm;
        let dx = (current_box[0] + current_box[2] - bbox[0] - bbox[2]) * 0.5;
        let dy = (current_box[1] + current_box[3] - bbox[1] - bbox[3]) * 0.5;
        let sample_height = (bbox[3] - bbox[1]) * h;
        if sample_height < 26.0 || !sample_height.is_finite() {
            continue;
        }
        let translation_supported = (0.70..=1.40).contains(&(sample_height / player_height))
            && (dx * w).hypot(dy * h) <= player_height * 0.18;
        let mut points = pose.keypoints;
        for point in &mut points {
            if point[2] < settings.pose_min_confidence {
                continue;
            }
            point[0] += dx;
            point[1] += dy;
        }
        let contact = translation_supported
            .then(|| {
                pose_contact::sampled_body_contact(
                    points,
                    ball_px,
                    (w, h),
                    player_height,
                    radius,
                    settings.pose_min_confidence,
                    settings.pose_max_distance,
                )
            })
            .flatten();
        let (contact, points, ball_point, bbox, penalty) = if let Some(contact) = contact {
            (contact, points, ball_point, current_box, 0.0)
        } else {
            if pose.interpolated || sample.frame_index == current.frame_index {
                continue;
            }
            let Some(sample_ball) = frames
                .get((sample.frame_index - first) as usize)
                .and_then(|f| f.selected_ball.as_ref())
                .filter(|b| b.passes_ball_score(settings.min_ball_score))
            else {
                continue;
            };
            let sample_point = center(sample_ball.bbox_xyxy_norm);
            let sample_px = [sample_point[0] * w, sample_point[1] * h];
            if (sample_px[0] - ball_px[0]).hypot(sample_px[1] - ball_px[1]) > player_height * 0.35 {
                continue;
            }
            let sample_radius = ((sample_ball.bbox_xyxy_norm[2] - sample_ball.bbox_xyxy_norm[0])
                * w
                + (sample_ball.bbox_xyxy_norm[3] - sample_ball.bbox_xyxy_norm[1]) * h)
                * 0.25;
            let ball_box = sample_ball.bbox_xyxy_norm;
            let overlaps_player = ball_box[0] <= bbox[2]
                && ball_box[2] >= bbox[0]
                && ball_box[1] <= bbox[3]
                && ball_box[3] >= bbox[1];
            let Some(contact) = pose_contact::sampled_body_contact(
                pose.keypoints,
                sample_px,
                (w, h),
                sample_height,
                sample_radius,
                settings.pose_min_confidence,
                settings.pose_max_distance,
            )
            .filter(|c| {
                c.is_arm_contact()
                    && (overlaps_player
                        || (translation_supported && c.distance_px <= sample_radius * 1.25))
            }) else {
                continue;
            };
            (contact, pose.keypoints, sample_point, bbox, 0.025)
        };
        let rank = contact.priority_distance()
            + penalty
            + 0.002 * sample.frame_index.abs_diff(current.frame_index) as f64
            + if pose.interpolated { 0.03 } else { 0.0 };
        if best.as_ref().is_none_or(|old| rank < old.0) {
            best = Some((
                rank,
                PoseEvidence {
                    keypoints: points,
                    ball_x_norm: ball_point[0],
                    ball_y_norm: ball_point[1],
                    video_width: w,
                    video_height: h,
                    player_bbox_norm: bbox,
                },
                contact,
                sample.frame_index,
            ));
        }
    }
    best.map(|(_, evidence, contact, sample_frame)| (evidence, contact, sample_frame))
}

/// Missing ball at impact is common under a striking hand. Estimate only
/// a *hypothetical contact point* from two authentic VBallNet observations
/// on each side, fitting independent inbound and outbound velocities.
/// Never bridge a trajectory with one straight line across a likely rebound.
fn occluded_ball_impact(
    frames: &[TouchFrame],
    index: usize,
    width: u32,
    height: u32,
    settings: TouchSettings,
) -> Option<([f64; 2], f64, crate::motion::MotionEvidence)> {
    let frame = frames.get(index)?;
    if frame
        .selected_ball
        .as_ref()
        .is_some_and(|ball| ball.is_trajectory_point())
        || index < 9
        || index + 9 >= frames.len()
    {
        return None;
    }
    let (w, h) = (width as f64, height as f64);
    let observed = |i: usize| -> Option<(f64, [f64; 2], f64)> {
        let row = frames.get(i)?;
        let ball = row
            .selected_ball
            .as_ref()
            .filter(|b| b.passes_ball_score(settings.min_ball_score))?;
        let p = center(ball.bbox_xyxy_norm);
        let radius = ((ball.bbox_xyxy_norm[2] - ball.bbox_xyxy_norm[0]) * w
            + (ball.bbox_xyxy_norm[3] - ball.bbox_xyxy_norm[1]) * h)
            * 0.25;
        (radius > 1.0 && radius < 20.0).then_some((
            row.frame_index as f64,
            [p[0] * w, p[1] * h],
            radius,
        ))
    };
    let left = (index - 9..index)
        .rev()
        .filter_map(observed)
        .take(2)
        .collect::<Vec<_>>();
    let right = (index + 1..=index + 9)
        .filter_map(observed)
        .take(2)
        .collect::<Vec<_>>();
    if left.len() != 2 || right.len() != 2 {
        return None;
    }
    let (l1, l2, r1, r2) = (left[0], left[1], right[0], right[1]);
    // Short occlusion, with two close observations on each physical flight.
    if frame.frame_index as f64 - l1.0 > 4.0
        || r1.0 - frame.frame_index as f64 > 4.0
        || l1.0 - l2.0 > 4.0
        || r2.0 - r1.0 > 4.0
        || r1.0 - l1.0 > 7.0
    {
        return None;
    }
    let before = [
        (l1.1[0] - l2.1[0]) / (l1.0 - l2.0),
        (l1.1[1] - l2.1[1]) / (l1.0 - l2.0),
    ];
    let after = [
        (r2.1[0] - r1.1[0]) / (r2.0 - r1.0),
        (r2.1[1] - r1.1[1]) / (r2.0 - r1.0),
    ];
    let (speed_before, speed_after) = (before[0].hypot(before[1]), after[0].hypot(after[1]));
    if speed_before < 2.0 || speed_after < 2.0 || speed_before > 55.0 || speed_after > 55.0 {
        return None;
    }
    let residual = (after[0] - before[0]).hypot(after[1] - before[1]);
    let angle = ((before[0] * after[0] + before[1] * after[1]) / (speed_before * speed_after))
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees();
    // A ball accelerating along its unchanged flight direction is not a
    // player touch, even if its speed increases through a brief dropout.
    // The minimum physical turn is part of the saved global CPU profile.
    if residual < 6.0 || angle < settings.occluded_min_turn_deg {
        return None;
    }
    let t = frame.frame_index as f64;
    let inbound = [
        l1.1[0] + before[0] * (t - l1.0),
        l1.1[1] + before[1] * (t - l1.0),
    ];
    let outbound = [
        r1.1[0] - after[0] * (r1.0 - t),
        r1.1[1] - after[1] * (r1.0 - t),
    ];
    // The two real-flight extrapolations must converge within a bounded
    // one-ball-width tolerance. Fast hits can place the inferred physical
    // collision between the nearest sampled frames.
    if (inbound[0] - outbound[0]).hypot(inbound[1] - outbound[1]) > 42.0 {
        return None;
    }
    let impact = [
        (inbound[0] + outbound[0]) * 0.5,
        (inbound[1] + outbound[1]) * 0.5,
    ];
    if !(0.0..=w).contains(&impact[0]) || !(0.0..=h).contains(&impact[1]) {
        return None;
    }
    let radius = (l1.2 + r1.2) * 0.5;
    Some((
        impact,
        radius,
        crate::motion::MotionEvidence {
            motion_frame: frame.frame_index as i64,
            speed_before,
            speed_after,
            angle,
            residual,
        },
    ))
}

/// A pose overlap is not a Touch if the velocity break belongs to a
/// *later* frame. Test the immediate observed flight on both sides; this
/// rejects anticipatory contacts during otherwise smooth acceleration while
/// retaining an independently observed reversal at the actual impact.
fn local_observed_velocity_break(
    frames: &[TouchFrame],
    index: usize,
    width: f64,
    height: f64,
) -> Option<f64> {
    let point = |at: usize| -> Option<[f64; 2]> {
        let ball = frames.get(at)?.selected_ball.as_ref()?;
        if !ball.is_trajectory_point() {
            return None;
        }
        let p = center(ball.bbox_xyxy_norm);
        Some([p[0] * width, p[1] * height])
    };
    let left = point(index.checked_sub(3)?)?;
    let left_near = point(index.checked_sub(1)?)?;
    let right_near = point(index + 1)?;
    let right = point(index + 3)?;
    let before = [
        (left_near[0] - left[0]) * 0.5,
        (left_near[1] - left[1]) * 0.5,
    ];
    let after = [
        (right[0] - right_near[0]) * 0.5,
        (right[1] - right_near[1]) * 0.5,
    ];
    // Allow gravity-induced acceleration, but not a large nonlinear turn
    // from the natural ballistic arc alone.
    Some((after[0] - before[0]).hypot(after[1] - before[1] - 4.0))
}

/// Distinguish a pose overlap during descending ball flight from the later
/// actual rebound. Check the next three independently observed VBallNet
/// samples, skipping dropouts; they must continue descending together.
fn still_descending_after_pose_overlap(frames: &[TouchFrame], index: usize) -> bool {
    let Some(ball) = frames
        .get(index)
        .and_then(|f| f.selected_ball.as_ref())
        .filter(|b| b.is_trajectory_point())
    else {
        return false;
    };
    let mut y_previous = center(ball.bbox_xyxy_norm)[1];
    let mut descent_count = 0usize;
    for frame in frames.iter().skip(index + 1).take(5) {
        let Some(ball) = frame
            .selected_ball
            .as_ref()
            .filter(|b| b.is_trajectory_point())
        else {
            continue;
        };
        let y = center(ball.bbox_xyxy_norm)[1];
        if y <= y_previous {
            return false;
        }
        y_previous = y;
        descent_count += 1;
        if descent_count >= 3 {
            return true;
        }
    }
    false
}

/// A later trajectory change cannot certify an earlier pose overlap.
/// Missing nearby VBallNet observations are absence of evidence, not proof
/// of an impact. A true impact at its own motion frame is not restricted.
fn unsupported_anticipated_impact(
    frames: &[TouchFrame],
    index: usize,
    motion_frame: i64,
    width: f64,
    height: f64,
) -> bool {
    (motion_frame > index as i64 && still_descending_after_pose_overlap(frames, index))
        || (motion_frame > index as i64 + 2
            && local_observed_velocity_break(frames, index, width, height)
                .is_none_or(|residual| residual < 12.0))
}

pub fn evaluate_pose_block(
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    width: u32,
    height: u32,
    emit_start: u64,
    emit_end: u64,
    settings: TouchSettings,
) -> Result<Vec<PhysicalTouchCandidate>, String> {
    settings.validate()?;
    if frames.is_empty()
        || frames.len() > 1200
        || !(64..=16384).contains(&width)
        || !(64..=16384).contains(&height)
        || poses
            .windows(2)
            .any(|p| p[0].frame_index >= p[1].frame_index)
    {
        return Err("Invalid pose touch block".into());
    }
    let first = frames[0].frame_index;
    let end = first
        .checked_add(frames.len() as u64)
        .ok_or("Frame overflow")?;
    if emit_start < first
        || emit_end > end
        || emit_start > emit_end
        || frames
            .iter()
            .enumerate()
            .any(|(i, f)| f.frame_index != first + i as u64)
    {
        return Err("Invalid pose touch frame range".into());
    }
    let (w, h) = (width as f64, height as f64);
    let balls: Vec<_> = frames
        .iter()
        .filter_map(|f| {
            let ball = f.selected_ball.as_ref()?;
            if !ball.is_trajectory_point() {
                return None;
            }
            let p = center(ball.bbox_xyxy_norm);
            Some(BallObservation {
                frame: (f.frame_index - first) as i64,
                x: p[0] * w,
                y: p[1] * h,
            })
        })
        .collect();
    let mut result = Vec::new();
    for (index, frame) in frames.iter().enumerate() {
        if !geometry::stable_pose_ball_source(frames, index)
            || geometry::motion_window_has_outlier(frames, index, w, h)
        {
            continue;
        }
        let Some(ball) = frame
            .selected_ball
            .as_ref()
            .filter(|b| b.is_trajectory_point())
        else {
            continue;
        };
        // Brief, explicitly discarded localization islands may span six to nine
        // frames. Both sides still require real, same-source ball samples.
        let motion_config = pose_motion_config(settings);
        // Pose/ball overlap identifies the contact timestamp. The fitted
        // trajectory kink can peak a few frames later because velocity is
        // estimated from multiple observations. Keep the real contact frame
        // and look for independent motion evidence within 0.1 second.
        let Some(motion) = ball_motion_change(&balls, index as i64, 3, motion_config) else {
            continue;
        };
        // The wider pose-motion search can find a collision up to three
        // frames *after* the proposed overlap. In that case only keep an
        // earlier pose hit if its own observed local trajectory also breaks.
        if unsupported_anticipated_impact(frames, index, motion.motion_frame, w, h) {
            continue;
        }
        let point = center(ball.bbox_xyxy_norm);
        let ball_px = [point[0] * w, point[1] * h];
        let mut best: Option<(f64, u64, PoseEvidence, pose_contact::BodyContact)> = None;
        for player in &frame.players {
            let Some((evidence, distance)) = pose_contact_at_frame(
                frames,
                poses,
                frame,
                player.track_id,
                width,
                height,
                settings,
            ) else {
                continue;
            };
            if best.as_ref().is_none_or(|candidate| {
                distance.priority_distance() < candidate.3.priority_distance()
            }) {
                best = Some((
                    distance.normalized_distance,
                    player.track_id,
                    evidence,
                    distance,
                ));
            }
        }
        let Some((distance, track_id, evidence, landmark)) = best else {
            continue;
        };
        let Some(player) = frame.players.iter().find(|p| p.track_id == track_id) else {
            continue;
        };
        let bbox = pixel_bbox(player.bbox_xyxy_norm, w, h);
        let radius = ((ball.bbox_xyxy_norm[2] - ball.bbox_xyxy_norm[0]) * w
            + (ball.bbox_xyxy_norm[3] - ball.bbox_xyxy_norm[1]) * h)
            * 0.25;
        let score = (0.45
            + 0.2 * (1.0 - distance / settings.pose_max_distance)
            + 0.15 * ball.score
            + 0.1 * player.score)
            .clamp(0.0, 0.9);
        let action_prediction = standing_height(frames, index, track_id, h)
            .and_then(|standing| {
                action_prediction::predict(PositionEvidence {
                    ball_y_px: ball_px[1],
                    ball_radius_px: radius,
                    player_bbox_px: bbox,
                    standing_height_px: standing,
                    touch_score: score,
                    track_score: player.score,
                    context: CourtContext::Unavailable,
                })
            })
            .and_then(|geometry| {
                refine_observed_pose_motion(
                    poses,
                    frame.frame_index,
                    track_id,
                    &evidence,
                    &geometry,
                )
            });
        result.push(PhysicalTouchCandidate {
            frame_index: frame.frame_index,
            provisional_track_id: Some(track_id),
            probability: score,
            ball_x_px: ball_px[0],
            ball_y_px: ball_px[1],
            motion_frame_index: first + motion.motion_frame as u64,
            direction_change_deg: motion.angle,
            speed_before_px_frame: motion.speed_before,
            speed_after_px_frame: motion.speed_after,
            velocity_residual_px_frame: motion.residual,
            technique: "unknown_touch",
            action_prediction,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: true,
            contact_landmark: Some(landmark),
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: false,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        });
    }
    // Independent occlusion branch. It never alters original ball frames.
    // Every inferred collision requires a real track, a bracketing COCO17
    // body segment and a convergent pair of measured ball flights.
    for (index, frame) in frames.iter().enumerate() {
        let Some((point, radius, motion)) =
            occluded_ball_impact(frames, index, width, height, settings)
        else {
            continue;
        };
        let mut best: Option<(f64, u64, PoseEvidence, pose_contact::BodyContact)> = None;
        for player in &frame.players {
            let Some((evidence, distance)) = pose_contact_with_ball(
                frames,
                poses,
                frame,
                player.track_id,
                (width, height),
                settings,
                Some((point, radius)),
            ) else {
                continue;
            };
            if best.as_ref().is_none_or(|candidate| {
                distance.priority_distance() < candidate.3.priority_distance()
            }) {
                best = Some((
                    distance.normalized_distance,
                    player.track_id,
                    evidence,
                    distance,
                ));
            }
        }
        // If COCO17 joints disappear during a jump, keep a lower-confidence
        // reach hypothesis rather than silently dropping a genuine trajectory
        // kink. The body must be a stable, already tracked person, never a
        // fleeting duplicate or an arbitrary neighboring detection.
        let reach_candidate = if best.is_none() && !settings.require_pose {
            frame
                .players
                .iter()
                .filter_map(|player| {
                    let bb = pixel_bbox(player.bbox_xyxy_norm, w, h);
                    let height = bb[3] - bb[1];
                    if height < 25.0 {
                        return None;
                    }
                    let continuity = frames[index.saturating_sub(6)..(index + 7).min(frames.len())]
                        .iter()
                        .filter(|row| row.players.iter().any(|p| p.track_id == player.track_id))
                        .count();
                    if continuity < 6 {
                        return None;
                    }
                    // A fully extended attack can meet the ball above a cropped
                    // torso box; geometry alone remains an unconfirmed proposal.
                    let top = bb[1] - 0.55 * height;
                    let bottom = bb[3] + 0.10 * height;
                    let margin = 0.28 * (bb[2] - bb[0]);
                    if point[0] < bb[0] - margin
                        || point[0] > bb[2] + margin
                        || point[1] < top
                        || point[1] > bottom
                    {
                        return None;
                    }
                    let head_distance =
                        (point[0] - (bb[0] + bb[2]) * 0.5).abs() / (bb[2] - bb[0]).max(1.0);
                    Some((head_distance - 0.15 * player.score, player.track_id))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
        } else {
            None
        };
        let (track_id, distance, witness, landmark) =
            if let Some((distance, track_id, evidence, landmark)) = best {
                (track_id, distance, Some(evidence), Some(landmark))
            } else if let Some((_, track_id)) = reach_candidate {
                (track_id, settings.pose_max_distance * 0.8, None, None)
            } else {
                continue;
            };
        let Some(player) = frame.players.iter().find(|p| p.track_id == track_id) else {
            continue;
        };
        let bbox = pixel_bbox(player.bbox_xyxy_norm, w, h);
        let score = if witness.is_some() {
            (0.48 + 0.20 * (1.0 - distance / settings.pose_max_distance) + 0.12 * player.score)
                .clamp(0.0, 0.85)
        } else {
            (0.49 + 0.12 * player.score + 0.07 * (motion.residual / 30.0).min(1.0)).clamp(0.0, 0.70)
        };
        let action_prediction = standing_height(frames, index, track_id, h)
            .and_then(|standing| {
                action_prediction::predict(PositionEvidence {
                    ball_y_px: point[1],
                    ball_radius_px: radius,
                    player_bbox_px: bbox,
                    standing_height_px: standing,
                    touch_score: score,
                    track_score: player.score,
                    context: CourtContext::Unavailable,
                })
            })
            .and_then(|geometry| {
                let evidence = witness.as_ref()?;
                refine_observed_pose_motion(poses, frame.frame_index, track_id, evidence, &geometry)
            });
        result.push(PhysicalTouchCandidate {
            frame_index: frame.frame_index,
            provisional_track_id: Some(track_id),
            probability: score,
            ball_x_px: point[0],
            ball_y_px: point[1],
            motion_frame_index: frame.frame_index,
            direction_change_deg: motion.angle,
            speed_before_px_frame: motion.speed_before,
            speed_after_px_frame: motion.speed_after,
            velocity_residual_px_frame: motion.residual,
            technique: "unknown_touch",
            action_prediction,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: witness.is_some(),
            contact_landmark: landmark,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: true,
            inferred_body_reach_supported: witness.is_none(),
            athlete_identity_verified: false,
        });
    }
    let mut unique = deduplicate_pose_events(result, settings);
    unique.retain(|event| event.frame_index >= emit_start && event.frame_index < emit_end);
    Ok(unique)
}

#[cfg(test)]
mod tests {
    #[test]
    fn smoothing_window_is_used_by_pose_motion() {
        let default = TouchSettings::default();
        let customized = TouchSettings {
            smooth: 11,
            ..default
        };
        assert_eq!(pose_motion_config(default).velocity_window, 5);
        assert_eq!(pose_motion_config(customized).velocity_window, 11);
        assert_eq!(
            pose_motion_config(TouchSettings {
                smooth: 1,
                ..default
            })
            .velocity_window,
            2
        );
    }

    use super::*;
    use crate::touch_pipeline::{TouchBall, TouchPlayer};

    #[test]
    fn held_or_slightly_raised_lower_platform_is_a_dig() {
        use crate::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
        for (start, step) in [(-0.30_f64, 0.0), (-0.30, 0.005), (0.0, 0.0), (-0.04, 0.04)] {
            let window: JointWindow = std::array::from_fn(|i| {
                let angle = start + i as f64 * step;
                let mut row = [[0.0; 3]; 17];
                row[0] = [0.50, 0.42, 0.9];
                for (s, el, w, x) in [(5, 7, 9, 0.485), (6, 8, 10, 0.515)] {
                    row[s] = [x, 0.48, 0.9];
                    row[el] = [x + 0.07 * angle.cos(), 0.48 - 0.07 * angle.sin(), 0.9];
                    row[w] = [x + 0.14 * angle.cos(), 0.48 - 0.14 * angle.sin(), 0.9];
                }
                row
            });
            let impact = window[CONTACT_POSE_RADIUS];
            let evidence = PoseEvidence {
                keypoints: impact,
                ball_x_norm: impact[9][0] + 0.015,
                ball_y_norm: impact[9][1],
                video_width: 1000.0,
                video_height: 1000.0,
                player_bbox_norm: [0.4, 0.35, 0.7, 0.75],
            };
            let geometry = ActionPrediction {
                kind: ActionKind::Dig,
                method: PredictionMethod::ContactGeometryV1,
                evidence_score: 0.9,
                depth_ratio: 0.3,
                posture_ratio: 0.4,
            };
            assert_eq!(
                classify_joint_window(&window, &evidence, &geometry, false).map(|p| p.kind),
                Some(ActionKind::Dig),
                "step {step}"
            );
            assert!(classify_joint_window(&window, &evidence, &geometry, true).is_none());
            let distant = PoseEvidence {
                ball_x_norm: 0.1,
                ..evidence
            };
            assert!(forearm_receive_platform(&window, &distant, &geometry).is_none());
            let mut bent = window;
            for row in &mut bent {
                row[7][0] -= 0.12;
            }
            assert!(forearm_receive_platform(&bent, &evidence, &geometry).is_none());
            let mut separated = window;
            for row in &mut separated {
                row[10][0] += 0.08;
            }
            assert!(forearm_receive_platform(&separated, &evidence, &geometry).is_none());
            let mut missing = window;
            for row in &mut missing[CONTACT_POSE_RADIUS + 1..] {
                row[8][2] = 0.0;
            }
            assert!(forearm_receive_platform(&missing, &evidence, &geometry).is_none());
        }
    }
    #[test]
    fn raised_straight_joined_forearms_are_a_dig_not_an_overhead_set() {
        use crate::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
        let window: JointWindow = std::array::from_fn(|i| {
            let angle = -0.55 + i as f64 * 0.15;
            let mut row = [[0.0; 3]; 17];
            row[0] = [0.50, 0.42, 0.9];
            for (s, el, w, x) in [(5, 7, 9, 0.485), (6, 8, 10, 0.515)] {
                row[s] = [x, 0.48, 0.9];
                row[el] = [x + 0.07 * angle.cos(), 0.48 - 0.07 * angle.sin(), 0.9];
                row[w] = [x + 0.14 * angle.cos(), 0.48 - 0.14 * angle.sin(), 0.9];
            }
            row
        });
        let evidence = PoseEvidence {
            keypoints: window[CONTACT_POSE_RADIUS],
            ball_x_norm: window[CONTACT_POSE_RADIUS][9][0] + 0.015,
            ball_y_norm: window[CONTACT_POSE_RADIUS][9][1],
            video_width: 1000.0,
            video_height: 1000.0,
            player_bbox_norm: [0.4, 0.35, 0.7, 0.75],
        };
        let geometry = ActionPrediction {
            kind: ActionKind::OverheadPass,
            method: PredictionMethod::ContactGeometryV1,
            evidence_score: 0.9,
            depth_ratio: -0.1,
            posture_ratio: 0.4,
        };
        assert_eq!(
            classify_joint_window(&window, &evidence, &geometry, false).map(|p| p.kind),
            Some(ActionKind::Dig)
        );
        assert!(classify_joint_window(&window, &evidence, &geometry, true).is_none());
        let mut bent = window;
        for row in &mut bent[..=CONTACT_POSE_RADIUS] {
            for (s, el, w) in [(5, 7, 9), (6, 8, 10)] {
                row[el][0] = row[s][0] - 0.06;
                row[el][1] = (row[s][1] + row[w][1]) * 0.5;
            }
        }
        assert!(forearm_receive_platform(&bent, &evidence, &geometry).is_none());
        let mut separated = window;
        for row in &mut separated {
            row[10][0] += 0.08;
        }
        assert!(forearm_receive_platform(&separated, &evidence, &geometry).is_none());
        let mut missing = window;
        for row in &mut missing[CONTACT_POSE_RADIUS + 1..] {
            row[8][2] = 0.0;
        }
        assert!(forearm_receive_platform(&missing, &evidence, &geometry).is_none());
        let mut falling = window;
        falling.reverse();
        assert!(forearm_receive_platform(&falling, &evidence, &geometry).is_none());
    }
    #[test]
    fn td003_joint_gaps_are_interpolated_independently_inside_contact_window() {
        let row = |frame_index, x: f64, missing: usize, track_id, interpolated| {
            let mut keypoints = [[x, 0.5, 0.9]; 17];
            keypoints[missing][2] = 0.1;
            PoseFrame {
                frame_index,
                players: vec![PosePlayer {
                    track_id,
                    keypoints,
                    interpolated,
                }],
            }
        };
        let rows = [
            row(11, 0.1, 0, 3, false),
            row(16, 0.2, 10, 3, false),
            row(18, 0.3, 9, 3, false),
            row(20, 0.9, 0, 4, false),
            row(21, 0.9, 0, 3, true),
            row(22, 0.5, 10, 3, false),
            row(24, 0.6, 9, 3, false),
            row(29, 0.9, 0, 3, false),
        ];
        let (before, after) = observed_pose_motion(&rows, 20, 3).unwrap();
        assert!((before[9][0] - 0.35).abs() < 1e-9);
        assert!((after[9][0] - 0.45).abs() < 1e-9);
        assert!((before[10][0] - 0.35).abs() < 1e-9);
        assert!((after[10][0] - 0.45).abs() < 1e-9);
        let outside = [row(11, 0.1, 0, 3, false), row(29, 0.9, 0, 3, false)];
        assert!(observed_pose_motion(&outside, 20, 3).is_none());
    }
    #[test]
    fn td003_joint_window_never_extrapolates_or_uses_synthetic_observations() {
        let row = |frame_index, x: f64, interpolated| {
            let mut keypoints = [[x, 0.5, 0.9]; 17];
            if frame_index == 20 {
                keypoints[9] = [0.99, 0.99, 0.1];
                keypoints[10] = [0.99, 0.99, 0.1];
            }
            if frame_index > 20 {
                keypoints[10][2] = 0.1;
            }
            PoseFrame {
                frame_index,
                players: vec![PosePlayer {
                    track_id: 3,
                    keypoints,
                    interpolated,
                }],
            }
        };
        let rows = [
            row(11, 0.1, false),
            row(18, 0.2, false),
            row(19, 0.99, true),
            row(20, 0.4, false),
            row(22, 0.6, false),
            row(29, 0.9, false),
        ];
        let window = contact_joint_window(&rows, 20, 3, CONTACT_POSE_CONFIDENCE);
        assert_eq!(window.len(), 17);
        assert!((window[8][9][0] - 0.4).abs() < 1e-9);
        assert!((window[7][9][0] - 0.3).abs() < 1e-9);
        assert_eq!(window[8][10][2], 0.0);
        assert_eq!(window[0][9][2], 0.0);
        assert_eq!(window[16][9][2], 0.0);
        assert_eq!(window[8][5], [0.4, 0.5, 0.9]);
    }
    #[test]
    fn td003_nearby_pose_does_not_shift_contact_window() {
        use crate::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
        let mut points = [[0.5, 0.5, 0.0]; 17];
        points[0] = [0.52, 0.36, 0.9];
        points[5] = [0.58, 0.43, 0.9];
        points[6] = [0.48, 0.43, 0.9];
        points[7] = [0.61, 0.45, 0.9];
        points[8] = [0.43, 0.37, 0.9];
        points[9] = [0.57, 0.46, 0.9];
        points[10] = [0.44, 0.31, 0.9];
        let evidence = PoseEvidence {
            keypoints: points,
            ball_x_norm: 0.43,
            ball_y_norm: 0.27,
            video_width: 1000.0,
            video_height: 1000.0,
            player_bbox_norm: [0.35, 0.30, 0.65, 0.80],
        };
        let geometry = ActionPrediction {
            kind: ActionKind::OverheadPass,
            evidence_score: 0.85,
            method: PredictionMethod::ContactGeometryV1,
            depth_ratio: 0.1,
            posture_ratio: 0.4,
        };
        let rows = [
            (6, [0.48, 0.35, 0.9]),
            (9, [0.48, 0.35, 0.9]),
            (11, [0.48, 0.30, 0.9]),
            (12, [0.47, 0.30, 0.9]),
            (13, points[10]),
            (14, [0.43, 0.30, 0.9]),
            (15, [0.49, 0.34, 0.9]),
            (17, [0.49, 0.36, 0.9]),
        ]
        .map(|(frame_index, wrist)| {
            let mut keypoints = points;
            keypoints[10] = wrist;
            PoseFrame {
                frame_index,
                players: vec![PosePlayer {
                    track_id: 3,
                    keypoints,
                    interpolated: false,
                }],
            }
        });
        assert_ne!(
            refine_contact_pose_motion(&rows, 10, None, 3, &evidence, &geometry).map(|p| p.kind),
            Some(ActionKind::Attack)
        );
        assert_eq!(
            refine_contact_pose_motion(&rows, 13, Some(13), 3, &evidence, &geometry)
                .map(|p| p.kind),
            Some(ActionKind::Attack)
        );
        assert_eq!(
            refine_contact_pose_motion(&rows, 10, None, 3, &evidence, &geometry),
            refine_contact_pose_motion(&rows, 10, Some(13), 3, &evidence, &geometry),
        );
        let mut wrong_track = rows.clone();
        for row in &mut wrong_track {
            if row.frame_index > 13 {
                row.players[0].track_id = 4;
            }
        }
        assert_ne!(
            refine_contact_pose_motion(&wrong_track, 13, Some(13), 3, &evidence, &geometry)
                .map(|p| p.kind),
            Some(ActionKind::Attack)
        );
    }

    #[test]
    fn volley_20_7s_ballistic_acceleration_during_occlusion_is_not_contact() {
        // Genuine observations in saved new3 around the remote VBallNet
        // false localization at 622; a missing observation must not turn
        // gravity-driven speed growth into an impact.
        let observations = [
            (619, [0.533, 0.406]),
            (620, [0.531, 0.427]),
            (621, [0.529, 0.441]),
            (623, [0.525, 0.510]),
            (624, [0.521, 0.535]),
            (625, [0.521, 0.580]),
        ];
        let mut frames = (613..636u64)
            .map(|frame_index| TouchFrame {
                frame_index,
                players: vec![],
                selected_ball: None,
            })
            .collect::<Vec<_>>();
        for (frame_index, p) in observations {
            frames[(frame_index - 613) as usize].selected_ball = Some(TouchBall {
                source_model: "vballnet".into(),
                score: 0.65,
                bbox_xyxy_norm: [p[0] - 0.005, p[1] - 0.006, p[0] + 0.005, p[1] + 0.006],
            });
        }
        let at = (622 - 613) as usize;
        let diagnostic = occluded_ball_impact(
            &frames,
            at,
            1280,
            720,
            TouchSettings {
                occluded_min_turn_deg: 0.0,
                ..TouchSettings::default()
            },
        );
        assert!(
            diagnostic.is_some(),
            "speed-only false witness must be reproducible"
        );
        assert!(
            occluded_ball_impact(&frames, at, 1280, 720, TouchSettings::default()).is_none(),
            "The saved global turning threshold must reject this ballistic gap"
        );
    }

    #[test]
    fn volley_20_7s_missing_vballnet_never_authorizes_future_impact() {
        // Original tracked positions at 619-631, including VBallNet's
        // remote right-edge false positives at 622, 627 and 630. Their
        // repaired touch-input observations are absent, not real impacts.
        let observed = [
            (619, Some([0.533, 0.406])),
            (620, Some([0.531, 0.427])),
            (621, Some([0.529, 0.441])),
            (622, None),
            (623, Some([0.525, 0.510])),
            (624, Some([0.521, 0.535])),
            (625, Some([0.521, 0.580])),
            (626, Some([0.518, 0.604])),
            (627, None),
            (628, Some([0.508, 0.701])),
            (629, Some([0.508, 0.743])),
            (630, None),
            (631, None),
        ];
        let frames = observed
            .into_iter()
            .map(|(frame_index, xy)| TouchFrame {
                frame_index,
                selected_ball: xy.map(|p| TouchBall {
                    source_model: "vballnet".to_string(),
                    score: 0.65,
                    bbox_xyxy_norm: [p[0] - 0.005, p[1] - 0.005, p[0] + 0.005, p[1] + 0.005],
                }),
                players: vec![],
            })
            .collect::<Vec<_>>();
        let at_625 = 625 - 619;
        assert_eq!(
            local_observed_velocity_break(&frames, at_625, 1280.0, 720.0),
            None,
            "The source has an absent 622 observation"
        );
        assert!(
            still_descending_after_pose_overlap(&frames, 624 - 619),
            "624 is still on the descending flight, not a contact"
        );
        assert!(
            unsupported_anticipated_impact(&frames, 624 - 619, 626 - 619, 1280.0, 720.0),
            "Earlier pose overlap must not borrow the later 626 motion peak"
        );
        assert!(
            unsupported_anticipated_impact(&frames, at_625, 628 - 619, 1280.0, 720.0),
            "The frame-628 reversal must not be borrowed by frame 625"
        );
        assert!(
            !unsupported_anticipated_impact(&frames, 630 - 619, 630 - 619, 1280.0, 720.0),
            "Contact at its own motion frame is unaffected"
        );
    }

    #[test]
    fn straight_ball_near_pose_at_38_4s_does_not_claim_later_attack() {
        let samples = [
            [0.520, 0.417],
            [0.529, 0.438],
            [0.537, 0.451],
            [0.549, 0.479],
            [0.555, 0.503],
            [0.570, 0.535],
            [0.576, 0.563],
            [0.588, 0.590],
            [0.600, 0.625],
            [0.611, 0.670],
            [0.619, 0.698],
            [0.621, 0.660],
            [0.627, 0.649],
            [0.631, 0.601],
            [0.631, 0.556],
        ];
        let frames = samples
            .iter()
            .enumerate()
            .map(|(i, p)| TouchFrame {
                frame_index: 1147 + i as u64,
                selected_ball: Some(TouchBall {
                    source_model: "vballnet".to_owned(),
                    score: 0.65,
                    bbox_xyxy_norm: [p[0] - 0.005, p[1] - 0.005, p[0] + 0.005, p[1] + 0.005],
                }),
                players: vec![],
            })
            .collect::<Vec<_>>();
        let local_false = local_observed_velocity_break(&frames, 5, 1280.0, 720.0).unwrap();
        let local_rebound = local_observed_velocity_break(&frames, 10, 1280.0, 720.0).unwrap();
        assert!(local_false < 12.0, "smooth frame 1152: {local_false}");
        assert!(
            local_rebound > 12.0,
            "real frame 1157 rebound: {local_rebound}"
        );
    }

    #[test]
    fn volley_23_4s_rebound_through_ball_dropout_is_provisional_touch() {
        // Coordinates are from the saved new3 VBallNet replay at 695..708.
        // Frames 697..700 were a remote false localization, suppressed
        // before reaching this detector. COCO17 is unavailable at the impact.
        let mut frames = (690..715u64)
            .map(|frame_index| TouchFrame {
                frame_index,
                players: vec![TouchPlayer {
                    track_id: 8,
                    score: 0.74,
                    bbox_xyxy_norm: [0.448, 0.452, 0.493, 0.605],
                    touch_probability: None,
                }],
                selected_ball: None,
            })
            .collect::<Vec<_>>();
        let evidence = [
            (695, [0.477, 0.372]),
            (696, [0.475, 0.382]),
            (701, [0.443, 0.354]),
            (702, [0.430, 0.347]),
            (707, [0.389, 0.337]),
            (708, [0.385, 0.337]),
        ];
        for (frame, point) in evidence {
            frames[frame - 690].selected_ball = Some(crate::touch_pipeline::TouchBall {
                source_model: "vballnet".to_owned(),
                score: 0.72,
                bbox_xyxy_norm: [
                    point[0] - 0.005,
                    point[1] - 0.008,
                    point[0] + 0.005,
                    point[1] + 0.008,
                ],
            });
        }
        let events = evaluate_pose_block(
            &frames,
            &[],
            1280,
            720,
            695,
            709,
            TouchSettings {
                require_pose: true,
                ..TouchSettings::default()
            },
        )
        .unwrap();
        assert!(
            events.is_empty(),
            "Without a body landmark the impact is not a final touch"
        );
        let events = evaluate_pose_block(
            &frames,
            &[],
            1280,
            720,
            695,
            709,
            TouchSettings {
                require_pose: false,
                ..TouchSettings::default()
            },
        )
        .unwrap();
        assert!(
            events
                .iter()
                .any(|event| (697..=700).contains(&event.frame_index)
                    && event.provisional_track_id == Some(8)
                    && event.ball_occluded_at_contact
                    && event.inferred_body_reach_supported
                    && !event.body_contact_supported),
            "a jump-contact trajectory kink may yield an unverified tracked Touch: {events:?}"
        );
        // The same physical kink without an observed player must NOT become a Touch.
        for frame in &mut frames {
            frame.players.clear();
        }
        assert!(evaluate_pose_block(
            &frames,
            &[],
            1280,
            720,
            695,
            709,
            TouchSettings {
                require_pose: true,
                ..TouchSettings::default()
            }
        )
        .unwrap()
        .is_empty());
    }

    fn sparse_rebound(rebound: bool) -> (Vec<TouchFrame>, Vec<PoseFrame>) {
        let frames = (0..80u64)
            .map(|frame_index| {
                let x = if rebound && frame_index > 32 {
                    0.20 + 32.0 * 0.008 - (frame_index - 32) as f64 * 0.008
                } else {
                    0.20 + frame_index as f64 * 0.008
                };
                TouchFrame {
                    frame_index,
                    players: vec![TouchPlayer {
                        track_id: 42,
                        score: 0.95,
                        touch_probability: None,
                        bbox_xyxy_norm: [0.30, 0.12, 0.60, 0.75],
                    }],
                    selected_ball: [28, 30, 32, 34, 36].contains(&frame_index).then_some(
                        TouchBall {
                            source_model: "vballnet".into(),
                            score: 0.96,
                            bbox_xyxy_norm: [x, 0.35, x + 0.02, 0.38],
                        },
                    ),
                }
            })
            .collect();
        let poses = [(28, 0.42), (32, 0.466), (36, 0.50)]
            .into_iter()
            .map(|(frame_index, wrist_x)| {
                let mut keypoints = [[0.0; 3]; 17];
                keypoints[9] = [wrist_x, 0.365, 0.97];
                PoseFrame {
                    frame_index,
                    players: vec![PosePlayer {
                        track_id: 42,
                        keypoints,
                        interpolated: false,
                    }],
                }
            })
            .collect();
        (frames, poses)
    }

    #[test]
    fn simultaneous_other_players_foot_does_not_steal_hand_touch() {
        let (mut frames, mut poses) = sparse_rebound(true);
        for frame in &mut frames {
            let mut other = frame.players[0].clone();
            other.track_id = 17;
            frame.players.insert(0, other);
        }
        for sample in &mut poses {
            let mut hand = sample.players[0].clone();
            hand.keypoints[9][0] = match sample.frame_index {
                28 => 0.35,
                32 => 0.476,
                _ => 0.60,
            };
            let mut foot = hand.clone();
            foot.track_id = 17;
            foot.keypoints = [[0.0; 3]; 17];
            foot.keypoints[15] = [
                match sample.frame_index {
                    28 => 0.30,
                    32 => 0.466,
                    _ => 0.60,
                },
                0.365,
                0.97,
            ];
            sample.players = vec![foot, hand];
        }
        let settings = TouchSettings::default();
        let hand = pose_contact_at_frame(&frames, &poses, &frames[32], 42, 640, 360, settings)
            .expect("measured hand")
            .1;
        let foot = pose_contact_at_frame(&frames, &poses, &frames[32], 17, 640, 360, settings)
            .expect("measured foot")
            .1;
        assert!(hand.distance_px > foot.distance_px);
        assert!(hand.priority_distance() < foot.priority_distance());
        let events = evaluate_pose_block(&frames, &poses, 640, 360, 29, 36, settings)
            .expect("pose evaluation");
        assert!(
            events
                .iter()
                .any(|event| event.provisional_track_id == Some(42)
                    && event
                        .contact_landmark
                        .is_some_and(|point| point.is_arm_contact())),
            "the hand track must win: {events:?}"
        );
    }

    #[test]
    fn nearby_pose_sample_rescues_contact_without_both_temporal_pose_sides() {
        let (frames, poses) = sparse_rebound(true);
        let exact = vec![poses.iter().find(|p| p.frame_index == 32).unwrap().clone()];
        let settings = TouchSettings::default();
        assert!(
            pose_contact_at_frame(&frames, &exact, &frames[32], 42, 640, 360, settings).is_none()
        );
        let (_, contact, source_frame) =
            pose_contact_from_nearby_sample(&frames, &exact, &frames[32], 42, 640, 360, settings)
                .expect("same-track sampled wrist near observed rebound should be recoverable");
        assert_eq!(source_frame, 32);
        assert!(contact.valid(640, 360));
        assert!(contact.distance_px < 20.0);
        assert!(pose_contact_from_nearby_sample(
            &frames,
            &exact,
            &frames[32],
            99,
            640,
            360,
            settings,
        )
        .is_none());
        let mut remote = exact.clone();
        remote[0].players[0].keypoints.fill([0.91, 0.91, 0.95]);
        assert!(pose_contact_from_nearby_sample(
            &frames,
            &remote,
            &frames[32],
            42,
            640,
            360,
            settings,
        )
        .is_none());
    }

    #[test]
    fn nearby_pose_contact_matches_ball_and_wrist_at_same_time() {
        let (mut frames, _) = sparse_rebound(true);
        let sample = &mut frames[34];
        sample.selected_ball.as_mut().unwrap().bbox_xyxy_norm = [0.35, 0.35, 0.37, 0.38];
        let mut keypoints = [[0.0; 3]; 17];
        keypoints[9] = [0.36, 0.365, 0.97];
        let poses = vec![PoseFrame {
            frame_index: 34,
            players: vec![PosePlayer {
                track_id: 42,
                keypoints,
                interpolated: false,
            }],
        }];
        let (_, contact, frame) = pose_contact_from_nearby_sample(
            &frames,
            &poses,
            &frames[32],
            42,
            640,
            360,
            TouchSettings::default(),
        )
        .unwrap();
        assert_eq!(frame, 34);
        assert!(contact.is_arm_contact());
        assert!(contact.distance_px < 1.0);
    }

    #[test]
    fn unique_rebound_without_visible_wrists_stays_unknown_touch() {
        let (mut frames, _) = sparse_rebound(true);
        frames[32].selected_ball = None;
        let mut event = PhysicalTouchCandidate {
            frame_index: 32,
            motion_frame_index: 32,
            provisional_track_id: None,
            probability: 0.70,
            ball_x_px: 298.0,
            ball_y_px: 131.4,
            direction_change_deg: 170.0,
            speed_before_px_frame: 40.0,
            speed_after_px_frame: 30.0,
            velocity_residual_px_frame: 69.0,
            technique: "unknown_touch",
            action_prediction: None,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: false,
            contact_landmark: None,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: true,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        };
        let settings = TouchSettings::default();
        let mut pose = PosePlayer {
            track_id: 42,
            keypoints: [[0.0; 3]; 17],
            interpolated: false,
        };
        pose.keypoints[9] = [0.46, 0.4, 0.27];
        pose.keypoints[10] = [0.47, 0.4, 0.26];
        let mut ambiguous = event.clone();
        let mut rival = frames.clone();
        let mut other = rival[32].players[0].clone();
        other.track_id = 17;
        other.bbox_xyxy_norm = [0.48, 0.12, 0.70, 0.75];
        rival[32].players.push(other);
        assert!(!attribute_unique_rebound_without_pose(
            &mut ambiguous,
            &rival,
            &rival[32],
            &[pose.clone()],
            (640, 360),
            settings,
            None,
        ));
        let mut weak = event.clone();
        weak.direction_change_deg = 40.0;
        assert!(!attribute_unique_rebound_without_pose(
            &mut weak,
            &frames,
            &frames[32],
            &[pose.clone()],
            (640, 360),
            settings,
            None,
        ));
        let mut visible = pose.clone();
        visible.keypoints[9][2] = 0.95;
        visible.keypoints[10][2] = 0.95;
        let mut contradicted = event.clone();
        assert!(!attribute_unique_rebound_without_pose(
            &mut contradicted,
            &frames,
            &frames[32],
            &[visible],
            (640, 360),
            settings,
            None,
        ));
        let mut ineligible = event.clone();
        assert!(!attribute_unique_rebound_without_pose(
            &mut ineligible,
            &frames,
            &frames[32],
            &[pose.clone()],
            (640, 360),
            settings,
            Some(&[17]),
        ));
        let mut no_after = frames.clone();
        for row in &mut no_after[33..] {
            row.selected_ball = None;
        }
        let mut unsupported = event.clone();
        assert!(!attribute_unique_rebound_without_pose(
            &mut unsupported,
            &no_after,
            &no_after[32],
            &[pose.clone()],
            (640, 360),
            settings,
            None,
        ));
        let mut observed = frames.clone();
        observed[32].selected_ball = Some(super::super::TouchBall {
            source_model: "vballnet".into(),
            score: 0.9,
            bbox_xyxy_norm: [0.45, 0.35, 0.48, 0.38],
        });
        let mut visible_ball = event.clone();
        visible_ball.ball_occluded_at_contact = false;
        assert!(attribute_unique_rebound_without_pose(
            &mut visible_ball,
            &observed,
            &observed[32],
            &[pose.clone()],
            (640, 360),
            settings,
            None,
        ));
        assert_eq!(visible_ball.provisional_track_id, Some(42));
        assert!(!visible_ball.inferred_body_reach_supported);
        assert!(visible_ball.action_prediction.is_none());
        assert!(attribute_unique_rebound_without_pose(
            &mut event,
            &frames,
            &frames[32],
            &[pose],
            (640, 360),
            settings,
            None,
        ));
        assert_eq!(event.provisional_track_id, Some(42));
        assert_eq!(event.technique, "unknown_touch");
        assert!(event.inferred_body_reach_supported);
        assert!(!event.body_contact_supported);
        assert!(event.action_prediction.is_none());
        assert!(event.contact_landmark.is_none());
    }

    #[test]
    fn occluded_rebound_uses_two_measured_adjacent_hand_contacts() {
        let (mut frames, mut poses) = sparse_rebound(true);
        let mut event = PhysicalTouchCandidate {
            frame_index: 32,
            motion_frame_index: 32,
            provisional_track_id: None,
            probability: 0.59,
            ball_x_px: 310.0,
            ball_y_px: 160.0,
            direction_change_deg: 169.0,
            speed_before_px_frame: 69.0,
            speed_after_px_frame: 61.0,
            velocity_residual_px_frame: 129.0,
            technique: "unknown_touch",
            action_prediction: None,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: false,
            contact_landmark: None,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: true,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        };
        frames[32].selected_ball = None;
        for (at, x, y) in [(30, 0.40, 0.55), (33, 0.48, 0.45), (34, 0.49, 0.44)] {
            let mut pose = poses[1].clone();
            pose.frame_index = at;
            pose.players[0].keypoints[9] = [x, y, 0.95];
            poses.push(pose);
        }
        poses.sort_by_key(|p| p.frame_index);
        let settings = TouchSettings::default();
        let mut ambiguous = event.clone();
        let mut rival_frames = frames.clone();
        let mut rival_poses = poses.clone();
        for row in &mut rival_frames {
            let mut other = row.players[0].clone();
            other.track_id = 17;
            row.players.push(other);
        }
        for row in &mut rival_poses {
            let mut other = row.players[0].clone();
            other.track_id = 17;
            row.players.push(other);
        }
        assert!(!refine_occluded_touch(
            &mut ambiguous,
            &rival_frames,
            &rival_poses,
            (640, 360),
            settings,
            None,
            6.0
        ));
        let mut static_event = event.clone();
        let mut static_poses = poses.clone();
        for row in &mut static_poses {
            row.players[0].keypoints[9] = [0.40, 0.55, 0.95];
        }
        assert!(!refine_occluded_touch(
            &mut static_event,
            &frames,
            &static_poses,
            (640, 360),
            settings,
            None,
            6.0
        ));
        let mut missing_outgoing = frames.clone();
        for row in &mut missing_outgoing[33..] {
            row.selected_ball = None;
        }
        let mut unsupported = event.clone();
        assert!(!refine_occluded_touch(
            &mut unsupported,
            &missing_outgoing,
            &poses,
            (640, 360),
            settings,
            None,
            6.0
        ));
        assert!(refine_occluded_touch(
            &mut event,
            &frames,
            &poses,
            (640, 360),
            settings,
            None,
            6.0
        ));
        assert_eq!(event.provisional_track_id, Some(42));
        assert!(event.body_contact_supported);
        assert!(event.ball_occluded_at_contact);
        assert!(matches!(event.contact_pose_sample_frame, Some(33 | 34)));
    }

    #[test]
    fn nearby_motion_peak_can_confirm_earlier_body_contact() {
        // Model a contact near frame 30 while the fitted motion break peaks
        // at frame 32. Only observed VBallNet-like coordinates are used.
        let balls: Vec<_> = (20..=40)
            .map(|frame| BallObservation {
                frame,
                x: if frame <= 32 {
                    140.0 + 5.0 * (frame - 20) as f64
                } else {
                    200.0 - 7.0 * (frame - 32) as f64
                },
                y: 130.0,
            })
            .collect();
        let config = crate::motion::MotionConfig {
            max_gap_frames: 9,
            ..TOUCH_MOTION_CONFIG
        };
        let offset_contact = (27..=31).find(|&frame| {
            ball_motion_change(&balls, frame, 0, config).is_none()
                && ball_motion_change(&balls, frame, 3, config).is_some()
        });
        assert!(
            offset_contact.is_some(),
            "motion window must recover a nearby kink"
        );
    }

    #[test]
    fn pose_contact_uses_adjacent_real_ball_when_pose_sample_has_no_ball() {
        let (mut frames, poses) = sparse_rebound(true);
        // The two bracketing RTMPose samples remain valid, but VBallNet
        // missed the ball on their exact timestamps.
        for at in [28usize, 36] {
            let observed = frames[at].selected_ball.take().unwrap();
            frames[at - 1].selected_ball = Some(observed);
        }
        let event = pose_contact_at_frame(
            &frames,
            &poses,
            &frames[32],
            42,
            640,
            360,
            TouchSettings::default(),
        );
        assert!(
            event.is_some(),
            "independent pose/ball sampling must not erase contact"
        );
        let mut with_estimated = poses.clone();
        let mut midpoint = poses[0].players[0].clone();
        midpoint.interpolated = true;
        for joint in 0..17 {
            for coord in 0..2 {
                midpoint.keypoints[joint][coord] = (poses[0].players[0].keypoints[joint][coord]
                    + poses[2].players[0].keypoints[joint][coord])
                    * 0.5;
            }
            midpoint.keypoints[joint][2] = poses[0].players[0].keypoints[joint][2]
                .min(poses[2].players[0].keypoints[joint][2]);
        }
        with_estimated[1] = PoseFrame {
            frame_index: 32,
            players: vec![midpoint],
        };
        assert!(pose_contact_at_frame(
            &frames,
            &with_estimated,
            &frames[32],
            42,
            640,
            360,
            TouchSettings::default()
        )
        .is_some());
        for pose in &mut with_estimated {
            for player in &mut pose.players {
                player.interpolated = true;
            }
        }
        assert!(pose_contact_at_frame(
            &frames,
            &with_estimated,
            &frames[32],
            42,
            640,
            360,
            TouchSettings::default()
        )
        .is_none());
    }

    #[test]
    fn secondary_motion_peak_of_one_player_is_one_touch() {
        let (frames, poses) = sparse_rebound(true);
        let mut found =
            evaluate_pose_block(&frames, &poses, 640, 360, 0, 80, TouchSettings::default())
                .unwrap();
        assert_eq!(found.len(), 1);
        let primary = found.remove(0);
        let mut duplicate = primary.clone();
        duplicate.frame_index += 7;
        duplicate.motion_frame_index += 4;
        duplicate.velocity_residual_px_frame *= 0.30;
        duplicate.probability = 1.0;
        let kept =
            deduplicate_pose_events(vec![duplicate, primary.clone()], TouchSettings::default());
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].frame_index, primary.frame_index);
    }

    #[test]
    fn occluded_ball_with_real_inbound_outbound_flights_can_hit_wrist() {
        let (mut frames, poses) = sparse_rebound(true);
        frames[32].selected_ball = None;
        let inferred = occluded_ball_impact(&frames, 32, 640, 360, TouchSettings::default())
            .expect("two real flights must converge at an occluded collision");
        assert!(inferred.2.angle > 35.0);
        assert!(
            pose_contact_with_ball(
                &frames,
                &poses,
                &frames[32],
                42,
                (640, 360),
                TouchSettings::default(),
                Some((inferred.0, inferred.1))
            )
            .is_some(),
            "a body witness must confirm the hypothesized rebound"
        );
    }

    #[test]
    fn missing_ball_during_straight_flight_is_not_a_contact() {
        let (mut frames, _) = sparse_rebound(false);
        frames[32].selected_ball = None;
        assert!(
            occluded_ball_impact(&frames, 32, 640, 360, TouchSettings::default()).is_none(),
            "occlusion alone cannot create a touch"
        );
    }
    #[test]
    fn sparse_vballnet_rebound_is_not_lost_when_pose_confirms_contact() {
        let (frames, poses) = sparse_rebound(true);
        assert!(!geometry::stable_ball_source(&frames, 32));
        assert!(geometry::stable_ball_source_with_min_samples(
            &frames, 32, 2
        ));
        let found = evaluate_pose_block(
            &frames,
            &poses,
            640,
            360,
            0,
            80,
            TouchSettings {
                require_pose: true,
                ..TouchSettings::default()
            },
        )
        .unwrap();
        assert_eq!(
            found.len(),
            1,
            "a wrist collision with a motion reversal is a contact"
        );
        assert_eq!(found[0].frame_index, 32);
        assert_eq!(found[0].provisional_track_id, Some(42));
        assert!(found[0].body_contact_supported);
        assert!(found[0].contact_landmark.is_some());
        assert!(
            found[0].action_prediction.is_none(),
            "Uncertain action remains a generic touch"
        );

        let (straight, _) = sparse_rebound(false);
        assert!(
            evaluate_pose_block(&straight, &poses, 640, 360, 0, 80, TouchSettings::default(),)
                .unwrap()
                .is_empty(),
            "straight flight near the wrist must not create a touch"
        );
    }
}
