use super::{BallObservation, TrajectoryBreak};
use crate::{ball_flight::fit_projected_ballistic_flight, court_geometry::CourtTransform};

pub const GROUND_DETECTOR_VERSION: &str = "court_ball_roll_v28";
pub const TERMINAL_NET_RETURN_VERSION: &str = "stabilized_tape_stall_independent_floor_v6";

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GroundContact {
    pub frame: u64,
    pub position: [f64; 2],
    pub landing: String,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NetContact {
    pub frame: u64,
    pub position: [f64; 2],
}

pub fn consecutive_floor_rebounds(
    points: &[Option<[f64; 2]>],
    court: &CourtTransform,
    first: usize,
    second: usize,
) -> Option<[GroundContact; 2]> {
    let flight_frames = second.checked_sub(first)?;
    if !(20..=42).contains(&flight_frames) {
        return None;
    }
    let start = first.checked_sub(12)?;
    let end = second.checked_add(14)?;
    let samples = points.get(start..=end)?;
    if samples.iter().flatten().count() * 5 < samples.len() * 4
        || samples.windows(3).any(|w| w.iter().all(Option::is_none))
    {
        return None;
    }
    let before = points[start]?;
    let first_peak = points[first]?;
    let rising = points[first + 8]?;
    let descending = points[second - 8]?;
    let second_peak = points[second]?;
    let settled = points[second + 4]?;
    let tail = points[end]?;
    let approach = first_peak[1] - before[1];
    let rise = first_peak[1] - rising[1];
    let second_approach = second_peak[1] - descending[1];
    let lateral_direction = (first_peak[0] - before[0]).signum();
    if approach < 0.035
        || rise < 0.022
        || second_approach < 0.012
        || second_approach * 12.0 > approach * 8.0 * 0.85
        || (first_peak[0] - before[0]).abs() < 0.012
        || lateral_direction * (rising[0] - first_peak[0]) < 0.005
        || lateral_direction * (second_peak[0] - rising[0]) < 0.012
        || second_peak[1] - settled[1] < 0.008
        || second_peak[1] - settled[1] > rise * 0.65
        || (tail[0] - settled[0]).hypot(tail[1] - settled[1]) > 0.017
        || points[second + 4..=end]
            .iter()
            .flatten()
            .any(|p| (p[0] - settled[0]).hypot(p[1] - settled[1]) > 0.019)
    {
        return None;
    }
    let flight = &points[first..=second];
    let apex = flight[6..flight.len() - 6]
        .iter()
        .flatten()
        .map(|p| p[1])
        .reduce(f64::min)?;
    if second_peak[1] - apex < 0.020
        || flight
            .iter()
            .flatten()
            .any(|p| p[1] > first_peak[1] + 0.006)
        || flight
            .windows(2)
            .any(|w| matches!(w, [Some(a), Some(b)] if lateral_direction * (b[0] - a[0]) < -0.009))
    {
        return None;
    }
    let contact = |frame, position| {
        let [x, y] = court.to_court(position)?;
        let boundary = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
            .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
        if !(-1.5..=1.5).contains(&boundary) {
            return None;
        }
        Some(GroundContact {
            frame: frame as u64,
            position,
            landing: court.tentative_landing(position)?.to_owned(),
        })
    };
    Some([contact(first, first_peak)?, contact(second, second_peak)?])
}

pub fn classify_net_tape_deflection(
    observed: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
) -> Option<NetContact> {
    let frame = u64::try_from(impact.frame).ok()?;
    let scale = f64::from(width.max(height));
    let motion = impact.motion;
    if width == 0
        || height == 0
        || ![
            motion.speed_before,
            motion.speed_after,
            motion.residual,
            impact.fit_error,
        ]
        .iter()
        .all(|v| v.is_finite())
        || motion.speed_before < scale * 0.002
        || motion.speed_after > motion.speed_before * 0.85
        || motion.residual < scale * 0.006
        || impact.fit_error > scale * 0.006
    {
        return None;
    }
    let position = [
        impact.position[0] / f64::from(width),
        impact.position[1] / f64::from(height),
    ];
    let mut samples = [None; 9];
    for p in observed {
        let offset = p.frame.saturating_sub(impact.frame).saturating_add(4);
        if (0..9).contains(&offset) {
            samples[offset as usize] = Some([p.x / f64::from(width), p.y / f64::from(height)]);
        }
    }
    samples[4] = Some(position);
    glancing_tape_impulse(&samples, court, 4).then_some(NetContact { frame, position })
}

pub fn classify_net_deflection(
    observed: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
) -> Option<NetContact> {
    let frame = u64::try_from(impact.frame).ok()?;
    let scale = f64::from(width.max(height));
    let motion = impact.motion;
    if width == 0
        || height == 0
        || ![
            motion.angle,
            motion.speed_before,
            motion.speed_after,
            motion.residual,
            impact.fit_error,
        ]
        .iter()
        .all(|v| v.is_finite())
        || motion.angle < 0.0
        || motion.speed_before < scale * 0.002
        || motion.speed_after > motion.speed_before * 0.85
        || motion.residual < scale * 0.0025
        || impact.fit_error > scale * 0.006
    {
        return None;
    }
    let position = [
        impact.position[0] / f64::from(width),
        impact.position[1] / f64::from(height),
    ];
    if !position.iter().all(|v| (0.0..=1.0).contains(v)) {
        return None;
    }
    let [a, b, d, c] = court.zones()?.net_surface?;
    if let Some(contact) = classify_net_tape_deflection(observed, impact, court, width, height) {
        return Some(contact);
    }

    if motion.angle < 55.0 || motion.speed_after > motion.speed_before * 0.75 {
        return None;
    }
    let [x, y] = position;
    let mut inside = false;
    let polygon = [a, b, d, c];
    for i in 0..4 {
        let p = polygon[i];
        let q = polygon[(i + 1) % 4];
        if (p[1] > y) != (q[1] > y) && x < (q[0] - p[0]) * (y - p[1]) / (q[1] - p[1]) + p[0] {
            inside = !inside;
        }
    }
    let divider = [d[0] - c[0], d[1] - c[1]];
    let span = divider[0].hypot(divider[1]);
    if !inside
        || span < 1e-6
        || (divider[0] * (y - c[1]) - divider[1] * (x - c[0])).abs() / span < 0.015
    {
        return None;
    }
    let before = observed
        .iter()
        .filter(|p| p.frame < impact.frame && impact.frame - p.frame <= 10)
        .collect::<Vec<_>>();
    let after = observed
        .iter()
        .filter(|p| p.frame > impact.frame && p.frame - impact.frame <= 10)
        .collect::<Vec<_>>();
    if before.len() < 2
        || after.len() < 2
        || impact.frame - before.last()?.frame > 8
        || after.first()?.frame - impact.frame > 8
    {
        return None;
    }
    let tape = [b[0] - a[0], b[1] - a[1]];
    let tape_length = tape[0].hypot(tape[1]);
    if tape_length > 1e-6 {
        let toward_floor =
            (tape[0] * (c[1] + d[1] - 2.0 * a[1]) - tape[1] * (c[0] + d[0] - 2.0 * a[0])).signum();
        let depth_velocity = |first: &BallObservation, last: &BallObservation| {
            let dx = (last.x - first.x) / f64::from(width);
            let dy = (last.y - first.y) / f64::from(height);
            toward_floor * (tape[0] * dy - tape[1] * dx)
                / (tape_length * (last.frame - first.frame) as f64)
        };
        let incoming = depth_velocity(before[before.len().saturating_sub(4)], before.last()?);
        let outgoing = depth_velocity(after.first()?, after[after.len().min(4) - 1]);
        if incoming >= 0.001 && outgoing <= -0.001 {
            return None;
        }
    }
    Some(NetContact { frame, position })
}

pub fn terminal_net_return_contacts(
    points: &[Option<[f64; 2]>],
    court: &CourtTransform,
    touch_frame: u64,
    last_frame: u64,
) -> Option<(NetContact, GroundContact)> {
    let [a, b, c, d] = court.zones()?.net_surface?;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = dx.hypot(dy);
    if length <= 0.01 {
        return None;
    }
    let distance = |p: [f64; 2]| (dx * (p[1] - a[1]) - dy * (p[0] - a[0])) / length;
    let ground = distance([(c[0] + d[0]) / 2.0, (c[1] + d[1]) / 2.0]);
    if ground.abs() <= 0.02 {
        return None;
    }
    let depth = |p| distance(p) * ground.signum();
    let along = |p: [f64; 2]| ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length;
    let measured = |i: usize| {
        points
            .get(i)
            .copied()
            .flatten()
            .filter(|p| p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)))
    };
    let touch = usize::try_from(touch_frame).ok()?;
    let end = usize::try_from(last_frame)
        .ok()?
        .min(points.len().checked_sub(1)?);
    for apex in touch.saturating_add(6)..=touch.saturating_add(30).min(end.saturating_sub(6)) {
        let Some(samples) = (apex - 6..=apex + 6)
            .map(measured)
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let p = samples[6];
        let h = depth(p);
        if !(0.0..=length).contains(&along(p))
            || !(-0.002..=0.045).contains(&h)
            || depth(samples[0]) - h < 0.025
            || depth(samples[4]) - h < 0.008
            || depth(samples[9]) - h < 0.008
            || samples[5..=8].iter().any(|&v| depth(v) + 0.002 < h)
        {
            continue;
        }
        let incoming = (along(p) - along(samples[0])).abs();
        let outgoing = (along(samples[12]) - along(samples[8])).abs();
        if incoming < 0.006 || outgoing > incoming * 0.45 {
            continue;
        }
        let Some(net) = (apex..=apex + 2).find(|&i| measured(i).is_some_and(|p| depth(p) >= 0.005))
        else {
            continue;
        };
        for floor in net + 9..=net.saturating_add(30).min(end.saturating_sub(6)) {
            let Some(peak) = measured(floor) else {
                continue;
            };
            let Some(before) = measured(floor - 6) else {
                continue;
            };
            if !crate::rally_score::failed_net_return(court, &points[net..=floor])
                || depth(peak) - depth(before) < 0.04
                || depth(peak) - depth(p) < 0.07
            {
                continue;
            }
            let floor_span = (d[0] - c[0]).hypot(d[1] - c[1]);
            let floor_distance =
                ((d[0] - c[0]) * (peak[1] - c[1]) - (d[1] - c[1]) * (peak[0] - c[0])).abs()
                    / floor_span;
            if floor_span <= 0.01 || floor_distance > 0.06 {
                continue;
            }
            let Some(after) = (floor + 1..=floor + 6)
                .map(measured)
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            if after
                .iter()
                .any(|&v| depth(v) > depth(peak) + 0.002 || (along(v) - along(peak)).abs() > 0.025)
                || after.iter().all(|&v| depth(peak) - depth(v) < 0.006)
                || measured(floor - 1).is_none_or(|v| depth(v) > depth(peak) + 0.002)
            {
                continue;
            }
            let landing = court.tentative_landing(peak)?;
            return Some((
                NetContact {
                    frame: net as u64,
                    position: measured(net)?,
                },
                GroundContact {
                    frame: floor as u64,
                    position: peak,
                    landing: landing.to_owned(),
                },
            ));
        }
    }
    None
}

fn glancing_tape_impulse(points: &[Option<[f64; 2]>], court: &CourtTransform, at: usize) -> bool {
    let Some([a, b, c, d]) = court.zones().and_then(|zones| zones.net_surface) else {
        return false;
    };
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = dx.hypot(dy);
    if length <= 0.01 {
        return false;
    }
    let signed = |p: [f64; 2]| (dx * (p[1] - a[1]) - dy * (p[0] - a[0])) / length;
    let ground = signed([(c[0] + d[0]) * 0.5, (c[1] + d[1]) * 0.5]);
    if ground.abs() <= 0.02 {
        return false;
    }
    let depth = |p| signed(p) * ground.signum();
    let along = |p: [f64; 2]| ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length;
    let Some(start) = at.checked_sub(4) else {
        return false;
    };
    let Some(samples) = points.get(start..=at.saturating_add(4)) else {
        return false;
    };
    let Some(samples) = samples.iter().copied().collect::<Option<Vec<_>>>() else {
        return false;
    };
    if samples
        .iter()
        .any(|p| !p.iter().all(|v| (0.0..=1.0).contains(v)))
    {
        return false;
    }
    let p = samples[4];
    let h = depth(p);
    let incoming = along(p) - along(samples[0]);
    let outgoing = along(samples[8]) - along(p);
    (-0.008..=0.012).contains(&h)
        && (0.02..=length - 0.02).contains(&along(p))
        && depth(samples[0]) - h >= 0.022
        && depth(samples[3]) - h >= 0.003
        && depth(samples[5]) - h >= 0.014
        && depth(samples[8]) - h >= 0.009
        && samples[5..].iter().all(|&q| depth(q) >= 0.006)
        && incoming.abs() >= 0.015
        && outgoing.abs() >= 0.015
        && incoming.signum() == outgoing.signum()
}

fn terminal_glancing_net_contact(
    points: &[Option<[f64; 2]>],
    court: &CourtTransform,
    touch: usize,
    floor: &GroundContact,
) -> Option<NetContact> {
    use crate::{court_geometry::CourtSide, rally_score::terminal_flight_stayed_on_side};
    let end = usize::try_from(floor.frame).ok()?;
    let flight = points.get(touch..=end)?;
    if ![CourtSide::Near, CourtSide::Far].into_iter().any(|side| {
        matches!(
            (floor.landing.as_str(), side),
            ("line_uncertain", _) | ("near_half", CourtSide::Near) | ("far_half", CourtSide::Far)
        ) && terminal_flight_stayed_on_side(court, flight, floor.position, side)
    }) {
        return None;
    }
    for at in touch.saturating_add(6)..=touch.saturating_add(30).min(end.saturating_sub(12)) {
        if end - at > 45 || !glancing_tape_impulse(points, court, at) {
            continue;
        }
        let after = at + 1;
        let from = end.saturating_sub(30).max(after);
        if !crate::rally_score::failed_net_return(court, points.get(from..=end)?) {
            continue;
        }
        let [a, b, c, d] = court.zones()?.net_surface?;
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let length = dx.hypot(dy);
        let signed = |p: [f64; 2]| (dx * (p[1] - a[1]) - dy * (p[0] - a[0])) / length;
        let ground = signed([(c[0] + d[0]) * 0.5, (c[1] + d[1]) * 0.5]);
        if points.get(after..=end)?.iter().any(|p| {
            p.is_none_or(|q| {
                let along = ((q[0] - a[0]) * dx + (q[1] - a[1]) * dy) / length;
                signed(q) * ground.signum() < 0.005 || !(0.0..=length).contains(&along)
            })
        }) {
            continue;
        }
        return Some(NetContact {
            frame: at as u64,
            position: points[at]?,
        });
    }
    None
}

pub fn terminal_net_contact_without_floor(
    points: &[Option<[f64; 2]>],
    court: &CourtTransform,
    touch_frame: u64,
    last_frame: u64,
) -> Option<NetContact> {
    let [a, b, c, d] = court.zones()?.net_surface?;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = dx.hypot(dy);
    if length <= 0.01 {
        return None;
    }
    let distance = |p: [f64; 2]| (dx * (p[1] - a[1]) - dy * (p[0] - a[0])) / length;
    let ground = distance([(c[0] + d[0]) / 2.0, (c[1] + d[1]) / 2.0]);
    if ground.abs() <= 0.06 {
        return None;
    }
    let depth = |p| distance(p) * ground.signum();
    let along = |p: [f64; 2]| ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length;
    let measured = |i: usize| {
        points
            .get(i)
            .copied()
            .flatten()
            .filter(|p| p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)))
    };
    let touch = usize::try_from(touch_frame).ok()?;
    let end = usize::try_from(last_frame)
        .ok()?
        .min(points.len().checked_sub(1)?);
    let last = (touch..=end).rev().find(|&i| measured(i).is_some())?;
    if end - last < 12 {
        return None;
    }
    for net in touch.saturating_add(8)..=touch.saturating_add(30).min(last.saturating_sub(3)) {
        if last - net > 10 {
            continue;
        }
        let Some(p) = measured(net) else { continue };
        let Some(before) = measured(net - 6) else {
            continue;
        };
        let Some(after) = measured(last) else {
            continue;
        };
        let h = depth(p);
        let incoming = (along(p) - along(before)).abs();
        if !(0.008..=0.045).contains(&h)
            || !(0.05..=length - 0.05).contains(&along(p))
            || depth(before) - h < 0.012
            || incoming < 0.025
            || (net - 6..=net).any(|i| measured(i).is_none_or(|v| depth(v) < 0.008))
            || (net..=net + 2)
                .any(|i| measured(i).is_none_or(|v| (v[0] - p[0]).hypot(v[1] - p[1]) > 0.008))
            || (net..=last)
                .any(|i| measured(i).is_none_or(|v| (along(v) - along(p)).abs() > incoming * 0.35))
            || (depth(after) - h).abs() < 0.012
        {
            continue;
        }
        return Some(NetContact {
            frame: net as u64,
            position: p,
        });
    }
    None
}

pub fn terminal_net_contact_with_floor(
    points: &[Option<[f64; 2]>],
    court: &CourtTransform,
    touch_frame: u64,
    floor: &GroundContact,
) -> Option<NetContact> {
    let [a, b, c, d] = court.zones()?.net_surface?;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = dx.hypot(dy);
    if length <= 0.01 {
        return None;
    }
    let distance = |p: [f64; 2]| (dx * (p[1] - a[1]) - dy * (p[0] - a[0])) / length;
    let ground = distance([(c[0] + d[0]) / 2.0, (c[1] + d[1]) / 2.0]);
    if ground.abs() <= 0.02 {
        return None;
    }
    let depth = |p| distance(p) * ground.signum();
    let along = |p: [f64; 2]| ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length;
    let measured = |i: usize| {
        points
            .get(i)
            .copied()
            .flatten()
            .filter(|p| p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)))
    };
    let touch = usize::try_from(touch_frame).ok()?;
    let end = usize::try_from(floor.frame).ok()?;
    let terminal = measured(end)?;
    if (terminal[0] - floor.position[0]).hypot(terminal[1] - floor.position[1]) > 0.03 {
        return None;
    }
    for net in touch.saturating_add(12)..=touch.saturating_add(30).min(end.saturating_sub(12)) {
        let Some(p) = measured(net) else { continue };
        let Some(before) = measured(net - 12) else {
            continue;
        };
        let Some(recent) = measured(net - 6) else {
            continue;
        };
        let Some(pre_floor) = measured(end - 6) else {
            continue;
        };
        let h = depth(p);
        if !(0.0..=length).contains(&along(p))
            || !(0.005..=0.045).contains(&h)
            || depth(before) - h < 0.035
            || depth(recent) - h < 0.02
            || (along(before) - along(p)).abs() < 0.018
            || (net..=net + 6)
                .any(|i| measured(i).is_none_or(|v| (v[0] - p[0]).hypot(v[1] - p[1]) > 0.008))
            || end - net > 30
            || depth(terminal) - h < 0.06
            || depth(terminal) - depth(pre_floor) < 0.025
            || points[net..=end]
                .iter()
                .any(|v| v.is_none_or(|q| (along(q) - along(p)).abs() > 0.02))
            || !crate::rally_score::failed_net_return(court, &points[net..=end])
        {
            continue;
        }
        return Some(NetContact {
            frame: net as u64,
            position: p,
        });
    }
    terminal_glancing_net_contact(points, court, touch, floor)
}

pub fn classify_ground_contact(
    points: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
) -> Option<GroundContact> {
    classify_ground_contact_with_observed(
        points,
        points,
        impact,
        court,
        width,
        height,
        rally_end_frame,
    )
}

pub fn classify_ground_contact_with_observed(
    points: &[BallObservation],
    observed: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
) -> Option<GroundContact> {
    classify_ground_contact_with_context(
        points,
        observed,
        impact,
        court,
        width,
        height,
        (rally_end_frame, rally_end_frame),
    )
}

pub fn classify_ground_contact_with_context(
    points: &[BallObservation],
    observed: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
    (rally_end_frame, observation_end_frame): (u64, u64),
) -> Option<GroundContact> {
    if width == 0
        || height == 0
        || impact.frame < 0
        || impact.before_frames.len() < 4
        || impact.after_frames.len() < 3
    {
        return None;
    }
    if classify_net_deflection(observed, impact, court, width, height).is_some()
        || airborne_contact_supported(observed, impact.frame, court, width, height)
    {
        return None;
    }
    match impact_tail(
        observed,
        impact.frame,
        court,
        width,
        height,
        (rally_end_frame, observation_end_frame),
    ) {
        Some(ImpactTail::Redirect) => return None,
        Some(ImpactTail::Damped(contact)) => return Some(contact),
        None => {}
    }
    if impact.after_frames.len() < 4 {
        return None;
    }
    if let Some(contact) = calibrated_boundary_rebound(
        observed,
        impact.frame,
        court,
        width,
        height,
        rally_end_frame,
        observation_end_frame,
    ) {
        return Some(contact);
    }
    if let Some(contact) = calibrated_terminal_rebound(
        observed,
        impact,
        court,
        width,
        height,
        rally_end_frame,
        observation_end_frame,
    ) {
        return Some(contact);
    }
    if let Some(contact) =
        calibrated_elastic_floor_rebound(observed, impact, court, width, height, rally_end_frame)
    {
        return Some(contact);
    }
    if let Some(contact) = short_damped_out_rebound(points, impact, court, width, height) {
        return Some(contact);
    }
    if let Some(contact) = distant_sand_rebound(points, impact, court, width, height) {
        return Some(contact);
    }
    let get = |frame: i64| -> Option<BallObservation> {
        points
            .binary_search_by_key(&frame, |point| point.frame)
            .ok()
            .map(|index| points[index])
    };
    let before_start = get(*impact.before_frames.first()?)?;
    let before_end = get(*impact.before_frames.last()?)?;
    let after_start = get(*impact.after_frames.first()?)?;
    let after_end = get(*impact.after_frames.last()?)?;
    if !(before_start.frame < before_end.frame
        && before_end.frame <= impact.frame
        && impact.frame < after_start.frame
        && after_start.frame < after_end.frame)
    {
        return None;
    }
    let incoming = (before_end.y - before_start.y) / (before_end.frame - before_start.frame) as f64;
    let outgoing = (after_end.y - after_start.y) / (after_end.frame - after_start.frame) as f64;
    let weak_rebound = outgoing <= -1.0 && -outgoing <= incoming * 0.75;
    let rebound_or_settle = weak_rebound || (incoming >= 3.0 && outgoing.abs() <= 1.5);
    if incoming < 2.0
        || !rebound_or_settle
        || impact.position[1] + 8.0 + incoming * ((impact.frame - before_end.frame) as f64)
            < before_end.y
        || impact.position[1] + 8.0 + outgoing.abs() * ((after_start.frame - impact.frame) as f64)
            < after_start.y
    {
        return None;
    }
    let position = [
        impact.position[0] / f64::from(width),
        impact.position[1] / f64::from(height),
    ];
    if position
        .iter()
        .any(|value| !value.is_finite() || !(-0.5..=1.5).contains(value))
    {
        return None;
    }
    // Avoid airborne turnarounds above the court and background
    // collisions far beyond the lines. Permit nearby OUT landings.
    let zones = court.zones()?;
    let polygon = [
        zones.near_half[0],
        zones.far_half[1],
        zones.far_half[2],
        zones.near_half[3],
    ];
    let top_y = polygon.iter().map(|p| p[1]).reduce(f64::min)?;
    if position[1] < top_y + 0.035 {
        return None;
    }
    let mut has_negative = false;
    let mut has_positive = false;
    let mut boundary_distance = f64::INFINITY;
    for index in 0..4 {
        let start = polygon[index];
        let end = polygon[(index + 1) % 4];
        let edge = [end[0] - start[0], end[1] - start[1]];
        let offset = [position[0] - start[0], position[1] - start[1]];
        let cross = edge[0] * offset[1] - edge[1] * offset[0];
        has_negative |= cross < -1e-9;
        has_positive |= cross > 1e-9;
        let squared_length = edge[0] * edge[0] + edge[1] * edge[1];
        if squared_length < 1e-10 {
            return None;
        }
        let t = ((offset[0] * edge[0] + offset[1] * edge[1]) / squared_length).clamp(0.0, 1.0);
        let dx = offset[0] - t * edge[0];
        let dy = offset[1] - t * edge[1];
        boundary_distance = boundary_distance.min(dx.hypot(dy));
    }
    if has_negative && has_positive && boundary_distance > 0.09 {
        return None;
    }
    let [x_m, y_m] = court.to_court(position)?;
    let distance_m = (x_m.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
        .max(y_m.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
    let landing = if distance_m.abs() <= 0.25 {
        "line_uncertain"
    } else {
        court.tentative_landing(position)?
    };
    if rally_end_frame.saturating_sub(impact.frame as u64) > 45
        && (!impact.contact_observed
            || !matches!(landing, "line_uncertain" | "out")
            || (weak_rebound
                && rebound_followed_by_stronger_impulse(points, impact.frame, width, height)))
    {
        return None;
    }
    Some(GroundContact {
        frame: impact.frame as u64,
        position,
        landing: landing.to_owned(),
    })
}

enum ImpactTail {
    Redirect,
    Damped(GroundContact),
}

fn impact_tail(
    points: &[BallObservation],
    frame: i64,
    court: &CourtTransform,
    width: u32,
    height: u32,
    (rally_end, observation_end): (u64, u64),
) -> Option<ImpactTail> {
    let at = points.binary_search_by_key(&frame, |p| p.frame).ok()?;
    let peak = points[at];
    let start = points.partition_point(|p| p.frame < frame - 12);
    let approach = &points[start..=at];
    let first = approach.first()?;
    let (w, h) = (f64::from(width), f64::from(height));
    let descent = peak.y - first.y;
    let recent = approach.iter().find(|p| frame - p.frame <= 6)?;
    if frame - first.frame < 10
        || descent < 0.06 * h
        || peak.y - recent.y < descent * 0.30
        || approach
            .windows(2)
            .any(|p| p[1].frame - p[0].frame > 2 || p[1].y + 0.006 * h < p[0].y)
    {
        return None;
    }
    let limit = points.partition_point(|p| p.frame <= frame.saturating_add(60));
    let following = &points[at..limit];
    let n = following
        .windows(2)
        .position(|p| p[1].frame - p[0].frame > 3)
        .map_or(following.len(), |i| i + 1);
    let tail = &following[..n];
    let last = tail.last()?;
    let elapsed = last.frame - frame;
    let speed = |a: &BallObservation, b: &BallObservation| {
        (a.x - b.x).hypot(a.y - b.y) / (b.frame - a.frame) as f64
    };
    let incoming = speed(first, &peak);
    if (4..=8).contains(&elapsed)
        && descent >= 0.25 * h
        && peak.y >= 0.65 * h
        && rally_end.saturating_sub(frame as u64) <= 10
        && observation_end.saturating_sub(last.frame as u64) >= 20
        && following
            .get(n)
            .is_none_or(|next| next.frame - last.frame >= 20)
        && tail.len() >= 5
        && tail[1..].iter().all(|p| p.y < peak.y)
        && peak.y - last.y >= 0.02 * h
        && speed(&peak, last) < incoming * 0.8
    {
        let position = [peak.x / w, peak.y / h];
        let [x, y] = court.to_court(position)?;
        let boundary = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
            .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
        if boundary <= 0.0 {
            return Some(ImpactTail::Damped(GroundContact {
                frame: frame as u64,
                position,
                landing: if boundary >= -0.25 {
                    "line_uncertain"
                } else {
                    court.tentative_landing(position)?
                }
                .to_owned(),
            }));
        }
    }
    let early = tail
        .iter()
        .rev()
        .find(|p| (5..=8).contains(&(p.frame - frame)))?;
    if (early.x - peak.x).abs() > 0.10 * w && speed(&peak, early) >= incoming * 0.95 {
        return Some(ImpactTail::Redirect);
    }
    if elapsed <= 10 && last.x.min(w - last.x) < 0.05 * w && last.y < peak.y {
        let next = following.get(n..n + 7)?;
        let back = &next[0];
        if back.frame - frame <= 45
            && (back.x - last.x).abs() < 0.08 * w
            && (back.y - peak.y).abs() < 0.08 * h
            && next[6].frame - back.frame <= 8
            && back.y - next[6].y > 0.08 * h
            && speed(back, &next[6]) > speed(&peak, last) * 1.25
        {
            return Some(ImpactTail::Redirect);
        }
    }
    if elapsed < 14 || tail.len() < 12 {
        return None;
    }
    let position = [peak.x / w, peak.y / h];
    let [x, y] = court.to_court(position)?;
    let boundary = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
        .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
    let roll = descent >= 0.18 * h
        && boundary <= 0.0
        && elapsed >= 24
        && tail.iter().take_while(|p| p.frame <= frame + 24).all(|p| {
            let dt = (p.frame - frame) as f64;
            p.y >= peak.y - 0.006 * h
                && (p.x - peak.x).hypot(p.y - peak.y) <= 0.015 * h + incoming * dt * 0.40
        })
        && tail
            .iter()
            .any(|p| (16..=24).contains(&(p.frame - frame)) && p.y - peak.y >= 0.03 * h);
    if !roll {
        if !(-1.0..=1.5).contains(&boundary)
            || rally_end.saturating_sub(frame as u64) > 75
            || tail
                .iter()
                .take_while(|p| p.frame <= frame + 30)
                .any(|p| (p.x - peak.x).abs() > 0.08 * w || p.y > peak.y + 0.012 * h)
        {
            return None;
        }
        let apex = tail
            .iter()
            .take_while(|p| p.frame <= frame + 25)
            .min_by(|a, b| a.y.total_cmp(&b.y))?;
        let rise = peak.y - apex.y;
        if apex.frame - frame < 8
            || rise < 0.025 * h
            || rise > descent * 0.70
            || speed(&peak, apex) > incoming
        {
            return None;
        }
        let ended = following.get(n).map_or_else(
            || observation_end.saturating_sub(last.frame as u64) >= 15,
            |next| next.frame - last.frame >= 16,
        );
        let stopped = ended
            && elapsed <= 24
            && apex.frame >= last.frame - 5
            && speed(&peak, last) <= incoming * 0.80
            && tail[n - 4..]
                .iter()
                .all(|p| (p.x - last.x).hypot(p.y - last.y) < 0.008 * h);
        if !stopped {
            let second = tail
                .iter()
                .filter(|p| (8..=20).contains(&(p.frame - apex.frame)))
                .max_by(|a, b| a.y.total_cmp(&b.y))?;
            let next = tail
                .iter()
                .find(|p| (6..=9).contains(&(p.frame - second.frame)))?;
            if second.y - apex.y < rise * 0.50 || (second.y - peak.y).abs() > 0.04 * h {
                return None;
            }
            if speed(second, next) >= speed(&peak, early) * 0.85 {
                if second.y - next.y > rise * 0.5
                    && speed(second, next) > speed(&peak, early) * 1.15
                {
                    return Some(ImpactTail::Redirect);
                }
                return None;
            }
        }
    }
    if rebound_followed_by_stronger_impulse(points, frame, width, height) {
        return Some(ImpactTail::Redirect);
    }
    Some(ImpactTail::Damped(GroundContact {
        frame: frame as u64,
        position,
        landing: if boundary.abs() <= 0.25 {
            "line_uncertain"
        } else {
            court.tentative_landing(position)?
        }
        .to_owned(),
    }))
}

fn rebound_followed_by_stronger_impulse(
    points: &[BallObservation],
    frame: i64,
    width: u32,
    height: u32,
) -> bool {
    let scale = f64::from(width.max(height));
    let start = points.partition_point(|p| p.frame < frame);
    let end = points.partition_point(|p| p.frame <= frame.saturating_add(60));
    let Some(tail) = points.get(start..end) else {
        return false;
    };
    let Some(first) = tail.first() else {
        return false;
    };
    if first.frame - frame > 2 {
        return false;
    }
    let mut end = tail.len();
    for (i, pair) in tail.windows(2).enumerate() {
        if pair[1].frame - pair[0].frame > 4 {
            end = i + 1;
            break;
        }
    }
    let tail = &tail[..end];
    let settled = tail.windows(9).position(|window| {
        window[8].frame - window[0].frame >= 8
            && window
                .iter()
                .all(|p| (p.x - window[0].x).hypot(p.y - window[0].y) <= scale * 0.003)
    });
    let tail = settled.map_or(tail, |i| &tail[..i]);
    let get = |frame| {
        tail.binary_search_by_key(&frame, |p| p.frame)
            .ok()
            .map(|i| tail[i])
    };
    super::trajectory_direction_breaks(tail, super::DirectionBreakConfig::default())
        .into_iter()
        .filter(|impact| impact.frame >= frame.saturating_add(8))
        .find(|impact| {
            let Some(before) = impact.before_frames.first().and_then(|&f| get(f)) else {
                return false;
            };
            let Some(after) = impact.after_frames.last().and_then(|&f| get(f)) else {
                return false;
            };
            impact.position[1] - before.y >= scale * 0.006
                && impact.position[1] - after.y >= scale * 0.006
                && impact.motion.angle >= 100.0
        })
        .is_some_and(|impact| {
            let motion = impact.motion;
            motion.speed_before >= scale * 0.003
                && motion.speed_after >= motion.speed_before * 1.25
                && motion.speed_after - motion.speed_before >= scale * 0.004
        })
}

fn calibrated_boundary_rebound(
    points: &[BallObservation],
    frame: i64,
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
    observation_end_frame: u64,
) -> Option<GroundContact> {
    let at = u64::try_from(frame).ok()?;
    if width == 0 || height == 0 || rally_end_frame.checked_sub(at)? > 80 {
        return None;
    }
    let i = points.binary_search_by_key(&frame, |p| p.frame).ok()?;
    let peak = points[i];
    let [w, h] = [f64::from(width), f64::from(height)];
    let position = [peak.x / w, peak.y / h];
    let [x, y] = court.to_court(position)?;
    let boundary = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
        .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
    if !(-0.6..=2.0).contains(&boundary) {
        return None;
    }
    let before = &points[points.partition_point(|p| p.frame < frame - 16)..=i];
    let first = before.first()?;
    let descent = (peak.y - first.y) / h;
    if before.len() < 12
        || frame - first.frame < 13
        || descent < 0.025
        || before
            .windows(2)
            .any(|p| p[1].frame - p[0].frame > 3 || p[1].y + h * 0.006 < p[0].y)
        || before.iter().any(|p| p.y > peak.y + h * 0.003)
    {
        return None;
    }
    let following = &points[i + 1..points.partition_point(|p| p.frame <= frame + 60)];
    let n = following
        .windows(2)
        .position(|pair| pair[1].frame - pair[0].frame > 6)
        .map_or(following.len(), |j| j + 1);
    let tail = &following[..n];
    let last = tail.last()?;
    if tail.len() < 28
        || tail[0].frame - frame > 3
        || last.frame - frame < 32
        || tail
            .iter()
            .any(|p| (p.x - peak.x).abs() > w * 0.12 || p.y > peak.y + h * 0.035)
        || tail.iter().take(6).any(|p| p.y > peak.y + h * 0.003)
    {
        return None;
    }
    let apex_index = tail
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.y.total_cmp(&b.y))?
        .0;
    let apex = tail[apex_index];
    let rise = (peak.y - apex.y) / h;
    if !(8..=30).contains(&(apex.frame - frame))
        || !(0.018..=0.12).contains(&rise)
        || last.frame - apex.frame < 10
        || !tail[apex_index + 1..].windows(4).any(|p| {
            p[3].frame - p[0].frame <= 8 && p.iter().all(|v| v.y >= apex.y + rise * h * 0.75)
        })
    {
        return None;
    }
    let settled = tail[tail.len() - 6..]
        .windows(2)
        .all(|p| (p[1].x - p[0].x).abs() <= w * 0.006 && (p[1].y - p[0].y).abs() <= h * 0.004)
        && (last.y - peak.y).abs() <= h * 0.025
        && (last.y - tail[tail.len() - 6].y).abs() <= h * 0.006;
    let ended = points.get(i + 1 + n).map_or_else(
        || observation_end_frame.saturating_sub(last.frame as u64) >= 12,
        |next| next.frame - last.frame >= 12,
    );
    if !settled && !ended {
        return None;
    }
    let projection = court.flight_projection(2.43)?;
    let fits = consistent_contact_fits(points, frame, true, &projection, [w, h])?;
    if !fits.iter().all(|f| {
        (-0.40..=0.45).contains(&f[2])
            && f[5] < -2.0
            && court
                .floor_to_image([f[0], f[1]])
                .is_some_and(|p| (p[0] - position[0]).hypot(p[1] - position[1]) <= 0.025)
    }) {
        return None;
    }
    let landing = if boundary.abs() <= 0.25 {
        "line_uncertain"
    } else {
        court.tentative_landing(position)?
    };
    Some(GroundContact {
        frame: at,
        position,
        landing: landing.to_owned(),
    })
}

fn calibrated_terminal_rebound(
    observed: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
    observation_end_frame: u64,
) -> Option<GroundContact> {
    let frame = u64::try_from(impact.frame).ok()?;
    if !impact.contact_observed || rally_end_frame.checked_sub(frame)? > 75 {
        return None;
    }
    let dimensions = [f64::from(width), f64::from(height)];
    let index = observed
        .binary_search_by_key(&impact.frame, |p| p.frame)
        .ok()?;
    let peak = observed[index];
    let position = [peak.x / dimensions[0], peak.y / dimensions[1]];
    let projection = court.flight_projection(2.43)?;
    let fits = consistent_contact_fits(observed, impact.frame, true, &projection, dimensions)?;
    let landing = court.tentative_landing(position)?;
    if !matches!(landing, "far_half" | "near_half")
        || !fits.iter().all(|f| {
            (-0.25..=0.6).contains(&f[2])
                && f[5] < -2.0
                && court.floor_to_image([f[0], f[1]]).is_some_and(|p| {
                    (p[0] - position[0]).hypot(p[1] - position[1]) <= 0.05
                        && court.tentative_landing(p) == Some(landing)
                })
        })
    {
        return None;
    }
    let lo = observed.partition_point(|p| p.frame < impact.frame - 24);
    let approach = &observed[lo..=index];
    let descent = (peak.y - approach.iter().map(|p| p.y).reduce(f64::min)?) / dimensions[1];
    let following = &observed[index + 1..];
    let n = following
        .windows(2)
        .position(|pair| pair[1].frame - pair[0].frame > 9)
        .map_or(following.len(), |i| i + 1);
    let tail = &following[..n];
    let last = tail.last()?;
    if descent < 0.045
        || tail.len() < 12
        || tail[0].frame - peak.frame > 3
        || !(24..=45).contains(&(last.frame - peak.frame))
        || following.get(n).map_or_else(
            || observation_end_frame.saturating_sub(last.frame as u64) < 12,
            |next| next.frame - last.frame < 12,
        )
        || tail.iter().any(|p| {
            (p.x - peak.x).abs() > dimensions[0] * 0.07 || p.y > peak.y + dimensions[1] * 0.025
        })
    {
        return None;
    }
    let apex = tail.iter().min_by(|a, b| a.y.total_cmp(&b.y))?;
    let rise = (peak.y - apex.y) / dimensions[1];
    if !(5..=25).contains(&(apex.frame - peak.frame))
        || !(0.02..=0.14).contains(&rise)
        || rise > descent * 0.9
        || last.frame - apex.frame < 8
        || !tail[tail.len() - 2..]
            .iter()
            .all(|p| (p.y - peak.y).abs() <= dimensions[1] * 0.025)
    {
        return None;
    }
    Some(GroundContact {
        frame,
        position,
        landing: landing.to_owned(),
    })
}

fn calibrated_elastic_floor_rebound(
    points: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
) -> Option<GroundContact> {
    let frame = u64::try_from(impact.frame).ok()?;
    if !impact.contact_observed || rally_end_frame.checked_sub(frame)? > 45 {
        return None;
    }
    let dimensions = [f64::from(width), f64::from(height)];
    let index = points
        .binary_search_by_key(&impact.frame, |p| p.frame)
        .ok()?;
    let peak = points[index];
    let position = [peak.x / dimensions[0], peak.y / dimensions[1]];
    let zones = court.zones()?;
    let top = zones
        .near_half
        .iter()
        .chain(&zones.far_half)
        .map(|p| p[1])
        .reduce(f64::min)?;
    if !(top - 0.005..=top + 0.12).contains(&position[1]) {
        return None;
    }
    let projection = court.flight_projection(2.43)?;
    let before = consistent_contact_fits(points, impact.frame, true, &projection, dimensions)?;
    let landing = court.tentative_landing(position)?;
    if !matches!(landing, "far_half" | "near_half" | "line_uncertain" | "out") {
        return None;
    }
    let [x, y] = court.to_court(position)?;
    let boundary = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
        .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
    if boundary > 2.0 {
        return None;
    }
    for incoming in before {
        if !(-0.25..=0.45).contains(&incoming[2])
            || incoming[5] >= -2.0
            || !court
                .floor_to_image([incoming[0], incoming[1]])
                .is_some_and(|p| (p[0] - position[0]).hypot(p[1] - position[1]) <= 0.025)
        {
            return None;
        }
        for window in [18, 24] {
            let end = points.partition_point(|p| p.frame <= impact.frame + window);
            let samples = &points[index..end];
            if samples.len() * 10 < (window as usize + 1) * 8
                || samples.last()?.frame < impact.frame + window - 2
                || samples.windows(2).any(|p| p[1].frame - p[0].frame > 3)
            {
                return None;
            }
            let origin = [incoming[0], incoming[1], incoming[2]];
            let normalized = |p: &BallObservation| {
                (
                    (p.frame - impact.frame) as f64 / 30.0,
                    [p.x / dimensions[0], p.y / dimensions[1]],
                )
            };
            let velocity = crate::ball_flight::fit_projected_ballistic_departure(
                &projection,
                origin,
                samples.iter().map(normalized),
            )?;
            if velocity[2] <= 1.0
                || velocity[2] > -incoming[5] * 0.98
                || velocity[0].hypot(velocity[1]) > incoming[3].hypot(incoming[4]) + 0.5
            {
                return None;
            }
            let mut squared_error = 0.0;
            for (t, measured) in samples.iter().map(normalized) {
                let position = [
                    origin[0] + velocity[0] * t,
                    origin[1] + velocity[1] * t,
                    origin[2] + velocity[2] * t - 4.905 * t * t,
                    1.0,
                ];
                if position[2] < -0.25 {
                    return None;
                }
                let projected =
                    projection.map(|row| row.iter().zip(position).map(|(a, b)| a * b).sum::<f64>());
                if projected[2] <= 0.0 {
                    return None;
                }
                let error = (projected[0] / projected[2] - measured[0])
                    .hypot(projected[1] / projected[2] - measured[1]);
                if !error.is_finite() || error > 0.014 {
                    return None;
                }
                squared_error += error * error;
            }
            if (squared_error / samples.len() as f64).sqrt() > 0.006 {
                return None;
            }
        }
    }
    let lo = points.partition_point(|p| p.frame < impact.frame - 10);
    let hi = points.partition_point(|p| p.frame <= impact.frame + 10);
    let approach = &points[lo..=index];
    let departure = &points[index..hi];
    if approach.len() < 7
        || departure.len() < 7
        || peak.y - approach.first()?.y < dimensions[1] * 0.015
        || peak.y - departure.last()?.y < dimensions[1] * 0.015
        || approach
            .windows(2)
            .any(|p| p[1].y + dimensions[1] * 0.008 < p[0].y)
        || departure
            .windows(2)
            .any(|p| p[1].y > p[0].y + dimensions[1] * 0.008)
    {
        return None;
    }
    Some(GroundContact {
        frame,
        position,
        landing: if boundary.abs() <= 0.25 {
            "line_uncertain"
        } else {
            landing
        }
        .to_owned(),
    })
}

fn contact_flight_fit(
    points: &[BallObservation],
    frame: i64,
    before: bool,
    projection: &[[f64; 4]; 3],
    dimensions: [f64; 2],
    window: i64,
) -> Option<[f64; 6]> {
    if !(0..=i32::MAX as i64).contains(&frame) {
        return None;
    }
    let (start, end) = if before {
        (frame - window, frame)
    } else {
        (frame, frame + window)
    };
    let lo = points.partition_point(|p| p.frame < start);
    let hi = points.partition_point(|p| p.frame <= end);
    let samples = points.get(lo..hi)?;
    if samples.len() * 10 < (window as usize + 1) * 7
        || (samples.first()?.frame - start) > 3
        || (end - samples.last()?.frame) > 3
        || samples
            .windows(2)
            .any(|p| p[1].frame <= p[0].frame || p[1].frame - p[0].frame > 4)
    {
        return None;
    }
    let normalized = |p: &BallObservation| {
        (
            (p.frame - frame) as f64 / 30.0,
            [p.x / dimensions[0], p.y / dimensions[1]],
        )
    };
    let fit = fit_projected_ballistic_flight(projection, samples.iter().map(normalized))?;
    let [x, y, z, vx, vy, vz] = fit;
    if x.abs() > 20.0
        || y.abs() > 10.0
        || !(-1.0..=8.0).contains(&z)
        || vx.hypot(vy).hypot(vz) > 35.0
    {
        return None;
    }
    let mut squared_error = 0.0;
    for (t, point) in samples.iter().map(normalized) {
        let position = [x + vx * t, y + vy * t, z + vz * t - 4.905 * t * t, 1.0];
        let projected =
            projection.map(|row| row.iter().zip(position).map(|(a, b)| a * b).sum::<f64>());
        if projected[2] <= 0.0 {
            return None;
        }
        let residual =
            (projected[0] / projected[2] - point[0]).hypot(projected[1] / projected[2] - point[1]);
        if !residual.is_finite() || residual > 0.05 {
            return None;
        }
        squared_error += residual * residual;
    }
    ((squared_error / samples.len() as f64).sqrt() <= 0.015).then_some(fit)
}

pub(crate) fn consistent_contact_fits(
    points: &[BallObservation],
    frame: i64,
    before: bool,
    projection: &[[f64; 4]; 3],
    dimensions: [f64; 2],
) -> Option<[[f64; 6]; 2]> {
    let a = contact_flight_fit(points, frame, before, projection, dimensions, 24)?;
    let b = contact_flight_fit(points, frame, before, projection, dimensions, 30)?;
    ((a[2] - b[2]).abs() <= 0.6 && (a[0] - b[0]).hypot(a[1] - b[1]) <= 2.5).then_some([a, b])
}

fn airborne_contact_supported(
    points: &[BallObservation],
    frame: i64,
    court: &CourtTransform,
    width: u32,
    height: u32,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(projection) = court.flight_projection(2.43) else {
        return false;
    };
    let dimensions = [f64::from(width), f64::from(height)];
    let Some(before) = consistent_contact_fits(points, frame, true, &projection, dimensions) else {
        return false;
    };
    let Some(after) = consistent_contact_fits(points, frame, false, &projection, dimensions) else {
        return false;
    };
    before.iter().chain(&after).all(|fit| fit[2] >= 0.75)
        && (before[1][2] - after[1][2]).abs() <= 0.75
}

pub fn terminal_loss_ground_contacts(
    observed: &[BallObservation],
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
) -> Vec<GroundContact> {
    terminal_loss_ground_contacts_at(observed, court, width, height, rally_end_frame, |_| true)
}
pub fn terminal_loss_ground_contacts_at(
    observed: &[BallObservation],
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
    detected: impl Fn(i64) -> bool,
) -> Vec<GroundContact> {
    if width == 0
        || height == 0
        || observed
            .iter()
            .any(|p| !(0..=i32::MAX as i64).contains(&p.frame))
        || observed.windows(2).any(|p| p[0].frame >= p[1].frame)
    {
        return Vec::new();
    }
    let Some(projection) = court.flight_projection(2.43) else {
        return Vec::new();
    };
    let dimensions = [f64::from(width), f64::from(height)];
    observed
        .windows(2)
        .filter_map(|pair| {
            let last = pair[0];
            if last.frame < 0
                || last.frame as u64 > rally_end_frame
                || pair[1].frame - last.frame < 12
            {
                return None;
            }
            let first = observed.partition_point(|p| p.frame < last.frame - 2);
            let stop = observed.partition_point(|p| p.frame <= last.frame);
            let (impact, x, y, position) = observed[first..stop]
                .iter()
                .filter(|p| detected(p.frame))
                .find_map(|p| {
                    let fits =
                        consistent_contact_fits(observed, p.frame, true, &projection, dimensions)?;
                    if !fits
                        .iter()
                        .all(|f| (-0.25..=0.40).contains(&f[2]) && f[5] < -2.0)
                    {
                        return None;
                    }
                    let [x, y, ..] = fits[1];
                    let position = court.floor_to_image([x, y])?;
                    let measured = [p.x / dimensions[0], p.y / dimensions[1]];
                    ((position[0] - measured[0]).hypot(position[1] - measured[1]) <= 0.05
                        && x.abs() <= 12.0
                        && y.abs() <= 7.5)
                        .then_some((p.frame, x, y, position))
                })?;
            let distance = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
                .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
            let landing = if distance.abs() <= 0.25 {
                "line_uncertain"
            } else {
                court.tentative_landing(position)?
            };
            Some(GroundContact {
                frame: impact as u64,
                position,
                landing: landing.to_owned(),
            })
        })
        .collect()
}

fn short_damped_out_rebound(
    points: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
) -> Option<GroundContact> {
    if !impact.contact_observed {
        return None;
    }
    let [w, h] = [f64::from(width), f64::from(height)];
    let peak = points
        .iter()
        .filter(|p| p.frame.abs_diff(impact.frame) <= 2)
        .max_by(|a, b| a.y.total_cmp(&b.y))?;
    let position = [peak.x / w, peak.y / h];
    let zones = court.zones()?;
    let top = zones
        .near_half
        .iter()
        .chain(&zones.far_half)
        .map(|p| p[1])
        .reduce(f64::min)?;
    if !(top - 0.045..top - 0.005).contains(&position[1]) {
        return None;
    }
    let [x, y] = court.to_court(position)?;
    let outside = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
        .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
    if !(0.25..=3.0).contains(&outside) {
        return None;
    }
    let frame = peak.frame;
    let lo = points.partition_point(|p| p.frame < frame - 17);
    let mid = points.partition_point(|p| p.frame <= frame);
    let hi = points.partition_point(|p| p.frame <= frame + 40);
    let before = &points[lo..mid];
    let after = &points[mid..hi];
    let tail_len = after
        .windows(2)
        .position(|p| p[1].frame - p[0].frame > 6)
        .map_or(after.len(), |i| i + 1);
    let tail = &after[..tail_len];
    let start = before.first()?;
    let last = tail.last()?;
    let descent = (peak.y - start.y) / h;
    if before.len() < 12
        || tail.len() < 10
        || frame - start.frame < 12
        || descent < 0.045
        || before
            .windows(2)
            .any(|p| p[1].frame - p[0].frame > 3 || p[1].y + h * 0.008 < p[0].y)
        || tail[0].frame - frame > 2
        || !(10..=20).contains(&(last.frame - frame))
        || after
            .get(tail_len)
            .is_some_and(|p| p.frame - last.frame < 16)
        || tail
            .iter()
            .any(|p| (p.x - peak.x).abs() > w * 0.025 || p.y > peak.y + h * 0.006)
    {
        return None;
    }
    let apex = tail.iter().min_by(|a, b| a.y.total_cmp(&b.y))?;
    let rise = (peak.y - apex.y) / h;
    if !(5..=13).contains(&(apex.frame - frame))
        || !(0.008..=0.024).contains(&rise)
        || rise > descent * 0.4
        || last.frame - apex.frame < 3
        || (last.y - apex.y) / h < rise * 0.35
        || (last.y - peak.y).abs() > h * 0.012
    {
        return None;
    }
    Some(GroundContact {
        frame: impact.frame as u64,
        position,
        landing: "out".to_owned(),
    })
}
fn distant_sand_rebound(
    points: &[BallObservation],
    impact: &TrajectoryBreak,
    court: &CourtTransform,
    width: u32,
    height: u32,
) -> Option<GroundContact> {
    let [w, h] = [f64::from(width), f64::from(height)];
    let position = [impact.position[0] / w, impact.position[1] / h];
    if position.iter().any(|p| !(-0.5..=1.5).contains(p)) {
        return None;
    }
    let zones = court.zones()?;
    let top = zones
        .near_half
        .iter()
        .chain(&zones.far_half)
        .map(|p| p[1])
        .reduce(f64::min)?;
    if !(top - 0.005..=top + 0.12).contains(&position[1]) {
        return None;
    }
    let [x, y] = court.to_court(position)?;
    let outside = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
        .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
    if !(0.25..=5.0).contains(&outside) {
        return None;
    }
    let frame = impact.frame;
    let lo = points.partition_point(|p| p.frame < frame.saturating_sub(18));
    let hi = points.partition_point(|p| p.frame <= frame.saturating_add(48));
    let local = &points[lo..hi];
    let split = local.partition_point(|p| p.frame <= frame);
    let (before, after) = local.split_at(split);
    let contiguous_end = after
        .windows(2)
        .position(|p| p[1].frame - p[0].frame > 6)
        .map_or(after.len(), |index| index + 1);
    let after = &after[..contiguous_end];
    if before.len() < 8
        || after.len() < 12
        || before.windows(2).any(|p| p[1].frame - p[0].frame > 6)
        || frame - before.last()?.frame > 3
        || after.first()?.frame - frame > 3
    {
        return None;
    }
    let start = before.first()?;
    let approach = before.last()?;
    let descent = position[1] - start.y / h;
    let low_arc = (0.045..0.075).contains(&descent)
        && outside >= 0.5
        && frame - start.frame >= 15
        && impact.motion.speed_before.is_finite()
        && impact.motion.speed_after.is_finite()
        && impact.motion.speed_before > 0.0
        && (0.0..=impact.motion.speed_before * 0.9).contains(&impact.motion.speed_after)
        && before.iter().all(|p| (p.x / w - position[0]).abs() <= 0.02);
    if frame - start.frame < 12
        || (descent < 0.075 && !low_arc)
        || (approach.y / h - position[1]).abs() > 0.018
        || before.windows(2).any(|p| p[1].y + h * 0.012 < p[0].y)
    {
        return None;
    }
    let apex = after
        .iter()
        .enumerate()
        .filter(|(_, p)| (frame + 5..=frame + 30).contains(&p.frame))
        .min_by(|(_, a), (_, b)| a.y.total_cmp(&b.y))?;
    let rise = position[1] - apex.1.y / h;
    if rise < 0.025 || rise > descent * if low_arc { 1.05 } else { 0.75 } {
        return None;
    }
    let returned = after[apex.0 + 1..].windows(4).position(|window| {
        window[0].frame - apex.1.frame >= 6
            && window[3].frame - window[0].frame <= 8
            && window
                .iter()
                .all(|p| (p.y / h - position[1]).abs() <= 0.018)
            && (window[3].y - window[0].y).abs() <= h * 0.015
    });
    if low_arc {
        let return_end = apex.0 + 1 + returned? + 4;
        let confirmed = &after[..return_end];
        if confirmed
            .iter()
            .any(|p| (p.x / w - position[0]).abs() > 0.05)
            || rebound_followed_by_stronger_impulse(
                &points[..points.partition_point(|p| p.frame <= confirmed[return_end - 1].frame)],
                frame,
                width,
                height,
            )
        {
            return None;
        }
    } else if after.iter().any(|p| (p.x / w - position[0]).abs() > 0.06) {
        return None;
    }
    let damped_return = after[apex.0 + 1..].windows(2).any(|window| {
        let elapsed = (window[1].frame - apex.1.frame) as f64;
        let recovery = window[1].y / h - apex.1.y / h;
        let approach_speed = descent / (frame - start.frame) as f64;
        elapsed >= 8.0
            && window[1].frame - window[0].frame <= 6
            && window.iter().all(|p| p.y / h - apex.1.y / h >= rise * 0.65)
            && (window[1].y / h - position[1]).abs() <= 0.035
            && recovery / elapsed <= approach_speed * 0.65
            && window[1].y + h * 0.006 >= window[0].y
    });
    (returned.is_some() || (!low_arc && damped_return)).then_some(GroundContact {
        frame: frame as u64,
        position,
        landing: "out".to_owned(),
    })
}

pub fn rolling_ground_contacts(
    points: &[BallObservation],
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
) -> Vec<GroundContact> {
    rolling_ground_contacts_at(points, court, width, height, rally_end_frame, |_| true)
}
pub fn rolling_ground_contacts_at(
    points: &[BallObservation],
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
    detected: impl Fn(i64) -> bool,
) -> Vec<GroundContact> {
    if width == 0
        || height == 0
        || points.windows(2).any(|p| p[0].frame >= p[1].frame)
        || points.iter().any(|p| {
            p.frame < 0 || p.frame > i32::MAX as i64 || !p.x.is_finite() || !p.y.is_finite()
        })
    {
        return Vec::new();
    }
    let mut contacts: Vec<GroundContact> = Vec::new();
    for split in 5..points.len().saturating_sub(4) {
        if !detected(points[split - 1].frame) {
            continue;
        }
        let before = &points[split - 5..split];
        let left = before[4];
        let right = points[split];
        let gap = right.frame - left.frame - 1;
        if gap > 12 || before.windows(2).any(|p| p[1].frame - p[0].frame > 2) {
            continue;
        }
        let after_end = if gap <= 1 {
            points.partition_point(|p| p.frame <= right.frame + 12)
        } else {
            split + 5
        };
        let after = &points[split..after_end];
        if after.len() < 5
            || after.last().unwrap().frame - right.frame < if gap <= 1 { 10 } else { 4 }
            || after.last().unwrap().frame - right.frame > 12
            || after
                .windows(2)
                .any(|p| p[1].frame - p[0].frame > if gap <= 1 { 2 } else { 6 })
        {
            continue;
        }
        if let Some(contact) = rolling_transition(
            before,
            after,
            &points[split..],
            court,
            (width, height),
            gap,
            rally_end_frame,
        ) {
            if rally_end_frame.saturating_sub(contact.frame) > 45
                && rebound_followed_by_stronger_impulse(points, contact.frame as i64, width, height)
            {
                continue;
            }
            if contacts
                .last()
                .is_none_or(|prior| contact.frame.saturating_sub(prior.frame) > 12)
            {
                contacts.push(contact);
            }
        }
    }
    contacts
}

pub fn terminal_ground_contacts(
    points: &[BallObservation],
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
) -> Vec<GroundContact> {
    terminal_ground_contacts_with_context(
        points,
        court,
        width,
        height,
        rally_end_frame,
        rally_end_frame,
    )
}

pub fn terminal_ground_contacts_with_context(
    points: &[BallObservation],
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
    observation_end_frame: u64,
) -> Vec<GroundContact> {
    terminal_ground_contacts_with_context_at(
        points,
        court,
        width,
        height,
        rally_end_frame,
        observation_end_frame,
        |_| true,
    )
}
pub fn terminal_ground_contacts_with_context_at(
    points: &[BallObservation],
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
    observation_end_frame: u64,
    detected: impl Fn(i64) -> bool,
) -> Vec<GroundContact> {
    if width == 0
        || height == 0
        || points.windows(2).any(|p| p[0].frame >= p[1].frame)
        || points.iter().any(|p| {
            p.frame < 0 || p.frame > i32::MAX as i64 || !p.x.is_finite() || !p.y.is_finite()
        })
    {
        return Vec::new();
    }
    let mut contacts: Vec<GroundContact> = Vec::new();
    for split in 5..points.len() {
        if !detected(points[split - 1].frame) {
            continue;
        }
        if let Some(contact) = calibrated_boundary_rebound(
            points,
            points[split - 1].frame,
            court,
            width,
            height,
            rally_end_frame,
            observation_end_frame,
        ) {
            if contacts
                .last()
                .is_none_or(|prior| contact.frame.saturating_sub(prior.frame) > 12)
            {
                contacts.push(contact);
            }
            continue;
        }
        if let Some(contact) = short_terminal_rebound(
            points,
            split - 1,
            court,
            width,
            height,
            rally_end_frame,
            observation_end_frame,
        ) {
            if contacts
                .last()
                .is_none_or(|prior| contact.frame.saturating_sub(prior.frame) > 12)
            {
                contacts.push(contact);
            }
            continue;
        }
        let before = &points[split - 5..split];
        if points[split].frame - before[4].frame > 6
            || before.windows(2).any(|p| p[1].frame - p[0].frame > 2)
        {
            continue;
        }
        if let Some(contact) = terminal_rolling_transition(
            before,
            &points[split..],
            court,
            width,
            height,
            rally_end_frame,
        ) {
            if contacts
                .last()
                .is_none_or(|prior| contact.frame.saturating_sub(prior.frame) > 12)
            {
                contacts.push(contact);
            }
        }
    }
    contacts
}

fn short_terminal_rebound(
    points: &[BallObservation],
    at: usize,
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
    observation_end_frame: u64,
) -> Option<GroundContact> {
    let [w, h] = [f64::from(width), f64::from(height)];
    let peak = points[at];
    if rally_end_frame.saturating_sub(peak.frame as u64) > 45
        || points[at - 1].y > peak.y
        || points[at + 1].y >= peak.y
    {
        return None;
    }
    let lo = points.partition_point(|p| p.frame < peak.frame - 15);
    let before = &points[lo..=at];
    let start = before.first()?;
    let descent = (peak.y - start.y) / h;
    if before.len() < 10
        || peak.frame - start.frame < 12
        || descent < 0.06
        || before
            .windows(2)
            .any(|p| p[1].frame - p[0].frame > 2 || p[1].y + h * 0.004 < p[0].y)
    {
        return None;
    }
    let tail = &points[at + 1..];
    let limit = tail.partition_point(|p| p.frame <= peak.frame + 7);
    let n = tail[..limit]
        .windows(2)
        .position(|p| p[1].frame - p[0].frame > 2)
        .map_or(limit, |i| i + 1);
    let after = &tail[..n];
    let end = after.last()?;
    let rise = (peak.y - end.y) / h;
    if !(3..=7).contains(&(end.frame - peak.frame))
        || after.len() < 3
        || after[0].frame - peak.frame > 2
        || !(0.006..=0.027).contains(&rise)
        || rise > descent * 0.3
        || tail.get(n).map_or(
            observation_end_frame.saturating_sub(end.frame as u64) < 15,
            |p| p.frame - end.frame < 16,
        )
        || after
            .iter()
            .any(|p| (p.x - peak.x).abs() > w * 0.018 || p.y > peak.y + h * 0.002)
        || after.windows(2).any(|p| p[1].y > p[0].y + h * 0.002)
    {
        return None;
    }
    let incoming_speed =
        ((peak.x - start.x) / w).hypot(descent) / (peak.frame - start.frame) as f64;
    let outgoing_speed = ((end.x - peak.x) / w).hypot(rise) / (end.frame - peak.frame) as f64;
    if outgoing_speed > incoming_speed * 0.88 {
        return None;
    }
    let position = [peak.x / w, peak.y / h];
    let zones = court.zones()?;
    let top = zones
        .near_half
        .iter()
        .chain(&zones.far_half)
        .map(|p| p[1])
        .reduce(f64::min)?;
    if position[1] < top + 0.10 {
        return None;
    }
    let [x, y] = court.to_court(position)?;
    let distance = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
        .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
    if distance > 0.8 {
        return None;
    }
    let landing = if distance.abs() <= 0.25 {
        "line_uncertain"
    } else {
        court.tentative_landing(position)?
    };
    Some(GroundContact {
        frame: peak.frame as u64,
        position,
        landing: landing.to_owned(),
    })
}

fn terminal_rolling_transition(
    before: &[BallObservation],
    following: &[BallObservation],
    court: &CourtTransform,
    width: u32,
    height: u32,
    rally_end_frame: u64,
) -> Option<GroundContact> {
    let [w, h] = [f64::from(width), f64::from(height)];
    let first = before[0];
    let impact = *before.last()?;
    let span = (impact.frame - first.frame) as f64;
    let descent = (impact.y - first.y) / h;
    let incoming_speed = ((impact.x - first.x) / w).hypot(descent) / span;
    if descent < 0.075
        || descent / span < 0.012
        || before.windows(2).any(|p| p[1].y + h * 0.003 < p[0].y)
    {
        return None;
    }
    let mut previous = impact;
    let mut count = 0;
    for point in following {
        if point.frame - previous.frame > 6 || point.frame - impact.frame > 14 {
            break;
        }
        let speed = ((point.x - previous.x) / w).hypot((point.y - previous.y) / h)
            / (point.frame - previous.frame) as f64;
        if point.y > impact.y + h * 0.006
            || point.y < impact.y - h * 0.025
            || speed > incoming_speed * 0.5
        {
            return None;
        }
        previous = *point;
        count += 1;
    }
    if count < 2 || previous.frame - impact.frame < 3 {
        return None;
    }
    let mean_speed = ((previous.x - impact.x) / w).hypot((previous.y - impact.y) / h)
        / (previous.frame - impact.frame) as f64;
    let sustained_settle = count >= 8
        && previous.frame - impact.frame >= 12
        && mean_speed <= incoming_speed * 0.2
        && following[..count]
            .iter()
            .all(|p| (p.y - impact.y).abs() <= h * 0.012);
    let tracking_loss = following.get(count).map_or_else(
        || rally_end_frame.saturating_sub(previous.frame as u64) >= 15,
        |next| next.frame - previous.frame >= 16,
    );
    if mean_speed > incoming_speed * 0.35 || !(sustained_settle || tracking_loss) {
        return None;
    }
    let position = [impact.x / w, impact.y / h];
    let zones = court.zones()?;
    let top = zones
        .near_half
        .iter()
        .chain(&zones.far_half)
        .map(|p| p[1])
        .reduce(f64::min)?;
    if position[1] < top + 0.12 {
        return None;
    }
    let [x, y] = court.to_court(position)?;
    let distance = (x.abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
        .max(y.abs() - crate::court_geometry::COURT_WIDTH_M / 2.0);
    if distance > 0.8 {
        return None;
    }
    let landing = if distance.abs() <= 0.25 {
        "line_uncertain"
    } else {
        court.tentative_landing(position)?
    };
    Some(GroundContact {
        frame: impact.frame as u64,
        position,
        landing: landing.to_owned(),
    })
}

fn terminal_perspective_roll(
    following: &[BallObservation],
    court: &CourtTransform,
    [w, h]: [f64; 2],
    frame: u64,
    origin: [f64; 2],
    rally_end_frame: u64,
) -> bool {
    let Some(first) = following.first() else {
        return false;
    };
    let n = following
        .windows(2)
        .position(|p| p[1].frame - p[0].frame > 3)
        .map_or(following.len(), |i| i + 1);
    let tail = &following[..n];
    let Some(last) = tail.last() else {
        return false;
    };
    if first.frame - frame as i64 > 2
        || last.frame - (frame as i64) < 24
        || last.frame - frame as i64 > 48
        || tail.len() < 20
        || following.get(n).map_or_else(
            || rally_end_frame.saturating_sub(last.frame as u64) < 10,
            |next| next.frame - last.frame < 12,
        )
    {
        return false;
    }
    let Some(projected) = tail
        .iter()
        .map(|p| court.to_court([p.x / w, p.y / h]))
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    let end = projected[projected.len() - 1];
    let direction = [end[0] - origin[0], end[1] - origin[1]];
    let length = direction[0].hypot(direction[1]);
    if length < 1.0 {
        return false;
    }
    let mut previous_progress = 0.0_f64;
    for p in &projected {
        let delta = [p[0] - origin[0], p[1] - origin[1]];
        let progress = (delta[0] * direction[0] + delta[1] * direction[1]) / length;
        let lateral = (delta[0] * direction[1] - delta[1] * direction[0]).abs() / length;
        if lateral > 0.65 || progress + 0.25 < previous_progress {
            return false;
        }
        previous_progress = previous_progress.max(progress);
    }
    let mid = tail.partition_point(|p| p.frame < frame as i64 + 12);
    let Some(p) = projected.get(mid) else {
        return false;
    };
    let first_speed =
        (p[0] - origin[0]).hypot(p[1] - origin[1]) / (tail[mid].frame - frame as i64) as f64;
    let last_speed = (end[0] - p[0]).hypot(end[1] - p[1]) / (last.frame - tail[mid].frame) as f64;
    first_speed > 0.015 && first_speed < 0.4 && last_speed <= first_speed * 1.25
}

fn rolling_transition(
    before: &[BallObservation],
    after: &[BallObservation],
    following: &[BallObservation],
    court: &CourtTransform,
    (width, height): (u32, u32),
    gap: i64,
    rally_end_frame: u64,
) -> Option<GroundContact> {
    let [w, h] = [f64::from(width), f64::from(height)];
    let first = before[0];
    let left = *before.last()?;
    let right = after[0];
    let last = *after.last()?;
    let slope = |a: BallObservation, b: BallObservation| {
        let span = (b.frame - a.frame) as f64;
        [(b.x - a.x) / span / w, (b.y - a.y) / span / h]
    };
    let incoming = slope(first, left);
    let outgoing = slope(right, last);
    let incoming_speed = incoming[0].hypot(incoming[1]);
    let outgoing_speed = outgoing[0].hypot(outgoing[1]);
    let perspective_roll = outgoing_speed > incoming_speed * 0.45;
    if incoming[1] < 0.006
        || (perspective_roll
            && (gap > 1
                || outgoing_speed > incoming_speed * 0.85
                || outgoing[1].abs() > incoming[1] * 0.45
                || incoming[1] < 0.008
                || slope(left, after[2])[1] > incoming[1] * 0.55
                || after[..4]
                    .windows(2)
                    .any(|p| slope(p[0], p[1])[1] > incoming[1] * 0.8)))
        || before.windows(2).any(|p| p[1].y + h * 0.003 < p[0].y)
    {
        return None;
    }
    let dt = (right.frame - left.frame) as f64;
    let difference = incoming[1] - outgoing[1];
    if difference <= 0.0 {
        return None;
    }
    let offset = ((right.y - left.y) / h - outgoing[1] * dt) / difference;
    if !(-0.5..=dt + 0.5).contains(&offset) {
        return None;
    }
    let offset = offset.clamp(0.0, dt);
    let left_x = left.x / w + incoming[0] * offset;
    let right_x = right.x / w - outgoing[0] * (dt - offset);
    if (left_x - right_x).abs() > 0.012 {
        return None;
    }
    let position = [(left_x + right_x) * 0.5, left.y / h + incoming[1] * offset];
    if position.iter().any(|p| !(-0.5..=1.5).contains(p)) {
        return None;
    }
    let origin = court.to_court(position)?;
    let boundary_distance = |point: [f64; 2]| {
        (point[0].abs() - crate::court_geometry::COURT_LENGTH_M / 2.0)
            .max(point[1].abs() - crate::court_geometry::COURT_WIDTH_M / 2.0)
    };
    let distance_m = boundary_distance(origin);
    if !(-0.8..=0.8).contains(&distance_m) && (gap > 1 || distance_m > 0.8) {
        return None;
    }
    let projected = after
        .iter()
        .map(|p| court.to_court([p.x / w, p.y / h]))
        .collect::<Option<Vec<_>>>()?;
    let end = *projected.last()?;
    let frame = (left.frame + offset.round() as i64) as u64;
    if perspective_roll
        && (origin[0].abs() > 1.2
            || distance_m > 0.0
            || rally_end_frame.saturating_sub(frame) > 60
            || !terminal_perspective_roll(following, court, [w, h], frame, origin, rally_end_frame)
            || rebound_followed_by_stronger_impulse(following, right.frame, width, height))
    {
        return None;
    }
    if !perspective_roll
        && rally_end_frame.saturating_sub(frame) > 45
        && (distance_m.abs() > 0.8 || boundary_distance(end) < -0.8)
    {
        return None;
    }
    let direction = [end[0] - origin[0], end[1] - origin[1]];
    let length = direction[0].hypot(direction[1]);
    if length < 0.3 || length / (last.frame - left.frame) as f64 > 0.4 {
        return None;
    }
    let mut previous_progress = 0.0_f64;
    for point in projected {
        if point[0].abs() > crate::court_geometry::COURT_LENGTH_M / 2.0 + 6.0
            || point[1].abs() > crate::court_geometry::COURT_WIDTH_M / 2.0 + 1.5
        {
            return None;
        }
        let delta = [point[0] - origin[0], point[1] - origin[1]];
        let progress = (delta[0] * direction[0] + delta[1] * direction[1]) / length;
        let lateral = (delta[0] * direction[1] - delta[1] * direction[0]).abs() / length;
        if lateral > 0.5 || progress + 0.25 < previous_progress {
            return None;
        }
        previous_progress = previous_progress.max(progress);
    }
    let landing = if distance_m.abs() <= 0.25 {
        "line_uncertain"
    } else {
        court.tentative_landing(position)?
    };
    Some(GroundContact {
        frame,
        position,
        landing: landing.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::MotionEvidence;

    fn court() -> CourtTransform {
        CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap()
    }

    fn samples(x: f64, upward: bool) -> (Vec<BallObservation>, TrajectoryBreak) {
        let values = [46.0, 55.0, 65.0, 75.0, 85.0, 91.0, 96.0, 100.0, 103.0];
        let points = (0..9)
            .map(|i| BallObservation {
                frame: i,
                x,
                y: if i >= 5 && upward {
                    103.0 - (i - 4) as f64 * 6.0
                } else {
                    values[i as usize]
                },
            })
            .collect();
        let impact = TrajectoryBreak {
            frame: 4,
            position: [x, 85.0],
            motion: MotionEvidence::default(),
            fit_error: 0.5,
            before_frames: vec![0, 1, 2, 3],
            after_frames: vec![5, 6, 7, 8],
            contact_observed: true,
        };
        (points, impact)
    }

    fn impact_from_path(knots: &[(i64, f64, f64)]) -> (Vec<BallObservation>, TrajectoryBreak) {
        let mut points = Vec::new();
        for pair in knots.windows(2) {
            let [(a, x, y), (b, u, v)] = [pair[0], pair[1]];
            for frame in a..b {
                let t = (frame - a) as f64 / (b - a) as f64;
                points.push(BallObservation {
                    frame,
                    x: x + (u - x) * t,
                    y: y + (v - y) * t,
                });
            }
        }
        let &(frame, x, y) = knots.last().unwrap();
        points.push(BallObservation { frame, x, y });
        let impact = TrajectoryBreak {
            frame: 16,
            position: [points[16].x, points[16].y],
            motion: MotionEvidence::default(),
            fit_error: 0.0,
            before_frames: vec![12, 13, 14, 15],
            after_frames: vec![17, 18, 19, 20],
            contact_observed: true,
        };
        (points, impact)
    }

    #[test]
    fn short_damped_rebound_after_steep_descent_requires_terminal_loss() {
        let (points, impact) = impact_from_path(&[
            (0, 400., 300.),
            (16, 410., 760.),
            (17, 400., 730.),
            (19, 380., 710.),
            (20, 360., 738.),
        ]);
        let classify = |end| {
            classify_ground_contact_with_context(
                &points,
                &points,
                &impact,
                &court(),
                1000,
                1000,
                (20, end),
            )
        };
        assert_eq!(classify(60).unwrap().frame, 16);
        assert!(classify(21).is_none());
    }

    #[test]
    fn steep_drop_slows_into_forward_roll_well_before_interval_end() {
        let (points, impact) = impact_from_path(&[
            (0, 400., 220.),
            (16, 440., 600.),
            (24, 470., 630.),
            (32, 490., 680.),
            (42, 550., 770.),
        ]);
        let contact = classify_ground_contact(&points, &impact, &court(), 1000, 1000, 250).unwrap();
        assert_eq!(contact.frame, 16);
        assert!(
            classify_ground_contact(&points[..24], &impact, &court(), 1000, 1000, 250).is_none()
        );
        let (jump, impact) = impact_from_path(&[
            (0, 400., 220.),
            (6, 430., 540.),
            (16, 440., 600.),
            (24, 470., 630.),
            (32, 490., 680.),
            (42, 550., 770.),
        ]);
        assert!(classify_ground_contact(&jump, &impact, &court(), 1000, 1000, 250).is_none());
    }

    #[test]
    fn weak_boundary_rebound_slows_before_loss_even_with_short_fit() {
        for (x, duration, anchors) in [(105., 14, 3), (930., 23, 4)] {
            let (points, mut impact) = impact_from_path(&[
                (0, x, 350.),
                (16, x, 450.),
                (22, x + 24., 420.),
                (16 + duration - 3, x + 48., 405.),
                (16 + duration, x + 48., 405.),
            ]);
            impact.after_frames.truncate(anchors);
            let classify = |p: &[BallObservation]| {
                classify_ground_contact_with_context(
                    p,
                    p,
                    &impact,
                    &court(),
                    1000,
                    1000,
                    (16 + duration as u64, 76),
                )
            };
            assert_eq!(classify(&points).unwrap().frame, 16);
            assert!(classify(&points[..23]).is_none());
        }
    }

    #[test]
    fn weaker_second_bounce_supports_first_contact_but_relaunch_does_not() {
        for x in [130., 950.] {
            let (mut points, impact) = impact_from_path(&[
                (0, x, 280.),
                (16, x, 460.),
                (32, x, 390.),
                (46, x, 445.),
                (54, x, 428.),
                (60, x, 430.),
            ]);
            let classify = |p: &[BallObservation]| {
                classify_ground_contact(p, &impact, &court(), 1000, 1000, 75)
            };
            assert_eq!(classify(&points).unwrap().frame, 16);
            for p in &mut points[47..] {
                p.y = 445. - 15. * (p.frame - 46) as f64;
            }
            assert!(classify(&points).is_none());
        }
    }

    #[test]
    fn fast_lateral_redirect_and_stronger_return_from_edge_are_not_floor() {
        let (points, impact) = impact_from_path(&[
            (0, 120., 250.),
            (16, 100., 500.),
            (24, 290., 450.),
            (34, 485., 460.),
        ]);
        assert!(classify_ground_contact(&points, &impact, &court(), 1000, 1000, 34).is_none());
        let (mut points, impact) = impact_from_path(&[
            (0, 80., 180.),
            (16, 80., 500.),
            (22, 20., 446.),
            (50, 25., 510.),
            (62, 250., 260.),
        ]);
        points.retain(|p| p.frame <= 22 || p.frame >= 50);
        let classify = |p: &[BallObservation]| {
            classify_ground_contact_with_context(p, p, &impact, &court(), 1000, 1000, (22, 76))
        };
        assert!(classify(&points[..23]).is_some());
        assert!(classify(&points).is_none());
    }

    #[test]
    fn terminal_net_return_requires_tape_stall_and_measured_floor_rebound() {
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
        let (net, floor) = terminal_net_return_contacts(&points, &court, 0, 29).unwrap();
        assert_eq!(net.frame, 6);
        assert_eq!(floor.frame, 23);
        let mut crossing = points.clone();
        crossing[6] = Some([0.498, 0.23]);
        assert!(terminal_net_return_contacts(&crossing, &court, 0, 29).is_none());
        let mut smooth = points.clone();
        for (i, p) in smooth.iter_mut().enumerate().skip(7) {
            p.as_mut().unwrap()[0] = 0.48 + 0.003 * i as f64;
        }
        assert!(terminal_net_return_contacts(&smooth, &court, 0, 29).is_none());
        assert!(terminal_net_return_contacts(&points, &court, 0, 22).is_none());
    }

    #[test]
    fn terminal_mesh_stall_is_net_without_inventing_a_floor() {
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
        assert_eq!(
            terminal_net_contact_without_floor(&points, &court, 0, 35)
                .unwrap()
                .frame,
            16
        );
        assert!(terminal_net_return_contacts(&points, &court, 0, 35).is_none());
        assert!(terminal_net_contact_without_floor(&points, &court, 20, 35).is_none());
        points[16] = Some([0.528, 0.23]);
        assert!(terminal_net_contact_without_floor(&points, &court, 0, 35).is_none());
    }

    #[test]
    fn glancing_tape_impulse_detects_direction_change_without_horizontal_stall() {
        let court = CourtTransform::new([[0.10, 0.96], [0.35, 0.30], [0.65, 0.30], [0.90, 0.96]])
            .unwrap()
            .with_net(Some([[0.25, 0.25], [0.75, 0.25]]))
            .unwrap();
        let points = (0..9)
            .map(|i| {
                Some([
                    0.40 + 0.012 * i as f64,
                    [
                        0.300, 0.287, 0.273, 0.259, 0.249, 0.275, 0.274, 0.273, 0.271,
                    ][i],
                ])
            })
            .collect::<Vec<_>>();
        assert!(glancing_tape_impulse(&points, &court, 4));
        let mut smooth = points.clone();
        for (i, p) in smooth.iter_mut().enumerate() {
            p.as_mut().unwrap()[1] = 0.249 + 0.0025 * (i as f64 - 4.0).powi(2);
        }
        assert!(!glancing_tape_impulse(&smooth, &court, 4));
        let mut over = points.clone();
        for p in over.iter_mut().flatten() {
            p[1] -= 0.04;
        }
        assert!(!glancing_tape_impulse(&over, &court, 4));
        let mut missing = points.clone();
        missing[5] = None;
        assert!(!glancing_tape_impulse(&missing, &court, 4));
    }

    #[test]
    fn tape_glancing_impact_is_detected_before_surface_classification() {
        let court = CourtTransform::new([[-0.45, 0.99], [0.26, 0.35], [0.67, 0.35], [1.35, 0.97]])
            .unwrap()
            .with_net(Some([[0.03, 0.36], [0.87, 0.35]]))
            .unwrap();
        let coords = [
            (850., 1640.),
            (870., 1600.),
            (890., 1560.),
            (915., 1520.),
            (940., 1480.),
            (970., 1440.),
            (1010., 1400.),
            (1040., 1360.),
            (1070., 1450.),
            (1100., 1446.),
            (1128., 1443.),
            (1154., 1440.),
            (1178., 1438.),
            (1200., 1437.),
            (1220., 1437.),
            (1238., 1438.),
            (1254., 1440.),
            (1268., 1443.),
            (1280., 1447.),
        ];
        let observed = coords
            .iter()
            .enumerate()
            .map(|(frame, &(x, y))| BallObservation {
                frame: frame as i64,
                x,
                y,
            })
            .collect::<Vec<_>>();
        let breaks = super::super::trajectory_direction_breaks(
            &observed,
            super::super::DirectionBreakConfig::default(),
        );
        let impact = breaks
            .iter()
            .find(|e| e.frame.abs_diff(7) <= 1)
            .expect("short ascending impact");
        assert_eq!(impact.frame, 7);
        assert!(classify_net_tape_deflection(&observed, impact, &court, 2160, 3840).is_some());
        assert!(classify_net_deflection(&observed, impact, &court, 2160, 3840).is_some());
        let mut shifted = observed.clone();
        for p in &mut shifted {
            p.y -= 200.0;
        }
        let mut above = impact.clone();
        above.position[1] -= 200.0;
        assert!(classify_net_tape_deflection(&shifted, &above, &court, 2160, 3840).is_none());
        let smooth = (0..19)
            .map(|frame| {
                let t = frame as f64 - 7.0;
                BallObservation {
                    frame,
                    x: 1040.0 + 30.0 * t,
                    y: 1360.0 + 3.0 * t * t,
                }
            })
            .collect::<Vec<_>>();
        assert!(super::super::trajectory_direction_breaks(
            &smooth,
            super::super::DirectionBreakConfig::default()
        )
        .is_empty());
        assert!(classify_ground_contact_with_context(
            &observed,
            &observed,
            impact,
            &court,
            2160,
            3840,
            (18, 18)
        )
        .is_none());
    }
    #[test]
    fn net_deflection_requires_measured_motion_away_from_floor() {
        let court = CourtTransform::new([[0.05, 0.99], [0.33, 0.28], [0.62, 0.28], [0.92, 0.99]])
            .unwrap()
            .with_net(Some([[0.23, 0.27], [0.72, 0.27]]))
            .unwrap();
        let polygon = court.zones().unwrap().net_surface.unwrap();
        let x = polygon.iter().map(|p| p[0]).sum::<f64>() / 4.0;
        let y = polygon.iter().map(|p| p[1]).sum::<f64>() / 4.0;
        let mut impact = TrajectoryBreak {
            frame: 10,
            position: [x * 3840.0, y * 2160.0],
            motion: super::super::MotionEvidence {
                motion_frame: 10,
                speed_before: 20.0,
                speed_after: 9.0,
                angle: 88.0,
                residual: 20.0,
            },
            fit_error: 5.0,
            before_frames: vec![6, 7, 8, 9],
            after_frames: vec![11, 12, 13, 14],
            contact_observed: false,
        };
        let observed = [7, 9, 11, 13].map(|frame| BallObservation {
            frame,
            x: impact.position[0] + (frame - 10) as f64 * 8.0,
            y: impact.position[1] + (frame - 10) as f64 * 12.0,
        });
        assert_eq!(
            classify_net_deflection(&observed, &impact, &court, 3840, 2160)
                .unwrap()
                .frame,
            10
        );
        let upward_reversal = observed.map(|mut point| {
            if point.frame > impact.frame {
                point.y = 2.0 * impact.position[1] - point.y;
            }
            point
        });
        assert!(classify_net_deflection(&upward_reversal, &impact, &court, 3840, 2160).is_none());
        assert!(classify_net_deflection(&observed[..2], &impact, &court, 3840, 2160).is_none());
        impact.motion.angle = 12.0;
        assert!(classify_net_deflection(&observed, &impact, &court, 3840, 2160).is_none());
        impact.motion.angle = 88.0;
        impact.position = [
            (polygon[2][0] + polygon[3][0]) * 1920.0,
            (polygon[2][1] + polygon[3][1]) * 1080.0,
        ];
        assert!(classify_net_deflection(&observed, &impact, &court, 3840, 2160).is_none());
    }

    #[test]
    fn calibrated_terminal_loss_requires_measured_descent_to_floor() {
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 1.0 + 0.05 * x;
            [
                (0.5 + 0.03 * x + 0.04 * y) / depth,
                (0.5 - 0.01 * x - 0.09 * z) / depth,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        for (height, expected) in [(0.15, true), (1.3, false)] {
            let mut points = (0..=30)
                .map(|frame| {
                    let t = (frame - 30) as f64 / 30.0;
                    let [x, y] =
                        project([2.0 + 2.0 * t, 1.0 + t, height - 7.0 * t - 4.905 * t * t]);
                    BallObservation {
                        frame,
                        x: x * 1920.,
                        y: y * 1080.,
                    }
                })
                .collect::<Vec<_>>();
            points.push(BallObservation {
                frame: 51,
                x: 1200.,
                y: 450.,
            });
            let contacts = terminal_loss_ground_contacts(&points, &court, 1920, 1080, 51);
            assert_eq!(!contacts.is_empty(), expected, "{contacts:?}");
            if expected {
                assert!((28..=30).contains(&contacts[0].frame));
            }
        }
    }
    #[test]
    fn calibrated_distant_boundary_bounce_returns_and_settles_before_rally_end() {
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 1.0 + 0.06 * x - 0.055 * z;
            [
                (0.50 + 0.031 * x + 0.075 * y - 0.030 * z) / depth,
                (0.47 + 0.010 * x - 0.003 * y - 0.075 * z) / depth,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        let generate = |contact_height: f64| {
            (0..=87)
                .map(|frame| {
                    let t = (frame - 30) as f64 / 30.;
                    let x = if t < 0.0 {
                        9.8 + 4.0 * t
                    } else {
                        9.8 + 0.3 * t
                    };
                    let y = if t < 0.0 { -4.8 - t } else { -4.8 - 0.5 * t };
                    let z = if t < 0.0 {
                        contact_height - 6.5 * t - 4.905 * t * t
                    } else {
                        (contact_height + 6.0 * t - 4.905 * t * t).max(contact_height)
                    };
                    let [u, v] = project([x, y, z]);
                    BallObservation {
                        frame,
                        x: u * 2160.,
                        y: v * 3840.,
                    }
                })
                .collect::<Vec<_>>()
        };
        let points = generate(0.10);
        let mut continuing = generate(0.10);
        let last = *continuing.last().unwrap();
        continuing.extend((88..=110).map(|frame| BallObservation {
            frame,
            x: last.x,
            y: last.y,
        }));
        for p in &mut continuing[85..=90] {
            p.y += if p.frame % 2 == 0 {
                3840. * 0.008
            } else {
                -3840. * 0.008
            };
        }
        assert!(
            calibrated_boundary_rebound(&continuing, 30, &court, 2160, 3840, 100, 120).is_none()
        );
        let hit = points[30];
        let impact = TrajectoryBreak {
            frame: 30,
            position: [hit.x, hit.y],
            motion: MotionEvidence::default(),
            fit_error: 0.5,
            before_frames: vec![25, 26, 27, 28, 29],
            after_frames: vec![31, 32, 33, 34, 35],
            contact_observed: true,
        };
        let contact = classify_ground_contact_with_context(
            &points,
            &points,
            &impact,
            &court,
            2160,
            3840,
            (100, 120),
        );
        assert_eq!(contact.as_ref().map(|c| c.frame), Some(30), "{contact:?}");
        assert_eq!(contact.unwrap().landing, "out");
        let airborne = generate(1.6);
        let mut air_impact = impact.clone();
        air_impact.position = [airborne[30].x, airborne[30].y];
        assert!(classify_ground_contact_with_context(
            &airborne,
            &airborne,
            &air_impact,
            &court,
            2160,
            3840,
            (100, 120)
        )
        .is_none());
    }

    #[test]
    fn calibrated_far_floor_rebound_then_loss_can_precede_rally_padding() {
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 1.0 + 0.055 * x - 0.05 * z;
            [
                (0.48 + 0.027 * x + 0.043 * y - 0.025 * z) / depth,
                (0.46 - 0.002 * x - 0.09 * z) / depth,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        for (height, expected) in [(0.15, true), (1.3, false)] {
            let points = (0..=64)
                .map(|frame| {
                    let t = (frame - 30) as f64 / 30.;
                    let vz = if frame <= 30 { -7.5 } else { 5.5 };
                    let [x, y] = project([
                        5.0 + t * 0.5,
                        -2.0 + t * 0.3,
                        height + vz * t - 4.905 * t * t,
                    ]);
                    BallObservation {
                        frame,
                        x: x * 3840.,
                        y: y * 2160.,
                    }
                })
                .collect::<Vec<_>>();
            let peak = points[30];
            let impact = TrajectoryBreak {
                frame: 30,
                position: [peak.x, peak.y],
                motion: MotionEvidence::default(),
                fit_error: 0.5,
                before_frames: vec![25, 26, 27, 28, 29],
                after_frames: vec![31, 32, 33, 34, 35],
                contact_observed: true,
            };
            let contact = classify_ground_contact_with_context(
                &points,
                &points,
                &impact,
                &court,
                3840,
                2160,
                (64, 85),
            );
            if expected {
                assert!(classify_ground_contact_with_context(
                    &points,
                    &points,
                    &impact,
                    &court,
                    3840,
                    2160,
                    (85, 70),
                )
                .is_none());
            }
            assert_eq!(contact.is_some(), expected, "{contact:?}");
            if let Some(contact) = contact {
                assert_eq!(contact.frame, 30);
                assert_eq!(contact.landing, "far_half");
            }
        }
    }

    #[test]
    fn calibrated_distant_elastic_rebound_does_not_require_ball_to_disappear_or_settle() {
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 1.0 + 0.065 * x - 0.05 * z;
            [
                (0.50 + 0.032 * x + 0.075 * y - 0.035 * z) / depth,
                (0.47 + 0.010 * x - 0.003 * y - 0.075 * z) / depth,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        for (height, expected) in [(0.12, true), (1.30, false)] {
            let points = (0..=60)
                .map(|frame| {
                    let t = (frame - 30) as f64 / 30.0;
                    let [vx, vz] = if t <= 0.0 { [8.0, -7.6] } else { [1.0, 6.7] };
                    let [x, y] =
                        project([5.0 + vx * t, 3.8 + 0.2 * t, height + vz * t - 4.905 * t * t]);
                    BallObservation {
                        frame,
                        x: x * 2160.0,
                        y: y * 3840.0,
                    }
                })
                .collect::<Vec<_>>();
            let peak = points[30];
            let impact = TrajectoryBreak {
                frame: 30,
                position: [peak.x, peak.y],
                motion: MotionEvidence::default(),
                fit_error: 0.5,
                before_frames: vec![24, 25, 26, 27, 28, 29],
                after_frames: vec![31, 32, 33, 34, 35, 36],
                contact_observed: true,
            };
            let contact = classify_ground_contact_with_context(
                &points,
                &points,
                &impact,
                &court,
                2160,
                3840,
                (50, 60),
            );
            assert_eq!(contact.is_some(), expected, "height {height}: {contact:?}");
            if let Some(contact) = contact {
                assert_eq!(contact.frame, 30);
                assert_eq!(contact.landing, "far_half");
            }
        }
    }

    #[test]
    fn calibrated_airborne_reception_is_not_ground_contact() {
        let project = |[x, y, z]: [f64; 3]| {
            [
                (0.5 + 0.03 * x + 0.04 * y) / (1.0 + 0.05 * x),
                (0.5 - 0.01 * x - 0.09 * z) / (1.0 + 0.05 * x),
            ]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        let points = (0..=60)
            .map(|frame| {
                let t = (frame - 30) as f64 / 30.;
                let vz = if frame <= 30 { -8. } else { 4. };
                let [x, y] = project([-6. + t * 1.5, -3. + t * 0.5, 1.3 + vz * t - 4.905 * t * t]);
                BallObservation {
                    frame,
                    x: x * 1920.,
                    y: y * 1080.,
                }
            })
            .collect::<Vec<_>>();
        let peak = points[30];
        let impact = TrajectoryBreak {
            frame: 30,
            position: [peak.x, peak.y],
            motion: MotionEvidence::default(),
            fit_error: 0.5,
            before_frames: vec![25, 26, 27, 28],
            after_frames: vec![31, 32, 33, 34],
            contact_observed: true,
        };
        assert!(classify_ground_contact(&points, &impact, &court, 1920, 1080, 50).is_none());
    }

    #[test]
    fn rebound_on_each_calibrated_half_is_separate_from_player_touch() {
        let (mut points, mut impact) = samples(300.0, true);
        impact.position[1] = 103.0;
        assert_eq!(
            classify_ground_contact(&points, &impact, &court(), 1000, 200, 20)
                .unwrap()
                .landing,
            "near_half"
        );
        for p in &mut points {
            p.x = 700.0;
        }
        impact.position[0] = 700.0;
        assert_eq!(
            classify_ground_contact(&points, &impact, &court(), 1000, 200, 20)
                .unwrap()
                .landing,
            "far_half"
        );
    }

    #[test]
    fn early_boundary_rebound_and_out_settle_are_floor_candidates() {
        let (mut points, mut impact) = samples(100.0, true);
        impact.position[1] = 103.0;
        assert_eq!(
            classify_ground_contact(&points, &impact, &court(), 1000, 200, 250)
                .unwrap()
                .landing,
            "line_uncertain"
        );
        for p in &mut points {
            p.x = 50.0;
            if p.frame >= 5 {
                p.y = 103.0;
            }
        }
        impact.position[0] = 50.0;
        assert_eq!(
            classify_ground_contact(&points, &impact, &court(), 1000, 200, 250)
                .unwrap()
                .landing,
            "out"
        );
    }
    #[test]
    fn mid_rally_and_above_surface_impacts_are_not_sand() {
        let (points, mut impact) = samples(300.0, true);
        impact.position[1] = 103.0;
        assert!(classify_ground_contact(&points, &impact, &court(), 1000, 200, 99).is_none());
        impact.position[1] = 35.0;
        assert!(classify_ground_contact(&points, &impact, &court(), 1000, 200, 20).is_none());
    }

    #[test]
    fn early_rolling_candidate_followed_by_stronger_impulse_is_not_floor() {
        let points = (0..=60)
            .map(|frame| {
                let t = (frame - 15) as f64;
                let y = if t <= 0.0 {
                    500.0 + 25.0 * t
                } else if t <= 15.0 {
                    500.0 - 3.0 * t
                } else if t <= 27.0 {
                    455.0 + 6.0 * (t - 15.0)
                } else {
                    527.0 - 20.0 * (t - 27.0)
                };
                BallObservation { frame, x: 100.0, y }
            })
            .collect::<Vec<_>>();
        assert!(
            rolling_ground_contacts(&points[..31], &court(), 1000, 1000, 150)
                .iter()
                .any(|contact| contact.frame == 15)
        );
        assert!(rolling_ground_contacts(&points, &court(), 1000, 1000, 150)
            .iter()
            .all(|contact| contact.frame.abs_diff(15) > 2));
    }

    #[test]
    fn early_boundary_rebound_followed_by_stronger_impulse_is_not_floor() {
        let points = (0..=55)
            .map(|frame| {
                let t = (frame - 15) as f64;
                let (x, y) = if t <= 0.0 {
                    (100.0 + 4.0 * t, 500.0 + 12.0 * t)
                } else if t <= 20.0 {
                    (100.0 + 4.0 * t, 500.0 - 7.0 * t + 0.4 * t * t)
                } else {
                    let dt = t - 20.0;
                    (180.0 - 6.0 * dt, 520.0 - 24.0 * dt + 0.4 * dt * dt)
                };
                BallObservation { frame, x, y }
            })
            .collect::<Vec<_>>();
        let impact = TrajectoryBreak {
            frame: 15,
            position: [100.0, 500.0],
            motion: MotionEvidence::default(),
            fit_error: 0.5,
            before_frames: vec![11, 12, 13, 14],
            after_frames: vec![16, 17, 18, 19],
            contact_observed: true,
        };
        assert!(
            classify_ground_contact(&points[..30], &impact, &court(), 1000, 1000, 150).is_some()
        );
        assert!(classify_ground_contact(&points, &impact, &court(), 1000, 1000, 150).is_none());

        let mut damped = points.clone();
        for p in &mut damped[36..] {
            let t = (p.frame - 35) as f64;
            p.x = 180.0 + 2.0 * t;
            p.y = 520.0 - 4.0 * t + 0.4 * t * t;
        }
        assert!(classify_ground_contact(&damped, &impact, &court(), 1000, 1000, 150).is_some());

        let mut stopped = points.clone();
        for p in &mut stopped[28..=42] {
            p.x = 152.0;
            p.y = 476.6;
        }
        for p in &mut stopped[43..] {
            p.x = 152.0;
            p.y = 476.6 - 24.0 * (p.frame - 42) as f64;
        }
        assert!(classify_ground_contact(&stopped, &impact, &court(), 1000, 1000, 150).is_some());
    }

    #[test]
    fn energetic_reversal_is_not_a_sand_rebound_even_near_a_boundary() {
        let (mut points, mut impact) = samples(100.0, true);
        impact.position[1] = 103.0;
        for p in &mut points {
            if p.frame >= 5 {
                p.y = 103.0 - (p.frame - 4) as f64 * 14.0;
            }
        }
        assert!(classify_ground_contact(&points, &impact, &court(), 1000, 200, 250).is_none());
        for p in &mut points {
            if p.frame >= 5 {
                p.y = 103.0 - (p.frame - 4) as f64 * 6.0;
            }
        }
        assert!(classify_ground_contact(&points, &impact, &court(), 1000, 200, 250).is_some());
    }

    #[test]
    fn sand_can_settle_without_visible_upward_rebound() {
        let (mut points, mut impact) = samples(300.0, true);
        impact.position[1] = 103.0;
        for p in &mut points {
            if p.frame >= 5 {
                p.y = 103.0;
            }
        }
        assert!(classify_ground_contact(&points, &impact, &court(), 1000, 200, 20).is_some());
    }

    #[test]
    fn visible_horizontal_roll_is_not_required_to_rebound() {
        let mut points = (0..5)
            .map(|frame| BallObservation {
                frame,
                x: 300.0,
                y: 400.0 + frame as f64 * 12.0,
            })
            .collect::<Vec<_>>();
        points.extend((5..19).map(|frame| BallObservation {
            frame,
            x: 300.0 + (frame - 4) as f64 * 2.0,
            y: 448.0,
        }));
        let contacts = rolling_ground_contacts(&points, &court(), 1000, 1000, 30);
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].frame, 4);
        assert!(rolling_ground_contacts(&points, &court(), 1000, 1000, 200).is_empty());
        for p in &mut points[5..] {
            p.y -= (p.frame - 4) as f64 * 16.0;
        }
        assert!(rolling_ground_contacts(&points, &court(), 1000, 1000, 30).is_empty());
    }

    #[test]
    fn sand_settle_followed_by_visible_pickup_ends_at_landing() {
        let mut points = (0..5)
            .map(|frame| BallObservation {
                frame,
                x: 510.0,
                y: 520.0 + frame as f64 * 30.0,
            })
            .collect::<Vec<_>>();
        points.extend((5..=24).map(|frame| BallObservation {
            frame,
            x: 510.0 + (frame - 4) as f64 * 0.3,
            y: 640.0,
        }));
        points.extend((25..=40).map(|frame| BallObservation {
            frame,
            x: 516.0,
            y: 640.0 - (frame - 24) as f64 * 20.0,
        }));
        let contacts = terminal_ground_contacts(&points, &court(), 1000, 1000, 100);
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].frame, 4);
        for p in &mut points[5..] {
            p.y = 640.0 + (p.frame - 4) as f64 * 15.0;
        }
        assert!(terminal_ground_contacts(&points, &court(), 1000, 1000, 100).is_empty());
    }

    #[test]
    fn regression_0286_short_floor_rebound_then_loss() {
        let court =
            CourtTransform::new([[0.05, 0.99], [0.33, 0.28], [0.62, 0.28], [0.92, 0.99]]).unwrap();
        let mut points = (0..=15)
            .map(|frame| BallObservation {
                frame,
                x: (0.41 + 0.0022 * frame as f64) * 3840.0,
                y: (0.35 + 0.0072 * frame as f64) * 2160.0,
            })
            .collect::<Vec<_>>();
        let peak = points[15];
        for (frame, rise) in [(16, 0.004), (17, 0.020), (18, 0.0245), (19, 0.0245)] {
            points.push(BallObservation {
                frame,
                x: peak.x,
                y: peak.y - rise * 2160.0,
            });
        }
        points.push(BallObservation {
            frame: 100,
            x: 2000.0,
            y: 1200.0,
        });
        let hits = terminal_ground_contacts(&points, &court, 3840, 2160, 34);
        assert!(hits.iter().any(|c| c.frame == 15), "{hits:?}");
        let mut continuing = points.clone();
        continuing.last_mut().unwrap().frame = 20;
        assert!(terminal_ground_contacts(&continuing, &court, 3840, 2160, 34).is_empty());
    }

    #[test]
    fn short_terminal_rebound_between_measured_anchors_is_floor() {
        let court =
            CourtTransform::new([[0.06, 1.02], [0.34, 0.29], [0.60, 0.29], [0.89, 1.03]]).unwrap();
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
        let points = coords
            .iter()
            .map(|&(frame, x, y)| BallObservation {
                frame,
                x: x * 3840.,
                y: y * 2160.,
            })
            .collect::<Vec<_>>();
        let hits = terminal_ground_contacts(&points, &court, 3840, 2160, 35);
        assert!(hits.iter().any(|c| c.frame.abs_diff(15) <= 1), "{hits:?}");
        let mut continuing = points.clone();
        continuing.last_mut().unwrap().frame = 20;
        assert!(terminal_ground_contacts(&continuing, &court, 3840, 2160, 35).is_empty());
    }
    #[test]
    fn short_damped_tail_before_tracking_loss_ends_merged_rally() {
        let c = court();
        for tail in [
            vec![(5, 508.0, 644.0), (7, 505.0, 644.0)],
            vec![
                (8, 491.0, 627.0),
                (9, 490.0, 625.0),
                (10, 489.0, 625.0),
                (11, 487.0, 626.0),
                (12, 484.0, 625.0),
                (13, 483.0, 627.0),
                (14, 478.0, 631.0),
                (15, 476.0, 632.0),
            ],
        ] {
            let mut points = (0..5)
                .map(|frame| BallObservation {
                    frame,
                    x: 510.0,
                    y: 520.0 + frame as f64 * 30.0,
                })
                .collect::<Vec<_>>();
            points.extend(
                tail.into_iter()
                    .map(|(frame, x, y)| BallObservation { frame, x, y }),
            );
            points.push(BallObservation {
                frame: 70,
                x: 400.0,
                y: 300.0,
            });
            let contacts = terminal_ground_contacts(&points, &c, 1000, 1000, 100);
            assert_eq!(contacts.len(), 1);
            assert_eq!(contacts[0].frame, 4);
            for p in &mut points[5..] {
                p.y = 640.0 - (p.frame - 4) as f64 * 22.0;
            }
            assert!(terminal_ground_contacts(&points, &c, 1000, 1000, 100).is_empty());
        }
    }

    #[test]
    fn non_rebound_motion_and_uncalibrated_court_are_not_ground_contacts() {
        let (points, impact) = samples(300.0, false);
        assert!(classify_ground_contact(&points, &impact, &court(), 1000, 200, 20).is_none());
        let (points, impact) = samples(300.0, true);
        assert!(classify_ground_contact(&points, &impact, &court(), 0, 200, 20).is_none());
    }

    fn distant_sand_samples() -> (Vec<BallObservation>, TrajectoryBreak, CourtTransform) {
        let court =
            CourtTransform::new([[0.1, 0.9], [0.35, 0.28], [0.6, 0.28], [0.9, 0.9]]).unwrap();
        let points = (2..=64)
            .filter(|&frame| frame != 21)
            .map(|frame| {
                let y = match frame {
                    2..=14 => 0.14 + (frame - 2) as f64 * 0.012,
                    15..=20 => 0.284 + (frame - 14) as f64 * 0.0015,
                    22..=35 => 0.278 - (frame - 22) as f64 * 0.0045,
                    36..=56 => 0.2195 + (frame - 35) as f64 * 0.0034,
                    _ => 0.279,
                };
                BallObservation {
                    frame,
                    x: (0.69 - (frame - 20).max(0) as f64 * 0.0005) * 1000.0,
                    y: y * 1000.0,
                }
            })
            .collect();
        let impact = TrajectoryBreak {
            frame: 20,
            position: [690.0, 293.0],
            motion: MotionEvidence::default(),
            fit_error: 0.5,
            before_frames: vec![16, 17, 18, 19],
            after_frames: vec![22, 23, 24, 25],
            contact_observed: true,
        };
        (points, impact, court)
    }

    #[test]
    fn distant_out_sand_short_rebound_and_return_ends_rally() {
        let (points, impact, court) = distant_sand_samples();
        let contact = classify_ground_contact(&points, &impact, &court, 1000, 1000, 200).unwrap();
        assert_eq!(contact.frame, 20);
        assert_eq!(contact.landing, "out");
    }

    #[test]
    fn distant_out_damped_rebound_returns_toward_sand_without_settling() {
        let (mut points, impact, court) = distant_sand_samples();
        points.retain(|p| p.frame <= 54);
        for p in &mut points {
            if p.frame > 35 {
                p.y = 219.5 + (p.frame - 35) as f64 * 2.8;
            }
        }
        points.push(BallObservation {
            frame: 64,
            x: 800.0,
            y: 400.0,
        });
        let contact = classify_ground_contact(&points, &impact, &court, 1000, 1000, 200)
            .expect("damped out rebound with incomplete return");
        assert_eq!(contact.frame, 20);
        assert_eq!(contact.landing, "out");
        for p in &mut points {
            if p.frame > 35 {
                p.y = 219.5 + (p.frame - 35) as f64 * 0.8;
            }
        }
        assert!(classify_ground_contact(&points, &impact, &court, 1000, 1000, 200).is_none());
    }

    #[test]
    fn out_sand_damped_rebound_below_far_edge_ends_rally() {
        let (mut points, mut impact, court) = distant_sand_samples();
        for p in &mut points {
            p.x += 45.0;
            p.y += 80.0;
        }
        impact.position[0] += 45.0;
        impact.position[1] += 80.0;
        let contact = classify_ground_contact(&points, &impact, &court, 1000, 1000, 200)
            .expect("damped out rebound below the far edge");
        assert_eq!(contact.landing, "out");
    }

    #[test]
    fn distant_out_without_damped_return_is_not_floor() {
        let (mut points, impact, court) = distant_sand_samples();
        for p in &mut points {
            if p.frame > 35 {
                p.y = 219.5 - (p.frame - 35) as f64 * 3.0;
            }
        }
        assert!(classify_ground_contact(&points, &impact, &court, 1000, 1000, 200).is_none());
    }
    #[test]
    fn distant_short_damped_out_rebound_before_loss() {
        let court =
            CourtTransform::new([[0.1, 0.9], [0.35, 0.28], [0.6, 0.28], [0.9, 0.9]]).unwrap();
        let points = (2..=34)
            .map(|frame| {
                let t = (frame - 20) as f64;
                let y = if t <= 0.0 {
                    0.255 + 0.005 * t
                } else if t <= 9.0 {
                    0.255 - 0.0016 * t
                } else {
                    0.2406 + 0.0015 * (t - 9.0)
                };
                BallObservation {
                    frame,
                    x: (0.53 - t.max(0.0) * 0.0007) * 3840.0,
                    y: y * 2160.0,
                }
            })
            .collect::<Vec<_>>();
        let impact = TrajectoryBreak {
            frame: 20,
            position: [0.53 * 3840.0, 0.255 * 2160.0],
            motion: MotionEvidence::default(),
            fit_error: 0.5,
            before_frames: vec![16, 17, 18, 19],
            after_frames: vec![21, 22, 23, 24],
            contact_observed: true,
        };
        let hit = classify_ground_contact(&points, &impact, &court, 3840, 2160, 200)
            .expect("short damped rebound behind the far baseline");
        assert_eq!(hit.frame, 20);
        assert_eq!(hit.landing, "out");
        let mut continuing = points.clone();
        continuing.extend((35..=55).map(|frame| BallObservation {
            frame,
            x: 0.52 * 3840.0,
            y: (0.25 - (frame - 35) as f64 * 0.008) * 2160.0,
        }));
        assert!(classify_ground_contact(&continuing, &impact, &court, 3840, 2160, 200).is_none());
    }

    #[test]
    fn descending_ball_transitions_to_perspective_roll_before_tracking_loss() {
        let court = CourtTransform::new([[-0.45, 0.99], [0.26, 0.35], [0.67, 0.35], [1.35, 0.97]])
            .unwrap()
            .with_net(Some([[0.03, 0.36], [0.87, 0.35]]))
            .unwrap();
        let points = (0..=43)
            .map(|frame| {
                let t = (frame - 12) as f64;
                let (x, y) = if t <= 0.0 {
                    (0.50 + 0.0015 * t, 0.465 + 0.011 * t)
                } else {
                    (0.50 - 0.008 * t + 0.00006 * t * t, 0.465 + 0.0045 * t)
                };
                BallObservation {
                    frame,
                    x: x * 2160.0,
                    y: y * 3840.0,
                }
            })
            .collect::<Vec<_>>();
        let hits = rolling_ground_contacts(&points, &court, 2160, 3840, 60);
        assert!(hits.iter().any(|c| c.frame.abs_diff(12) <= 2), "{hits:?}");
    }

    #[test]
    fn distant_out_low_arc_loses_speed_and_returns_to_sand() {
        let court =
            CourtTransform::new([[-0.48, 0.99], [0.26, 0.35], [0.67, 0.35], [1.35, 0.97]]).unwrap();
        let points = (0..=58)
            .map(|frame| {
                let t = (frame - 18) as f64;
                let y = if t <= 0.0 {
                    0.30 + 0.06 * (1.0 + t / 18.0).powi(2)
                } else {
                    0.307 + 0.053 * (1.0 - t / 20.0).powi(2)
                };
                BallObservation {
                    frame,
                    x: (0.775 + 0.0002 * t) * 2160.0,
                    y: y * 3840.0,
                }
            })
            .collect::<Vec<_>>();
        let mut impact = TrajectoryBreak {
            frame: 18,
            position: [0.775 * 2160.0, 0.36 * 3840.0],
            motion: MotionEvidence {
                motion_frame: 18,
                speed_before: 22.0,
                speed_after: 18.0,
                angle: 177.0,
                residual: 40.0,
            },
            fit_error: 0.5,
            before_frames: vec![14, 15, 16, 17],
            after_frames: vec![19, 20, 21, 22],
            contact_observed: true,
        };
        let classify = |points: &[BallObservation], impact: &TrajectoryBreak| {
            classify_ground_contact(points, impact, &court, 2160, 3840, 70)
        };
        let contact = classify(&points, &impact).expect("damped low-arc out rebound");
        assert_eq!(contact.frame, 18);
        assert_eq!(contact.landing, "out");

        impact.motion.speed_after = 26.0;
        assert!(classify(&points, &impact).is_none());
        impact.motion.speed_after = 18.0;
        let mut continuing = points.clone();
        let apex_y = continuing[38].y;
        for p in &mut continuing[39..] {
            p.y = apex_y - (p.frame - 38) as f64 * 8.0;
        }
        assert!(classify(&continuing, &impact).is_none());
    }
}
