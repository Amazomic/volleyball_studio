//! Bounded VBallNet-only reconstruction of invisible portions of a flight.
//! Every inferred point is marked synthetic; it supports motion hypotheses, not observed contacts.

/// Maximum interior dropout (0.9 s at 30 fps); never invent an unanchored tail.
pub const MAX_MISSING_BALL_FRAMES: usize = 27;
const MAX_DISPLACEMENT_PER_FRAME: f64 = 0.12;
const MAX_ENDPOINT_VELOCITY_MISMATCH: f64 = 0.018;
const MAX_HORIZONTAL_ACCEL: f64 = 0.006;
const MAX_VERTICAL_ACCEL: f64 = 0.010;

/// Fit one continuous flight between real observations. The left/right
/// velocity estimates use only other *real* VBallNet observations.
/// Two-sided velocity agreement, nonnegative downward gravity and an entirely
/// in-frame curve are required when enough evidence exists. Missing endpoint
/// velocities fall back to a straight chord, never to unsupported model boxes or extrapolation
/// beyond the last real observation.
#[derive(Clone, Debug, Default)]
pub struct BallMotionReconstruction {
    pub observations: Vec<crate::motion::BallObservation>,
    pub rejected_frames: Vec<i64>,
    pub interpolated_frames: Vec<i64>,
}

pub fn reconstruct_short_ball_motion(
    observations: &[crate::motion::BallObservation],
    width: u32,
    height: u32,
    max_join_error_px: f64,
) -> Result<BallMotionReconstruction, &'static str> {
    if width < 64
        || height < 64
        || !max_join_error_px.is_finite()
        || max_join_error_px < 1.0
        || observations.windows(2).any(|w| w[1].frame <= w[0].frame)
        || observations.iter().any(|p| {
            p.frame < 0
                || !p.x.is_finite()
                || !p.y.is_finite()
                || p.x < 0.0
                || p.x > f64::from(width)
                || p.y < 0.0
                || p.y > f64::from(height)
        })
    {
        return Err("Invalid observed ball motion coordinates");
    }
    if observations.is_empty() {
        return Ok(BallMotionReconstruction::default());
    }
    let first = observations[0].frame;
    let last = observations[observations.len() - 1].frame;
    let size = usize::try_from(last - first + 1).map_err(|_| "Ball motion span overflow")?;
    if size > 1200 {
        return Err("Ball motion reconstruction exceeds bounded scan window");
    }
    let mut retained = Vec::with_capacity(observations.len());
    let mut rejected_frames = Vec::new();
    for (index, &point) in observations.iter().enumerate() {
        if index > 0 && index + 1 < observations.len() {
            let previous = observations[index - 1];
            let next = observations[index + 1];
            let span = next.frame - previous.frame;
            if span <= 4 {
                let fraction = (point.frame - previous.frame) as f64 / span as f64;
                let x = previous.x + fraction * (next.x - previous.x);
                let y = previous.y + fraction * (next.y - previous.y);
                let deviation = (point.x - x).hypot(point.y - y);
                let chord = (next.x - previous.x).hypot(next.y - previous.y);
                if deviation > (4.0 * max_join_error_px).max(3.0 * chord) {
                    rejected_frames.push(point.frame);
                    continue;
                }
            }
        }
        retained.push(point);
    }
    let mut points = vec![None; size];
    for point in retained {
        let index = (point.frame - first) as usize;
        points[index] = Some([point.x / f64::from(width), point.y / f64::from(height)]);
    }
    let synthetic = interpolate_short_gaps_bounded(&mut points, 2);
    let mut interpolated_frames = Vec::new();
    let observations = points
        .into_iter()
        .enumerate()
        .filter_map(|(index, point)| {
            let point = point?;
            if synthetic[index] {
                interpolated_frames.push(first + index as i64);
            }
            Some(crate::motion::BallObservation {
                frame: first + index as i64,
                x: point[0] * f64::from(width),
                y: point[1] * f64::from(height),
            })
        })
        .collect();
    Ok(BallMotionReconstruction {
        observations,
        rejected_frames,
        interpolated_frames,
    })
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(from = "BallStabilizerSettingsInput")]
pub struct BallStabilizerSettings {
    pub max_gap_frames: usize,
    pub max_step_fraction: f64,
}

#[derive(serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct BallStabilizerSettingsInput {
    #[serde(rename = "min_confidence")]
    _legacy_min_confidence: Option<f32>,
    max_gap_frames: usize,
    max_step_fraction: f64,
}

impl Default for BallStabilizerSettingsInput {
    fn default() -> Self {
        let settings = BallStabilizerSettings::default();
        Self {
            _legacy_min_confidence: None,
            max_gap_frames: settings.max_gap_frames,
            max_step_fraction: settings.max_step_fraction,
        }
    }
}

impl From<BallStabilizerSettingsInput> for BallStabilizerSettings {
    fn from(value: BallStabilizerSettingsInput) -> Self {
        Self {
            max_gap_frames: value.max_gap_frames,
            max_step_fraction: value.max_step_fraction,
        }
    }
}

impl Default for BallStabilizerSettings {
    fn default() -> Self {
        Self {
            max_gap_frames: 10,
            max_step_fraction: 0.12,
        }
    }
}

impl BallStabilizerSettings {
    pub fn validate(self) -> Result<(), &'static str> {
        if !(1..=MAX_MISSING_BALL_FRAMES).contains(&self.max_gap_frames)
            || !self.max_step_fraction.is_finite()
            || !(0.01..=0.25).contains(&self.max_step_fraction)
        {
            return Err("Invalid Ball Stabilizer settings");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ScoredBallSample {
    pub frame: usize,
    pub point: [f64; 2],
    pub confidence: f32,
}

#[derive(Clone, Debug)]
pub struct StabilizedBallMotion {
    pub points: Vec<Option<[f64; 2]>>,
    pub interpolated: Vec<bool>,
    pub rejected_frames: Vec<usize>,
    pub flight_refined_frames: Vec<usize>,
    pub confidence_frames: usize,
    pub observed_frames: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct RallyContinuityStats {
    pub frames: usize,
    pub observed_frames: usize,
    pub interpolated_frames: usize,
    pub missing_frames: usize,
    pub edge_missing_frames: usize,
    pub internal_gap_count: usize,
    pub short_internal_gap_count: usize,
    pub short_internal_missing_frames: usize,
}

impl StabilizedBallMotion {
    pub fn observed_count(&self) -> usize {
        self.points
            .iter()
            .zip(&self.interpolated)
            .filter(|(point, inferred)| point.is_some() && !**inferred)
            .count()
    }

    pub fn primary_replay(
        mut self,
        frames: usize,
        version: &str,
        verified_detections: impl FnOnce() -> Result<Vec<bool>, String>,
    ) -> Result<Self, String> {
        let mismatch = "Canonical Ball Stabilizer observed count mismatch";
        let observed = self.observed_count();
        if observed != self.observed_frames {
            if version != "ball_stabilizer_v37"
                || observed > self.observed_frames
                || self.observed_frames + self.rejected_frames.len() != self.confidence_frames
            {
                return Err(mismatch.into());
            }
            let detected = verified_detections()?;
            if detected.len() != self.points.len()
                || detected.iter().filter(|&&v| v).count() != self.confidence_frames
            {
                return Err(mismatch.into());
            }
            let mut rejected = Vec::new();
            for (i, present) in detected.into_iter().enumerate() {
                let accepted = self.points[i].is_some() && !self.interpolated[i];
                let flagged = self.rejected_frames.binary_search(&i).is_ok();
                if (accepted && flagged)
                    || (!present && (accepted || flagged))
                    || (present && !accepted && !flagged && !self.interpolated[i])
                {
                    return Err(mismatch.into());
                }
                if present && !accepted {
                    rejected.push(i);
                }
            }
            self.rejected_frames = rejected;
        }
        self.points.truncate(frames);
        self.interpolated.truncate(frames);
        self.rejected_frames.retain(|&frame| frame < frames);
        self.observed_frames = self.observed_count();
        self.confidence_frames = self.observed_frames + self.rejected_frames.len();
        Ok(self)
    }

    fn complete_segment_gaps(
        &mut self,
        intervals: &[(u64, u64)],
        settings: BallStabilizerSettings,
    ) -> Result<usize, &'static str> {
        self.rally_continuity(intervals, settings)?;
        let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
        let mut completed = 0;
        for &(start, end) in intervals {
            let start = start as usize;
            let end = end as usize;
            let mut left_observed = None;
            for right in start..=end {
                if self.points[right].is_none() || self.interpolated[right] {
                    continue;
                }
                let left = left_observed.replace(right);
                let Some(left) = left else { continue };
                let missing = right - left - 1;
                if missing == 0 {
                    continue;
                }
                let previous = (start.max(left.saturating_sub(3))..left)
                    .find(|&i| self.points[i].is_some() && !self.interpolated[i]);
                let following = (right + 1..=end.min(right + 3))
                    .rev()
                    .find(|&i| self.points[i].is_some() && !self.interpolated[i]);
                let refined = self
                    .flight_refined_frames
                    .partition_point(|&frame| frame <= left);
                let has_refined = self
                    .flight_refined_frames
                    .get(refined)
                    .is_some_and(|&frame| frame < right);
                let single_flight = (!has_refined)
                    .then_some(previous.zip(following))
                    .flatten()
                    .and_then(|(p, q)| {
                        let a = self.points[left]?;
                        let b = self.points[right]?;
                        let before = self.points[p]?;
                        let after = self.points[q]?;
                        let duration = (right - left) as f64;
                        let dt_in = (left - p) as f64;
                        let dt_out = (q - right) as f64;
                        let incoming = [(a[0] - before[0]) / dt_in, (a[1] - before[1]) / dt_in];
                        let outgoing = [(after[0] - b[0]) / dt_out, (after[1] - b[1]) / dt_out];
                        let chord = [(b[0] - a[0]) / duration, (b[1] - a[1]) / duration];
                        let separation = duration + (dt_in + dt_out) * 0.5;
                        let acceleration = [
                            (outgoing[0] - incoming[0]) / separation,
                            (outgoing[1] - incoming[1]) / separation,
                        ];
                        let speed = |v: [f64; 2]| v[0].hypot(v[1]);
                        let tolerance = (speed(chord) * 0.2).max(0.003);
                        if !valid_point(a)
                            || !valid_point(b)
                            || acceleration[0].abs() > MAX_HORIZONTAL_ACCEL
                            || !(-0.0015..=MAX_VERTICAL_ACCEL).contains(&acceleration[1])
                            || speed(incoming) > max_step
                            || speed(outgoing) > max_step
                            || speed([
                                incoming[0] - chord[0] + acceleration[0] * (duration + dt_in) * 0.5,
                                incoming[1] - chord[1] + acceleration[1] * (duration + dt_in) * 0.5,
                            ]) > tolerance
                            || speed([
                                outgoing[0]
                                    - chord[0]
                                    - acceleration[0] * (duration + dt_out) * 0.5,
                                outgoing[1]
                                    - chord[1]
                                    - acceleration[1] * (duration + dt_out) * 0.5,
                            ]) > tolerance
                        {
                            return None;
                        }
                        let mut prior = a;
                        let mut curve = Vec::with_capacity(missing);
                        for offset in 1..=right - left {
                            let t = offset as f64;
                            let point = [
                                a[0] + chord[0] * t + 0.5 * acceleration[0] * t * (t - duration),
                                a[1] + chord[1] * t + 0.5 * acceleration[1] * t * (t - duration),
                            ];
                            if !valid_point(point)
                                || speed([point[0] - prior[0], point[1] - prior[1]]) > max_step
                            {
                                return None;
                            }
                            if offset < right - left {
                                curve.push(point);
                            }
                            prior = point;
                        }
                        Some(curve)
                    });
                if let Some(curve) = single_flight {
                    for (offset, point) in curve.into_iter().enumerate() {
                        let i = left + 1 + offset;
                        if self.points[i]
                            .is_none_or(|old| (old[0] - point[0]).hypot(old[1] - point[1]) > 1e-9)
                        {
                            completed += 1;
                            self.points[i] = Some(point);
                            self.interpolated[i] = true;
                        }
                    }
                    continue;
                }
                let mut anchor = left;
                for next in left + 1..=right {
                    let Some(b) = self.points[next] else { continue };
                    let a = self.points[anchor].expect("Ball anchor must exist");
                    let span = next - anchor;
                    if span > 1 && valid_point(a) && valid_point(b) {
                        let duration = span as f64;
                        let delta = [b[0] - a[0], b[1] - a[1]];
                        let chord = [delta[0] / duration, delta[1] / duration];
                        let previous = (start.max(anchor.saturating_sub(3))..anchor)
                            .find(|&i| self.points[i].is_some() && !self.interpolated[i]);
                        let following = (next + 1..=end.min(next + 3))
                            .rev()
                            .find(|&i| self.points[i].is_some() && !self.interpolated[i]);
                        let fit = previous.zip(following).and_then(|(p, q)| {
                            let p0 = self.points[p]?;
                            let p1 = self.points[q]?;
                            let incoming = [
                                (a[0] - p0[0]) / (anchor - p) as f64,
                                (a[1] - p0[1]) / (anchor - p) as f64,
                            ];
                            let outgoing = [
                                (p1[0] - b[0]) / (q - next) as f64,
                                (p1[1] - b[1]) / (q - next) as f64,
                            ];
                            let acc = [
                                2.0 * (chord[0] - incoming[0]) / duration,
                                2.0 * (chord[1] - incoming[1]) / duration,
                            ];
                            (acc[0].abs() <= MAX_HORIZONTAL_ACCEL
                                && (-0.0015..=MAX_VERTICAL_ACCEL).contains(&acc[1])
                                && (outgoing[0] - incoming[0] - acc[0] * duration)
                                    .hypot(outgoing[1] - incoming[1] - acc[1] * duration)
                                    <= MAX_ENDPOINT_VELOCITY_MISMATCH
                                && incoming[0].hypot(incoming[1]) <= max_step
                                && outgoing[0].hypot(outgoing[1]) <= max_step)
                                .then_some((incoming, acc))
                        });
                        let curve = fit
                            .map(|(velocity, acc)| {
                                (1..span)
                                    .map(|offset| {
                                        let t = offset as f64;
                                        [
                                            a[0] + velocity[0] * t + 0.5 * acc[0] * t * t,
                                            a[1] + velocity[1] * t + 0.5 * acc[1] * t * t,
                                        ]
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .filter(|path| {
                                let step_ok = |a: [f64; 2], b: [f64; 2]| {
                                    (a[0] - b[0]).hypot(a[1] - b[1]) <= max_step
                                };
                                path.iter().copied().all(valid_point)
                                    && step_ok(a, path[0])
                                    && step_ok(*path.last().unwrap(), b)
                                    && path.windows(2).all(|p| step_ok(p[0], p[1]))
                            });
                        for i in anchor + 1..next {
                            let offset = i - anchor;
                            let t = offset as f64;
                            self.points[i] = Some(
                                curve
                                    .as_ref()
                                    .map_or([a[0] + chord[0] * t, a[1] + chord[1] * t], |path| {
                                        path[offset - 1]
                                    }),
                            );
                            self.interpolated[i] = true;
                            completed += 1;
                        }
                    }
                    anchor = next;
                }
            }
        }
        Ok(completed)
    }

    pub fn rally_continuity(
        &self,
        intervals: &[(u64, u64)],
        settings: BallStabilizerSettings,
    ) -> Result<RallyContinuityStats, &'static str> {
        settings.validate()?;
        if self.points.len() != self.interpolated.len()
            || intervals.windows(2).any(|w| w[0].1 >= w[1].0)
        {
            return Err("Invalid rally continuity scope");
        }
        let mut stats = RallyContinuityStats::default();
        for &(start, end) in intervals {
            let start = usize::try_from(start).map_err(|_| "Invalid rally continuity start")?;
            let end = usize::try_from(end).map_err(|_| "Invalid rally continuity end")?;
            let range = self
                .points
                .get(start..=end)
                .ok_or("Invalid rally continuity range")?;
            if range.is_empty() {
                return Err("Empty rally continuity range");
            }
            stats.frames += range.len();
            let mut cursor = 0;
            while cursor < range.len() {
                if range[cursor].is_some() {
                    if self.interpolated[start + cursor] {
                        stats.interpolated_frames += 1;
                    } else {
                        stats.observed_frames += 1;
                    }
                    cursor += 1;
                    continue;
                }
                let first = cursor;
                while cursor < range.len() && range[cursor].is_none() {
                    cursor += 1;
                }
                let missing = cursor - first;
                stats.missing_frames += missing;
                if first == 0 || cursor == range.len() {
                    stats.edge_missing_frames += missing;
                } else {
                    stats.internal_gap_count += 1;
                    if missing <= settings.max_gap_frames {
                        stats.short_internal_gap_count += 1;
                        stats.short_internal_missing_frames += missing;
                    }
                }
            }
        }
        Ok(stats)
    }
}

pub const BALL_STABILIZER_ALGORITHM_VERSION: &str = "ball_stabilizer_v45";

fn two_sided_gap_join(
    points: &[Option<[f64; 2]>],
    left: usize,
    right: usize,
    max_step: f64,
) -> Option<(usize, [f64; 2])> {
    if left < 4 || right <= left + 1 || right + 4 >= points.len() {
        return None;
    }
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let project = |p: [f64; 2], v: [f64; 2], t: f64| [p[0] + v[0] * t, p[1] + v[1] * t];
    let velocity = |a: [f64; 2], b: [f64; 2]| [(b[0] - a[0]) / 4.0, (b[1] - a[1]) / 4.0];
    let (Some(first), Some(begin), Some(end), Some(last)) = (
        points[left - 4],
        points[left],
        points[right],
        points[right + 4],
    ) else {
        return None;
    };
    let incoming = velocity(first, begin);
    let outgoing = velocity(end, last);
    let span = (right - left) as f64;
    if [incoming, outgoing]
        .iter()
        .any(|v| !(0.004..=max_step).contains(&v[0].hypot(v[1])))
        || distance(begin, end) > max_step * span
        || !points[left - 4..=left].iter().enumerate().all(|(i, p)| {
            p.is_some_and(|p| distance(p, project(first, incoming, i as f64)) <= 0.020)
        })
        || !points[right..=right + 4]
            .iter()
            .enumerate()
            .all(|(i, p)| p.is_some_and(|p| distance(p, project(end, outgoing, i as f64)) <= 0.015))
    {
        return None;
    }
    (1..right - left)
        .filter_map(|offset| {
            let t = offset as f64;
            let a = project(begin, incoming, t);
            let b = project(end, outgoing, t - span);
            let error = distance(a, b);
            let joint = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
            (error <= 0.035
                && valid_point(joint)
                && distance(joint, end) <= max_step * (span - t)
                && distance(joint, begin) <= max_step * t)
                .then_some((error, left + offset, joint))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, frame, point)| (frame, point))
}

fn supported_slow_return(
    points: &[Option<[f64; 2]>],
    left: usize,
    right: usize,
    max_step: f64,
    exclusion_radius: f64,
) -> bool {
    if left < 4 || right - left > 4 || right + 4 >= points.len() {
        return false;
    }
    let (Some(first), Some(begin), Some(end)) = (points[left - 4], points[left], points[right])
    else {
        return false;
    };
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let step = max_step.min(0.035);
    let linked =
        |pair: &[Option<[f64; 2]>]| matches!(pair, [Some(a), Some(b)] if distance(*a,*b) <= step);
    if distance(begin, end) > step
        || distance(first, begin) < 0.02
        || !points[left - 4..=left].windows(2).all(linked)
        || !points[left + 1..right]
            .iter()
            .all(|p| p.is_some_and(|p| distance(p, begin) > max_step))
        || !points[right..=right + 4]
            .iter()
            .all(|p| p.is_some_and(|p| distance(p, end) <= 0.015))
    {
        return false;
    }
    points[right..(right + 36).min(points.len())]
        .windows(2)
        .take_while(|pair| linked(pair))
        .skip(4)
        .any(|pair| pair[1].is_some_and(|p| distance(p, begin) > exclusion_radius))
}

fn reject_preexisting_remote_ball(
    points: &[Option<[f64; 2]>],
    max_step_fraction: f64,
    max_gap_frames: usize,
) -> Vec<usize> {
    const HISTORY_FRAMES: usize = 600;
    const HISTORY_RADIUS: f64 = 0.045;
    const EXCLUSION_RADIUS: f64 = 0.065;
    const EXCLUSION_TIMEOUT: usize = 90;

    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let mut latest: Option<(usize, [f64; 2])> = None;
    let mut foreign: Option<(usize, [f64; 2])> = None;
    let mut rejected = Vec::new();
    let mut resume_at = 0;
    for (frame, &candidate) in points.iter().enumerate() {
        let Some(point) = candidate else { continue };
        if frame < resume_at {
            rejected.push(frame);
            continue;
        }
        foreign = foreign.filter(|(last_seen, _)| frame - last_seen <= EXCLUSION_TIMEOUT);
        if let Some((_, center)) = foreign {
            if distance(point, center) <= EXCLUSION_RADIUS {
                let continuous_return = latest.is_some_and(|(last_frame, last_point)| {
                    let dt = frame - last_frame;
                    dt <= 3
                        && distance(last_point, center) <= EXCLUSION_RADIUS + 0.025
                        && distance(point, last_point) <= max_step_fraction * dt as f64
                });
                if !continuous_return {
                    rejected.push(frame);
                    foreign = Some((frame, center));
                    continue;
                }
                foreign = None;
            }
        }
        let impossible_switch = latest.is_some_and(|(last_frame, last_point)| {
            let dt = frame - last_frame;
            dt <= 4
                && distance(point, last_point) > max_step_fraction * dt as f64
                && (last_frame.saturating_sub(4)..last_frame)
                    .filter(|&prior_frame| {
                        points[prior_frame].is_some_and(|prior| {
                            distance(prior, last_point)
                                <= max_step_fraction * (last_frame - prior_frame) as f64
                        }) && rejected
                            .last()
                            .is_none_or(|&rejected_frame| rejected_frame < prior_frame)
                    })
                    .take(2)
                    .count()
                    == 2
        });
        if impossible_switch {
            let (left, begin_point) = latest.unwrap();
            if let Some(right) = (frame + 1
                ..=(left + max_gap_frames + 1).min(points.len().saturating_sub(5)))
                .find(|&right| {
                    let Some(end) = points[right] else {
                        return false;
                    };
                    if supported_slow_return(
                        points,
                        left,
                        right,
                        max_step_fraction,
                        EXCLUSION_RADIUS,
                    ) {
                        return true;
                    }
                    let Some((at, joint)) =
                        two_sided_gap_join(points, left, right, max_step_fraction)
                    else {
                        return false;
                    };
                    points[left + 1..right].iter().enumerate().all(|(i, p)| {
                        let frame = left + i + 1;
                        let (start, stop, t) = if frame <= at {
                            (
                                begin_point,
                                joint,
                                (frame - left) as f64 / (at - left) as f64,
                            )
                        } else {
                            (joint, end, (frame - at) as f64 / (right - at) as f64)
                        };
                        let expected = [
                            start[0] + (stop[0] - start[0]) * t,
                            start[1] + (stop[1] - start[1]) * t,
                        ];
                        p.is_none_or(|p| distance(p, expected) > max_step_fraction.max(0.09))
                    })
                })
            {
                resume_at = right;
                rejected.push(frame);
                continue;
            }
            let begin = frame.saturating_sub(HISTORY_FRAMES);
            let end = frame.saturating_sub(12);
            let mut visits: Vec<(usize, [f64; 2])> = Vec::new();
            let established = points[begin..end]
                .iter()
                .enumerate()
                .filter_map(|(offset, sample)| {
                    sample
                        .filter(|&prior| distance(prior, point) <= HISTORY_RADIUS)
                        .map(|prior| (begin + offset, prior))
                })
                .any(|(prior_frame, prior)| {
                    let repeated = visits.len() >= 2
                        && visits.iter().any(|&(earlier_frame, earlier)| {
                            prior_frame - earlier_frame >= 12 && distance(prior, earlier) <= 0.012
                        });
                    visits.push((prior_frame, prior));
                    repeated
                });
            if established {
                rejected.push(frame);
                foreign = Some((frame, point));
                continue;
            }
        }
        latest = Some((frame, point));
    }
    rejected
}

fn supports_moving_source_after_idle(
    raw_points: &[Option<[f64; 2]>],
    points: &[Option<[f64; 2]>],
    frame: usize,
    last_frame: usize,
    last_point: [f64; 2],
    max_step: f64,
) -> bool {
    const IDLE_HISTORY: usize = 30;
    const FLIGHT_SUPPORT: usize = 12;
    const IDLE_RADIUS: f64 = 0.025;
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    if last_frame < IDLE_HISTORY - 1 || frame - last_frame > 4 {
        return false;
    }
    let history = &points[last_frame + 1 - IDLE_HISTORY..=last_frame];
    if history.iter().flatten().count() < 24
        || history
            .iter()
            .flatten()
            .any(|&point| distance(point, last_point) > IDLE_RADIUS)
    {
        return false;
    }
    let Some(flight) = points.get(frame..frame + FLIGHT_SUPPORT) else {
        return false;
    };
    let Some(first) = flight[0] else { return false };
    let Some(last) = flight[FLIGHT_SUPPORT - 1] else {
        return false;
    };
    let displacement = distance(first, last);
    if displacement < 0.045 || distance(first, last_point) <= max_step * (frame - last_frame) as f64
    {
        return false;
    }
    let direction = [
        (last[0] - first[0]) / displacement,
        (last[1] - first[1]) / displacement,
    ];
    let mut previous = first;
    let mut forward_steps = 0;
    for &candidate in &flight[1..] {
        let Some(point) = candidate else { return false };
        if distance(point, previous) > max_step || distance(point, last_point) <= IDLE_RADIUS * 2.0
        {
            return false;
        }
        let progress =
            (point[0] - previous[0]) * direction[0] + (point[1] - previous[1]) * direction[1];
        if progress < -0.006 {
            return false;
        }
        forward_steps += usize::from(progress > 0.001);
        previous = point;
    }
    forward_steps >= 8
        && !raw_points[frame + FLIGHT_SUPPORT..(frame + 30).min(raw_points.len())]
            .iter()
            .flatten()
            .any(|&point| distance(point, last_point) <= IDLE_RADIUS * 2.0)
}

fn recent_motion_anchor(
    points: &[Option<[f64; 2]>],
    last: usize,
    frame: usize,
    step: f64,
) -> Option<usize> {
    let p = points[frame]?;
    let Some([Some(a), Some(b)]) = points.get(frame + 1..frame + 3) else {
        return None;
    };
    let dist = |u: [f64; 2], v: [f64; 2]| (u[0] - v[0]).hypot(u[1] - v[1]);
    if dist(p, *a) > step
        || dist(*a, *b) > step
        || dist(p, points[last].unwrap()) > step * (frame - last) as f64
    {
        return None;
    }
    if frame - last >= 3 {
        let start = points[last].unwrap();
        let dt = (frame - last) as f64;
        let v = [(p[0] - start[0]) / dt, (p[1] - start[1]) / dt];
        return (dist(p, start) <= 0.085
            && dist(*b, [p[0] + 2.0 * v[0], p[1] + 2.0 * v[1]]) < 0.025
            && last >= 3
            && points[last - 3]
                .is_some_and(|q| (start[0] - q[0]) * v[0] + (start[1] - q[1]) * v[1] > 0.0))
        .then_some(last);
    }
    let plateau = points[last]?;
    if last > 0
        && points[last - 1].is_some_and(|q| dist(q, plateau) <= 0.004)
        && p[1] > a[1]
        && a[1] > b[1]
        && p[1] - b[1] >= 0.01
    {
        for anchor in (last.saturating_sub(5)..last - 1).rev() {
            let Some(turn) = points[anchor] else { continue };
            let dt = (frame - anchor) as f64;
            if (turn[1] - plateau[1]).abs() > 0.01
                || (turn[0] - plateau[0]).abs() < 0.025
                || turn[1] - p[1] < 0.04
                || dist(turn, p) > step * dt
                || [p, *a, *b].iter().any(|q| (turn[0] - q[0]).abs() > 0.02)
                || points[anchor + 1..frame]
                    .iter()
                    .flatten()
                    .any(|q| dist(*q, plateau) > 0.01)
            {
                continue;
            }
            let Some(prev) = (anchor.saturating_sub(5)..anchor)
                .rev()
                .find(|&i| points[i].is_some())
            else {
                continue;
            };
            let approach = points[prev]?;
            if prev >= 2
                && turn[1] - approach[1] >= 0.03
                && dist(turn, approach) <= step * (anchor - prev) as f64
                && (turn[0] - approach[0]).abs() <= 0.025
                && points[prev - 2..=prev]
                    .windows(2)
                    .all(|pair| matches!(pair, [Some(u), Some(v)] if u[1] < v[1] && dist(*u, *v) <= step))
            {
                return Some(anchor);
            }
        }
    }
    (last.saturating_sub(2)..=last).rev().find(|&end| {
        if end < 3 {
            return false;
        }
        let (Some(q), Some(r)) = (points[end - 3], points[end]) else {
            return false;
        };
        let v = [(r[0] - q[0]) / 3.0, (r[1] - q[1]) / 3.0];
        let predict = |i: usize| {
            [
                r[0] + v[0] * (i as f64 - end as f64),
                r[1] + v[1] * (i as f64 - end as f64),
            ]
        };
        (0.012..=step).contains(&v[0].hypot(v[1]))
            && (end - 2..end).all(|i| points[i].is_some_and(|s| dist(s, predict(i)) < 0.02))
            && dist(p, predict(frame)) < 0.025
            && dist(*a, predict(frame + 1)) < 0.03
            && dist(*b, predict(frame + 2)) < 0.035
    })
}

fn restore_rising_prefix(raw: &[Option<[f64; 2]>], motion: &mut StabilizedBallMotion, step: f64) {
    let points = &mut motion.points;
    let mut changed = false;
    for anchor in 1..points.len().saturating_sub(3) {
        let (Some(base), Some(next)) = (points[anchor], points[anchor + 3]) else {
            continue;
        };
        if points[anchor - 1].is_some() || base[1] - next[1] < 0.03 {
            continue;
        }
        let mut i = anchor;
        let mut skipped = None;
        while i > anchor.saturating_sub(12) && points[i - 1].is_none() {
            let Some(p) = raw[i] else { break };
            let follows = |j: usize| {
                raw[j].is_some_and(|q| {
                    let dy = q[1] - p[1];
                    dy >= 0.005
                        && (q[0] - p[0]).abs() <= dy + 0.01
                        && (q[0] - p[0]).hypot(dy) <= step * (i - j) as f64
                })
            };
            if follows(i - 1) {
                i -= 1;
            } else if skipped.is_none()
                && i >= 2
                && points[i - 2].is_none()
                && raw[i - 1].is_some()
                && follows(i - 2)
            {
                skipped = Some(i - 1);
                i -= 2;
            } else {
                break;
            }
        }
        if anchor - i < 5 || raw[i].is_none_or(|p| p[1] - base[1] < 0.15) {
            if !points[anchor..=anchor + 3]
                .windows(2)
                .all(|pair| matches!(pair,[Some(a),Some(b)] if a[1]>b[1]))
                || base[1] - next[1] < 0.15
            {
                continue;
            }
            i = anchor;
            skipped = None;
        }
        if i > 0
            && points[i - 1].is_none()
            && raw[i - 1]
                .zip(raw[i])
                .is_some_and(|(p, q)| (p[0] - q[0]).hypot(p[1] - q[1]) <= step.min(0.02))
        {
            i -= 1;
        }
        points[i..anchor].copy_from_slice(&raw[i..anchor]);
        changed |= i < anchor;
        if let Some(j) = skipped {
            let (a, b) = (points[j - 1].unwrap(), points[j + 1].unwrap());
            points[j] = Some([(a[0] + b[0]) / 2., (a[1] + b[1]) / 2.]);
            motion.interpolated[j] = true;
        }
    }
    if changed {
        motion
            .rejected_frames
            .retain(|&i| points[i].is_none() || motion.interpolated[i]);
        motion.observed_frames = motion.observed_count();
    }
}

fn restore_interrupted_launch(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    settings: BallStabilizerSettings,
) {
    let dist = |u: [f64; 2], v: [f64; 2]| (u[0] - v[0]).hypot(u[1] - v[1]);
    let step = settings.max_step_fraction.min(0.035);
    for right in 7..raw.len().saturating_sub(11) {
        let Some(p) = raw[right] else { continue };
        if points[right].is_some()
            || !raw[right - 1].is_some_and(|q| dist(p, q) > settings.max_step_fraction)
        {
            continue;
        }
        let Some(end) = raw[right + 11] else { continue };
        if dist(end, p) < 0.035 || scores[right..right + 12].iter().any(|&s| s < 0.35) {
            continue;
        }
        let coherent = |start: usize, stop: usize| {
            raw[start..=stop]
                .windows(2)
                .all(|w| matches!(w, [Some(a), Some(b)] if dist(*a, *b) <= step))
        };
        if !coherent(right, right + 11)
            || (right + 1..right + 12)
                .any(|i| dist(raw[i].unwrap(), p) + 0.006 < dist(raw[i - 1].unwrap(), p))
        {
            continue;
        }
        let Some(left) = (right.saturating_sub(settings.max_gap_frames + 1).max(5)..right - 1)
            .rev()
            .find(|&i| {
                raw[i].is_some_and(|q| dist(q, p) <= 0.045_f64.min(step * (right - i) as f64))
                    && coherent(i - 5, i)
                    && scores[i - 5..=i].iter().all(|&s| s >= 0.35)
            })
        else {
            continue;
        };
        if (left + 1..right)
            .any(|i| raw[i].is_some_and(|q| dist(q, p) > 0.065 && scores[i] >= scores[right]))
        {
            continue;
        }
        let mut start = left - 5;
        while start > 0 && scores[start - 1] >= 0.35 && coherent(start - 1, start) {
            start -= 1;
        }
        let mut stop = right + 11;
        while stop + 1 < raw.len()
            && points[stop + 1].is_none()
            && scores[stop + 1] >= 0.35
            && coherent(stop, stop + 1)
        {
            stop += 1;
        }
        points[start..=left].copy_from_slice(&raw[start..=left]);
        let origin = raw[left].unwrap();
        for i in left + 1..right {
            let t = (i - left) as f64 / (right - left) as f64;
            let expected = [
                origin[0] + t * (p[0] - origin[0]),
                origin[1] + t * (p[1] - origin[1]),
            ];
            points[i] = raw[i].filter(|&q| {
                dist(q, expected) <= 0.02_f64.min(step * 0.5)
                    && dist(q, origin) <= step * (i - left) as f64
                    && dist(q, p) <= step * (right - i) as f64
            });
        }
        points[right..=stop].copy_from_slice(&raw[right..=stop]);
    }
}

fn reject_unlinked_motion(
    raw_points: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    let mut rejected = Vec::new();
    let mut previous: Option<(usize, [f64; 2])> = None;
    let mut latest: Option<(usize, [f64; 2])> = None;
    for frame in 0..points.len() {
        let Some(point) = points[frame] else {
            continue;
        };
        let Some((last_frame, last_point)) = latest else {
            latest = Some((frame, point));
            continue;
        };
        let delta_frames = frame - last_frame;
        if delta_frames > settings.max_gap_frames + 1 {
            previous = None;
            latest = Some((frame, point));
            continue;
        }
        let velocity = previous
            .filter(|(previous_frame, _)| last_frame - previous_frame <= 4)
            .map(|(previous_frame, previous_point)| {
                let dt = (last_frame - previous_frame) as f64;
                [
                    (last_point[0] - previous_point[0]) / dt,
                    (last_point[1] - previous_point[1]) / dt,
                ]
            });
        let velocity = velocity.map(|v| {
            if delta_frames < 2 || last_frame < 3 {
                return v;
            }
            let history = &points[last_frame - 3..=last_frame];
            let Some(first) = history[0] else { return v };
            let average = [
                (last_point[0] - first[0]) / 3.0,
                (last_point[1] - first[1]) / 3.0,
            ];
            let speed = average[0].hypot(average[1]);
            if !(0.008..=settings.max_step_fraction).contains(&speed)
                || !history.iter().enumerate().all(|(i, point)| {
                    point.is_some_and(|p| {
                        (p[0] - first[0] - average[0] * i as f64)
                            .hypot(p[1] - first[1] - average[1] * i as f64)
                            <= 0.016
                    })
                })
            {
                return v;
            }
            if v[0].hypot(v[1]) < 0.004
                || two_sided_gap_join(points, last_frame, frame, settings.max_step_fraction)
                    .is_some()
            {
                average
            } else {
                v
            }
        });
        let dt = delta_frames as f64;
        let predicted = velocity.map_or(last_point, |v| {
            [last_point[0] + v[0] * dt, last_point[1] + v[1] * dt]
        });
        let limit = if let Some(v) = velocity {
            (0.012
                + settings.max_step_fraction * 0.30
                + v[0].hypot(v[1]) * 0.65
                + settings.max_step_fraction * 0.08 * (dt.sqrt() - 1.0))
                .min(settings.max_step_fraction * 0.80)
        } else {
            settings.max_step_fraction * dt
        };
        let deviation = (point[0] - predicted[0]).hypot(point[1] - predicted[1]);
        if deviation > limit {
            let plausible_step = (point[0] - last_point[0]).hypot(point[1] - last_point[1])
                <= settings.max_step_fraction * dt;
            let supported_turn = velocity.is_some_and(|old_velocity| {
                if !plausible_step {
                    return false;
                }
                let new_velocity = [
                    (point[0] - last_point[0]) / dt,
                    (point[1] - last_point[1]) / dt,
                ];
                let mut confirmations = 0;
                for (future_frame, future) in points
                    .iter()
                    .enumerate()
                    .take((frame + 4).min(points.len()))
                    .skip(frame + 1)
                {
                    let Some(future) = future else {
                        continue;
                    };
                    let elapsed = (future_frame - frame) as f64;
                    let expected = [
                        point[0] + new_velocity[0] * elapsed,
                        point[1] + new_velocity[1] * elapsed,
                    ];
                    if (future[0] - expected[0]).hypot(future[1] - expected[1]) <= limit {
                        confirmations += 1;
                    }
                }
                if confirmations < 2 {
                    return false;
                }
                ((frame + 1)..(frame + settings.max_gap_frames + 2).min(points.len()))
                    .filter(|&candidate_frame| {
                        points[candidate_frame].is_some_and(|future| {
                            let offset = (candidate_frame - last_frame) as f64;
                            let old = [
                                last_point[0] + old_velocity[0] * offset,
                                last_point[1] + old_velocity[1] * offset,
                            ];
                            (future[0] - old[0]).hypot(future[1] - old[1]) <= limit * 1.35
                        })
                    })
                    .take(2)
                    .count()
                    < 2
            });
            if !supported_turn {
                if let Some(anchor) =
                    recent_motion_anchor(points, last_frame, frame, settings.max_step_fraction)
                {
                    if frame - anchor <= settings.max_gap_frames + 1 {
                        let origin = points[anchor].unwrap();
                        for (i, slot) in points.iter_mut().enumerate().take(frame).skip(anchor + 1)
                        {
                            let t = (i - anchor) as f64 / (frame - anchor) as f64;
                            if slot.is_some_and(|q| {
                                (q[0] - origin[0] - t * (point[0] - origin[0]))
                                    .hypot(q[1] - origin[1] - t * (point[1] - origin[1]))
                                    > 0.025
                            }) {
                                *slot = None;
                                rejected.push(i);
                            }
                        }
                        previous = Some((anchor, origin));
                        latest = Some((frame, point));
                        continue;
                    }
                }
                if supports_moving_source_after_idle(
                    raw_points,
                    points,
                    frame,
                    last_frame,
                    last_point,
                    settings.max_step_fraction,
                ) {
                    let mut idle_end = last_frame;
                    for idle_frame in (0..=last_frame).rev() {
                        let Some(idle_point) = points[idle_frame] else {
                            if idle_end - idle_frame > settings.max_gap_frames {
                                break;
                            }
                            continue;
                        };
                        if (idle_point[0] - last_point[0]).hypot(idle_point[1] - last_point[1])
                            > 0.025
                        {
                            break;
                        }
                        points[idle_frame] = None;
                        rejected.push(idle_frame);
                        idle_end = idle_frame;
                    }
                    previous = None;
                    latest = Some((frame, point));
                    continue;
                }
                points[frame] = None;
                rejected.push(frame);
                continue;
            }
        }
        previous = latest;
        latest = Some((frame, point));
    }
    rejected
}

fn reject_interleaved_outliers(points: &[Option<[f64; 2]>], max_step_fraction: f64) -> Vec<usize> {
    let mut rejected = Vec::new();
    let support_radius = max_step_fraction * 1.5;
    let outlier_radius = max_step_fraction * 1.75;
    for (index, point) in points.iter().enumerate() {
        let Some(point) = point else {
            continue;
        };
        let begin = index.saturating_sub(8);
        let end = (index + 9).min(points.len());
        let neighbors = points[begin..end]
            .iter()
            .enumerate()
            .filter_map(|(offset, value)| {
                let frame = begin + offset;
                (frame != index).then_some((frame, value.as_ref()?))
            })
            .collect::<Vec<_>>();
        if neighbors.len() < 8 {
            continue;
        }
        let mut xs = neighbors.iter().map(|(_, p)| p[0]).collect::<Vec<_>>();
        let mut ys = neighbors.iter().map(|(_, p)| p[1]).collect::<Vec<_>>();
        xs.sort_by(f64::total_cmp);
        ys.sort_by(f64::total_cmp);
        let mid = xs.len() / 2;
        let center = if xs.len() % 2 == 0 {
            [(xs[mid - 1] + xs[mid]) * 0.5, (ys[mid - 1] + ys[mid]) * 0.5]
        } else {
            [xs[mid], ys[mid]]
        };
        let mut before = 0;
        let mut after = 0;
        for &(frame, candidate) in &neighbors {
            if (candidate[0] - center[0]).hypot(candidate[1] - center[1]) <= support_radius {
                if frame < index {
                    before += 1;
                } else {
                    after += 1;
                }
            }
        }
        if before >= 3
            && after >= 3
            && before + after >= 8
            && (point[0] - center[0]).hypot(point[1] - center[1]) > outlier_radius
        {
            rejected.push(index);
        }
    }
    rejected
}

fn reject_recurring_static_hotspots(
    points: &[Option<[f64; 2]>],
    max_step_fraction: f64,
) -> Vec<usize> {
    #[derive(Default)]
    struct Cell {
        count: usize,
        episodes: usize,
        first: usize,
        last: usize,
        sum: [f64; 2],
        square_sum: [f64; 2],
        min: [f64; 2],
        max: [f64; 2],
    }

    let mut cells = std::collections::HashMap::<(u8, u8), Cell>::new();
    for (frame, point) in points.iter().enumerate() {
        let Some(point) = point else {
            continue;
        };
        let key = (
            (point[0] * 40.0).round() as u8,
            (point[1] * 40.0).round() as u8,
        );
        let cell = cells.entry(key).or_default();
        if cell.count == 0 {
            cell.first = frame;
            cell.episodes = 1;
            cell.min = *point;
            cell.max = *point;
        } else if frame - cell.last > 120 {
            cell.episodes += 1;
        }
        cell.last = frame;
        cell.count += 1;
        for (axis, &coordinate) in point.iter().enumerate() {
            cell.sum[axis] += coordinate;
            cell.square_sum[axis] += coordinate * coordinate;
            cell.min[axis] = cell.min[axis].min(coordinate);
            cell.max[axis] = cell.max[axis].max(coordinate);
        }
    }

    let hotspots = cells
        .values()
        .filter_map(|cell| {
            if cell.count < 40 || cell.episodes < 3 || cell.last - cell.first < 300 {
                return None;
            }
            let n = cell.count as f64;
            let center = [cell.sum[0] / n, cell.sum[1] / n];
            let spread = [
                (cell.square_sum[0] / n - center[0] * center[0])
                    .max(0.0)
                    .sqrt(),
                (cell.square_sum[1] / n - center[1] * center[1])
                    .max(0.0)
                    .sqrt(),
            ];
            (spread[0] <= 0.0065
                && spread[1] <= 0.0065
                && cell.max[0] - cell.min[0] <= 0.021
                && cell.max[1] - cell.min[1] <= 0.024)
                .then_some(center)
        })
        .collect::<Vec<_>>();

    let mut rejected = Vec::new();
    for (frame, point) in points.iter().enumerate() {
        let Some(point) = point else {
            continue;
        };
        for center in &hotspots {
            if (point[0] - center[0]).hypot(point[1] - center[1]) > 0.025 {
                continue;
            }
            let moving_neighbor = |neighbor: usize| {
                points[neighbor].is_some_and(|other| {
                    let distance = (point[0] - other[0]).hypot(point[1] - other[1]);
                    distance > 0.018
                        && distance <= max_step_fraction * frame.abs_diff(neighbor) as f64
                })
            };
            let moving_before = (frame.saturating_sub(2)..frame).any(moving_neighbor);
            let moving_after = ((frame + 1)..(frame + 3).min(points.len())).any(moving_neighbor);
            if !(moving_before && moving_after) {
                rejected.push(frame);
            }
            break;
        }
    }
    rejected
}

fn restore_short_rebounds(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    interpolated: &mut [bool],
    settings: BallStabilizerSettings,
) {
    for i in 9..points.len().saturating_sub(4) {
        if points[i - 1..=i + 4].iter().any(Option::is_some) {
            continue;
        }
        let (Some(first), Some(last), Some(next), Some(peak), Some(back), Some(tail)) = (
            points[i - 9],
            points[i - 2],
            raw[i - 1],
            raw[i],
            raw[i + 3],
            raw[i + 4],
        ) else {
            continue;
        };
        let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        let speed = (last[1] - first[1]) / 7.0;
        if speed < 0.02
            || (next[1] - last[1] - speed).abs() > speed * 0.4
            || !(0.0..=speed).contains(&(peak[1] - next[1]))
            || (peak[0] - last[0]).abs() > 0.03
            || distance(next, last)
                .max(distance(peak, next))
                .max(distance(back, tail))
                .max(distance(peak, back) / 3.0)
                > settings.max_step_fraction
            || !(0.025..=speed * 3.0).contains(&(peak[1] - back[1]))
            || peak[1] - tail[1] < 0.02
            || distance(peak, tail) > speed * 4.0
            || (tail[0] - back[0] - (back[0] - peak[0]) / 3.0).abs() > 0.015
            || points[i - 9..=i - 2]
                .windows(2)
                .any(|w| !matches!(w, [Some(a), Some(b)] if b[1] > a[1]))
            || (settings.max_gap_frames < 2 && raw[i + 1..i + 3].iter().all(Option::is_none))
        {
            continue;
        }
        points[i - 1..=i].copy_from_slice(&raw[i - 1..=i]);
        points[i + 3..=i + 4].copy_from_slice(&raw[i + 3..=i + 4]);
        for j in 1..=2 {
            points[i + j] = Some(std::array::from_fn(|axis| {
                peak[axis] + (back[axis] - peak[axis]) * j as f64 / 3.0
            }));
            interpolated[i + j] = true;
        }
    }
}

fn restore_supported_vertical_rebounds(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    max_step: f64,
) {
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    for contact in 4..points.len().saturating_sub(8) {
        if points[contact].is_some() {
            continue;
        }
        let (Some(impact), Some(before), Some(earlier)) =
            (raw[contact], points[contact - 1], points[contact - 4])
        else {
            continue;
        };
        if points[contact - 4..contact].iter().any(Option::is_none)
            || before[1] - earlier[1] < 0.065
            || impact[1] - before[1] < 0.015
            || distance(impact, before) > max_step
        {
            continue;
        }
        for start in contact + 1..=contact + 3 {
            let (Some(first), Some(second), Some(third)) =
                (raw[start], raw[start + 1], raw[start + 2])
            else {
                continue;
            };
            let velocity = [(third[0] - first[0]) * 0.5, (third[1] - first[1]) * 0.5];
            let elapsed = (start - contact) as f64;
            let origin = [
                first[0] - velocity[0] * elapsed,
                first[1] - velocity[1] * elapsed,
            ];
            if velocity[1] > -0.025
                || first[1] >= impact[1] - 0.05
                || second[1] >= first[1] - 0.015
                || third[1] >= second[1] - 0.015
                || distance(first, second).max(distance(second, third)) > max_step
                || distance(
                    second,
                    [(first[0] + third[0]) * 0.5, (first[1] + third[1]) * 0.5],
                ) > 0.018
                || distance(impact, first) > max_step * elapsed
                || distance(impact, origin) > 0.065
            {
                continue;
            }
            let mut branch = vec![(start, first), (start + 1, second), (start + 2, third)];
            let mut anchor = None;
            for (frame, candidate) in raw
                .iter()
                .enumerate()
                .take((contact + 25).min(raw.len()))
                .skip(start + 3)
            {
                let (last_frame, last) = branch[branch.len() - 1];
                let (previous_frame, previous) = branch[branch.len() - 2];
                let gap = frame - last_frame;
                if gap > 4 {
                    break;
                }
                let Some(point) = *candidate else { continue };
                let dt = gap as f64;
                let prior_dt = (last_frame - previous_frame) as f64;
                let predicted = [
                    last[0] + (last[0] - previous[0]) / prior_dt * dt,
                    last[1] + (last[1] - previous[1]) / prior_dt * dt,
                ];
                if point[1] > last[1] + 0.004
                    || distance(last, point) > max_step * dt
                    || distance(predicted, point) > 0.018 + 0.004 * dt * dt
                {
                    continue;
                }
                branch.push((frame, point));
                if branch.len() >= 5 && points[frame] == Some(point) {
                    anchor = Some(frame);
                    break;
                }
            }
            let Some(end) = anchor else { continue };
            points[contact..=end].fill(None);
            points[contact] = Some(impact);
            for (frame, point) in branch {
                points[frame] = Some(point);
            }
            break;
        }
    }
}

fn restore_rebound_after_weak_detour(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    settings: BallStabilizerSettings,
) -> Vec<(usize, [f64; 2])> {
    let mut repairs = Vec::new();
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    for left in 3..points.len().saturating_sub(8) {
        if points[left - 3..=left].iter().any(Option::is_none)
            || scores[left - 3..=left].iter().any(|&s| s < 0.35)
            || scores[left + 1] >= 0.35
        {
            continue;
        }
        let weak = (left + 1..=(left + 3).min(points.len() - 1))
            .take_while(|&i| raw[i].is_some() && scores[i] < 0.35)
            .count();
        if weak == 0 {
            continue;
        }
        let start = left + weak + 1;
        if points[start].is_some() {
            continue;
        }
        let Some(right) = (start + 3..=(left + settings.max_gap_frames + 1).min(points.len() - 5))
            .find(|&i| {
                points[i..i + 5].iter().all(Option::is_some)
                    && scores[i..i + 5].iter().all(|&s| s >= 0.35)
            })
        else {
            continue;
        };
        let begin = points[left].unwrap();
        let earlier = points[left - 3].unwrap();
        let end = points[right].unwrap();
        let later = points[right + 4].unwrap();
        let incoming = [(begin[0] - earlier[0]) / 3.0, (begin[1] - earlier[1]) / 3.0];
        let outgoing = [(later[0] - end[0]) / 4.0, (later[1] - end[1]) / 4.0];
        if incoming[1] < 0.025
            || outgoing[1] > -0.02
            || incoming[0].hypot(incoming[1]) > settings.max_step_fraction
            || outgoing[0].hypot(outgoing[1]) > settings.max_step_fraction
            || points[left - 3..=left]
                .windows(2)
                .any(|p| p[1].unwrap()[1] <= p[0].unwrap()[1])
            || points[right..right + 5]
                .windows(2)
                .any(|p| p[1].unwrap()[1] >= p[0].unwrap()[1])
        {
            continue;
        }
        let Some(contact) = (start + 1..right - 1)
            .filter(|&i| scores[i] >= 0.35 && raw[i].is_some())
            .max_by(|&a, &b| raw[a].unwrap()[1].total_cmp(&raw[b].unwrap()[1]))
        else {
            continue;
        };
        let impact = raw[contact].unwrap();
        let predicted_in = [
            begin[0] + incoming[0] * (contact - left) as f64,
            begin[1] + incoming[1] * (contact - left) as f64,
        ];
        let predicted_out = [
            end[0] - outgoing[0] * (right - contact) as f64,
            end[1] - outgoing[1] * (right - contact) as f64,
        ];
        if distance(impact, predicted_in) > 0.045
            || distance(impact, predicted_out) > 0.045
            || distance(predicted_in, predicted_out) > 0.065
            || impact[1] - begin[1] < 0.075
            || impact[1] - end[1] < 0.075
            || !raw[contact - 1..=contact + 1].iter().all(Option::is_some)
            || scores[contact - 1..=contact + 1].iter().any(|&s| s < 0.35)
            || raw[contact - 1].unwrap()[1] >= impact[1]
            || raw[contact + 1].unwrap()[1] >= impact[1]
            || distance(raw[contact - 1].unwrap(), impact) > settings.max_step_fraction
            || distance(raw[contact + 1].unwrap(), impact) > settings.max_step_fraction
        {
            continue;
        }
        points[left + 1..right].fill(None);
        points[contact] = Some(impact);
        for i in start..right {
            let Some(point) = raw[i] else { continue };
            if scores[i] < 0.35 {
                continue;
            }
            let (origin, target, elapsed, span) = if i <= contact {
                (begin, impact, i - left, contact - left)
            } else {
                (impact, end, i - contact, right - contact)
            };
            let t = elapsed as f64 / span as f64;
            let expected = [
                origin[0] + (target[0] - origin[0]) * t,
                origin[1] + (target[1] - origin[1]) * t,
            ];
            if distance(point, expected) <= 0.025 {
                points[i] = Some(point);
            }
        }
        let anchors = (left..=right)
            .filter(|&i| points[i].is_some())
            .collect::<Vec<_>>();
        for pair in anchors.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let (origin, target) = (points[a].unwrap(), points[b].unwrap());
            for i in a + 1..b {
                let t = (i - a) as f64 / (b - a) as f64;
                repairs.push((
                    i,
                    [
                        origin[0] + (target[0] - origin[0]) * t,
                        origin[1] + (target[1] - origin[1]) * t,
                    ],
                ));
            }
        }
    }
    repairs
}

fn reject_unsupported_weak_branches(
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    settings: BallStabilizerSettings,
) {
    const ANCHOR_SCORE: f32 = 0.35;
    const ANCHOR_CONTEXT: usize = 90;
    const EDGE_SUPPORT: usize = 4;
    let reliable: Vec<_> = (0..points.len())
        .filter_map(|frame| {
            let point = points[frame]?;
            (scores[frame] >= ANCHOR_SCORE
                && (frame.saturating_sub(4)..(frame + 5).min(points.len()))
                    .filter(|&neighbor| {
                        points[neighbor].is_some() && scores[neighbor] >= ANCHOR_SCORE
                    })
                    .take(3)
                    .count()
                    == 3)
                .then_some((frame, point))
        })
        .collect();
    let mut next = 0;
    for (frame, slot) in points.iter_mut().enumerate() {
        while next < reliable.len() && reliable[next].0 < frame {
            next += 1;
        }
        let Some(point) = *slot else { continue };
        if scores[frame] >= ANCHOR_SCORE {
            continue;
        }
        let before = next.checked_sub(1).map(|i| reliable[i]);
        let after = reliable.get(next).copied();
        let distance = |(i, anchor): (usize, [f64; 2])| {
            let elapsed = frame.abs_diff(i);
            let reachable = (point[0] - anchor[0]).hypot(point[1] - anchor[1])
                <= settings.max_step_fraction * elapsed as f64;
            (elapsed, reachable)
        };
        let left = before.map(distance);
        let right = after.map(distance);
        let nearest = left
            .into_iter()
            .chain(right)
            .map(|(elapsed, _)| elapsed)
            .min()
            .unwrap_or(usize::MAX);
        let bounded = left
            .zip(right)
            .is_some_and(|((l, a), (r, b))| a && b && l + r <= settings.max_gap_frames + 1);
        let edge = left
            .into_iter()
            .chain(right)
            .any(|(elapsed, reachable)| reachable && elapsed <= EDGE_SUPPORT);
        if nearest <= ANCHOR_CONTEXT && !edge && !bounded {
            *slot = None;
        }
    }
}

fn recover_supported_reception_gaps(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    settings: BallStabilizerSettings,
) -> Vec<(usize, [f64; 2])> {
    let mut repairs = Vec::new();
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let mut left = 3;
    while left + 6 < points.len() {
        if points[left - 3..=left].iter().any(Option::is_none)
            || scores[left - 3..=left].iter().any(|&s| s < 0.45)
            || scores[left + 1] >= 0.45
        {
            left += 1;
            continue;
        }
        let max_right = (left + settings.max_gap_frames + 1).min(points.len() - 4);
        let Some(right) = (left + 2..=max_right).find(|&i| scores[i] >= 0.45) else {
            left += 1;
            continue;
        };
        let weak_plateau = right - left >= 4
            && raw[left + 1].is_some_and(|anchor| {
                raw[left + 1..right]
                    .iter()
                    .all(|p| p.is_some_and(|point| distance(point, anchor) <= 0.012))
            })
            && scores[left + 1..right].iter().all(|&s| s < 0.45);
        if raw[right..right + 4].iter().any(Option::is_none)
            || scores[right..right + 4].iter().any(|&s| s < 0.45)
            || (!weak_plateau && points[left + 1..right].iter().all(Option::is_some))
        {
            left += 1;
            continue;
        }
        let Some(rejoin) = (right..(right + 8).min(points.len()))
            .find(|&i| points[i].is_some() && points[i] == raw[i])
        else {
            left += 1;
            continue;
        };
        let end = raw[right].unwrap();
        let later = raw[right + 3].unwrap();
        let begin = points[left].unwrap();
        let earlier = points[left - 3].unwrap();
        let incoming = [(begin[0] - earlier[0]) / 3.0, (begin[1] - earlier[1]) / 3.0];
        let outgoing = [(later[0] - end[0]) / 3.0, (later[1] - end[1]) / 3.0];
        let speed_in = incoming[0].hypot(incoming[1]);
        let speed_out = outgoing[0].hypot(outgoing[1]);
        if incoming[1] < 0.005
            || outgoing[1] > -0.005
            || speed_in.max(speed_out) > settings.max_step_fraction
            || (incoming[0] * outgoing[0] + incoming[1] * outgoing[1]) > 0.15 * speed_in * speed_out
            || distance(incoming, outgoing) < 0.015
        {
            left += 1;
            continue;
        }
        let continuous = (left - 3..left).all(|i| {
            let t = (left - i) as f64;
            distance(
                points[i].unwrap(),
                [begin[0] - incoming[0] * t, begin[1] - incoming[1] * t],
            ) <= 0.009
        }) && (right..=rejoin.max(right + 3)).all(|i| {
            let t = (i - right) as f64;
            scores[i] >= 0.45
                && raw[i].is_some_and(|p| {
                    distance(p, [end[0] + outgoing[0] * t, end[1] + outgoing[1] * t]) <= 0.012
                })
        });
        if !continuous {
            left += 1;
            continue;
        }
        let best = (left + 1..right)
            .filter_map(|impact| {
                let a = (impact - left) as f64;
                let b = (right - impact) as f64;
                let from_left = [begin[0] + incoming[0] * a, begin[1] + incoming[1] * a];
                let from_right = [end[0] - outgoing[0] * b, end[1] - outgoing[1] * b];
                let error = distance(from_left, from_right);
                let joint = [
                    (from_left[0] + from_right[0]) * 0.5,
                    (from_left[1] + from_right[1]) * 0.5,
                ];
                let first = [(joint[0] - begin[0]) / a, (joint[1] - begin[1]) / a];
                let second = [(end[0] - joint[0]) / b, (end[1] - joint[1]) / b];
                (error <= 0.025
                    && valid_point(joint)
                    && joint[1] > begin[1].max(end[1]) + 0.008
                    && distance(first, incoming) <= if weak_plateau { 0.012 } else { 0.008 }
                    && distance(second, outgoing) <= 0.008
                    && first[0].hypot(first[1]).max(second[0].hypot(second[1]))
                        <= settings.max_step_fraction)
                    .then_some((error, impact, joint))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let Some((_, impact, joint)) = best else {
            left += 1;
            continue;
        };
        if weak_plateau {
            let contradictions = (left + 1..right)
                .filter(|&i| {
                    let expected_y = if i <= impact {
                        begin[1]
                            + (joint[1] - begin[1]) * (i - left) as f64 / (impact - left) as f64
                    } else {
                        joint[1]
                            + (end[1] - joint[1]) * (i - impact) as f64 / (right - impact) as f64
                    };
                    raw[i].is_some_and(|p| (p[1] - expected_y).abs() >= 0.014)
                })
                .count();
            if contradictions < 2 {
                left += 1;
                continue;
            }
        }
        points[left + 1..right].fill(None);
        for i in left + 1..right {
            let (origin, target, elapsed, span) = if i <= impact {
                (begin, joint, i - left, impact - left)
            } else {
                (joint, end, i - impact, right - impact)
            };
            let t = elapsed as f64 / span as f64;
            repairs.push((
                i,
                [
                    origin[0] + (target[0] - origin[0]) * t,
                    origin[1] + (target[1] - origin[1]) * t,
                ],
            ));
        }
        points[right..=rejoin.max(right + 3)].copy_from_slice(&raw[right..=rejoin.max(right + 3)]);
        left = right;
    }
    repairs
}

fn recover_single_flight_gaps(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    interpolated: &mut [bool],
    settings: BallStabilizerSettings,
) {
    let sub = |a: [f64; 2], b: [f64; 2]| [a[0] - b[0], a[1] - b[1]];
    let norm = |v: [f64; 2]| v[0].hypot(v[1]);
    let aligned = |a: [f64; 2], b: [f64; 2]| a[0] * b[0] + a[1] * b[1] >= 0.95 * norm(a) * norm(b);
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    for i in 2..points.len().saturating_sub(3) {
        if points[i].is_some()
            || interpolated[i - 2..=i + 3].iter().any(|&v| v)
            || scores[i - 1] < 0.35
            || scores[i + 1..=i + 3].iter().any(|&v| v < 0.35)
        {
            continue;
        }
        let (Some(a0), Some(a), Some(b), Some(b1), Some(b2)) = (
            points[i - 2],
            points[i - 1],
            points[i + 1],
            points[i + 2],
            points[i + 3],
        ) else {
            continue;
        };
        let incoming = sub(a, a0);
        let outgoing = [(b2[0] - b[0]) * 0.5, (b2[1] - b[1]) * 0.5];
        let chord = [(b[0] - a[0]) * 0.5, (b[1] - a[1]) * 0.5];
        let speed = norm(chord);
        if speed < 0.025
            || speed > max_step
            || !aligned(incoming, chord)
            || !aligned(outgoing, chord)
            || !(0.35..=1.8).contains(&(norm(incoming) / speed))
            || !(0.6..=1.6).contains(&(norm(outgoing) / speed))
            || norm(sub(sub(b1, b), sub(b2, b1))) > 0.012
        {
            continue;
        }
        let estimate = sub(b, outgoing);
        let connects = |p: [f64; 2]| {
            valid_point(p)
                && norm(sub(p, a)) <= max_step
                && norm(sub(b, p)) <= max_step
                && aligned(sub(p, a), chord)
                && aligned(sub(b, p), chord)
        };
        if !connects(estimate) {
            continue;
        }
        if let Some(observed) =
            raw[i].filter(|&p| scores[i] >= 0.35 && norm(sub(p, estimate)) <= 0.012 && connects(p))
        {
            points[i] = Some(observed);
        } else {
            points[i] = Some(estimate);
            interpolated[i] = true;
        }
    }
}

fn recover_upper_frame_flights(
    points: &mut [Option<[f64; 2]>],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) {
    const MAX_UPPER_FLIGHT_GAP: usize = 60;
    const EDGE_ZONE: f64 = 0.05;
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let mut previous = None;
    for right in 0..points.len() {
        let Some(b) = points[right].filter(|_| !synthetic[right]) else {
            continue;
        };
        let left = previous.replace(right);
        let Some(left) = left else { continue };
        let span = right - left;
        let a = points[left].expect("Observed flight anchor");
        if !(2..=MAX_UPPER_FLIGHT_GAP + 1).contains(&span)
            || a[1] > EDGE_ZONE
            || b[1] > EDGE_ZONE
            || (a[0] - b[0]).abs() > 0.12
        {
            continue;
        }
        let support = |start: usize, end: usize| {
            (start..end)
                .filter_map(|i| points[i].filter(|_| !synthetic[i]).map(|p| (i, p)))
                .collect::<Vec<_>>()
        };
        let before = support(left.saturating_sub(6), left);
        let after = support(right + 1, (right + 7).min(points.len()));
        if before.len() < 3 || after.len() < 3 {
            continue;
        }
        let (p, pa) = before[0];
        let (q, qb) = *after.last().expect("Flight return support");
        let incoming = [
            (a[0] - pa[0]) / (left - p) as f64,
            (a[1] - pa[1]) / (left - p) as f64,
        ];
        let outgoing = [
            (qb[0] - b[0]) / (q - right) as f64,
            (qb[1] - b[1]) / (q - right) as f64,
        ];
        let duration = span as f64;
        let chord = [(b[0] - a[0]) / duration, (b[1] - a[1]) / duration];
        let gravity =
            (outgoing[1] - incoming[1]) / (duration + 0.5 * (left - p + q - right) as f64);
        let launch_y = chord[1] - 0.5 * gravity * duration;
        let return_y = chord[1] + 0.5 * gravity * duration;
        if incoming[1] >= -0.006
            || outgoing[1] <= 0.006
            || !(0.0..=MAX_VERTICAL_ACCEL).contains(&gravity)
            || launch_y >= 0.0
            || return_y <= 0.0
            || (incoming[0] - chord[0]).abs() > MAX_ENDPOINT_VELOCITY_MISMATCH
            || (outgoing[0] - chord[0]).abs() > MAX_ENDPOINT_VELOCITY_MISMATCH
            || (incoming[1] + 0.5 * gravity * (left - p) as f64 - launch_y).abs()
                > MAX_ENDPOINT_VELOCITY_MISMATCH
            || (outgoing[1] - 0.5 * gravity * (q - right) as f64 - return_y).abs()
                > MAX_ENDPOINT_VELOCITY_MISMATCH
            || chord[0].hypot(launch_y).max(chord[0].hypot(return_y)) > max_step
        {
            continue;
        }
        let curve = |offset: usize| {
            let t = offset as f64;
            [
                a[0] + chord[0] * t,
                a[1] + chord[1] * t + 0.5 * gravity * t * (t - duration),
            ]
        };
        if !(1..span).any(|i| curve(i)[1] < 0.0) {
            continue;
        }
        for offset in 1..span {
            points[left + offset] = Some(curve(offset));
            synthetic[left + offset] = true;
        }
    }
}

fn repair_noisy_rebound_observations(
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    let mut repaired = Vec::new();
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let velocity = |a: [f64; 2], b: [f64; 2], dt: f64| [(b[0] - a[0]) / dt, (b[1] - a[1]) / dt];
    let mut left = 4;
    while left + 6 < points.len() {
        let start = left + 1;
        if scores[left] < 0.35 || scores[start] >= 0.35 {
            left += 1;
            continue;
        }
        let right = (start..points.len())
            .take(settings.max_gap_frames.min(12) + 1)
            .find(|&i| scores[i] >= 0.35);
        let Some(right) = right else {
            left += 1;
            continue;
        };
        let missing = right - start;
        if missing < 3 || right + 4 >= points.len() {
            left = right;
            continue;
        }
        if (left - 3..=right + 4).any(|i| synthetic[i] || points[i].is_none())
            || scores[left - 3..=left].iter().any(|&s| s < 0.35)
            || scores[right..right + 5]
                .iter()
                .filter(|&&s| s >= 0.35)
                .count()
                < 4
        {
            left = right;
            continue;
        }
        let begin = points[left].unwrap();
        let end = points[right].unwrap();
        let incoming = velocity(points[left - 3].unwrap(), begin, 3.0);
        if incoming[1] < 0.003
            || incoming[0].hypot(incoming[1]) > max_step
            || (left - 3..left).any(|i| {
                let t = (left - i) as f64;
                distance(
                    points[i].unwrap(),
                    [begin[0] - incoming[0] * t, begin[1] - incoming[1] * t],
                ) > 0.012
            })
        {
            left = right;
            continue;
        }
        let mut best: Option<(f64, Vec<[f64; 2]>)> = None;
        for outgoing in [
            velocity(end, points[right + 4].unwrap(), 4.0),
            velocity(points[right + 1].unwrap(), points[right + 4].unwrap(), 3.0),
        ] {
            let anchor_error = (right + 1..=right + 4)
                .map(|i| {
                    let t = (i - right) as f64;
                    distance(
                        points[i].unwrap(),
                        [end[0] + outgoing[0] * t, end[1] + outgoing[1] * t],
                    )
                })
                .fold(0.0, f64::max);
            if outgoing[0].hypot(outgoing[1]) > max_step || anchor_error > 0.015 {
                continue;
            }
            for impact in start..right {
                let joint = points[impact].unwrap();
                let dt = (impact - left) as f64;
                let duration = (right - impact) as f64;
                let first = velocity(begin, joint, dt);
                if joint[1] < begin[1] - 0.002
                    || first[0].hypot(first[1]) > max_step
                    || distance(
                        joint,
                        [begin[0] + incoming[0] * dt, begin[1] + incoming[1] * dt],
                    ) > 0.03
                {
                    continue;
                }
                let a = [
                    2.0 * (joint[0] - end[0] + outgoing[0] * duration) / duration.powi(2),
                    2.0 * (joint[1] - end[1] + outgoing[1] * duration) / duration.powi(2),
                ];
                let departure = [outgoing[0] - a[0] * duration, outgoing[1] - a[1] * duration];
                if a[0].abs() > MAX_HORIZONTAL_ACCEL
                    || !(-0.0015..=MAX_VERTICAL_ACCEL).contains(&a[1])
                    || departure[1] > -0.004
                    || departure[0].hypot(departure[1]) > max_step
                    || distance(incoming, departure) < 0.008
                    || incoming[0] * departure[0] + incoming[1] * departure[1]
                        > 0.707 * incoming[0].hypot(incoming[1]) * departure[0].hypot(departure[1])
                {
                    continue;
                }
                let estimates = (start..right)
                    .map(|frame| {
                        if frame <= impact {
                            let t = (frame - left) as f64;
                            [begin[0] + first[0] * t, begin[1] + first[1] * t]
                        } else {
                            let t = (right - frame) as f64;
                            [
                                end[0] - outgoing[0] * t + 0.5 * a[0] * t * t,
                                end[1] - outgoing[1] * t + 0.5 * a[1] * t * t,
                            ]
                        }
                    })
                    .collect::<Vec<_>>();
                if estimates.iter().any(|&p| !valid_point(p)) {
                    continue;
                }
                let errors = points[start..right]
                    .iter()
                    .zip(&estimates)
                    .map(|(raw, &estimate)| distance(raw.unwrap(), estimate))
                    .collect::<Vec<_>>();
                if errors.iter().filter(|&&e| e <= 0.025).count() * 2 < missing
                    || errors.iter().any(|&e| e > 0.07)
                    || errors.iter().filter(|&&e| e > 0.008).count() < 2
                {
                    continue;
                }
                let cost = errors.iter().sum::<f64>() / missing as f64
                    + 0.25 * distance(incoming, first)
                    + 0.25 * anchor_error;
                if best.as_ref().is_none_or(|(old, _)| cost < *old) {
                    best = Some((cost, estimates));
                }
            }
        }
        if let Some((_, estimates)) = best {
            for (offset, estimate) in estimates.into_iter().enumerate() {
                let frame = start + offset;
                if distance(points[frame].unwrap(), estimate) > 0.006 {
                    points[frame] = Some(estimate);
                    synthetic[frame] = true;
                    repaired.push(frame);
                }
            }
        }
        left = right;
    }
    repaired
}

fn repair_lateral_sticky_receptions(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    let mut repaired = Vec::new();
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let velocity = |a: [f64; 2], b: [f64; 2], dt: f64| [(b[0] - a[0]) / dt, (b[1] - a[1]) / dt];
    let project = |p: [f64; 2], v: [f64; 2], t: f64| [p[0] + v[0] * t, p[1] + v[1] * t];
    for right in 12..points.len().saturating_sub(4) {
        let (Some(sticky), Some(end), Some(last)) =
            (raw[right - 1], points[right], points[right + 4])
        else {
            continue;
        };
        let jump = end[0] - sticky[0];
        let outgoing = velocity(end, last, 4.0);
        if jump.abs() < 0.025
            || jump.abs() > 0.085
            || outgoing[1] > -0.003
            || outgoing[0].abs() > 0.004
            || outgoing[0].hypot(outgoing[1]) > max_step
            || (right..=right + 4)
                .any(|i| synthetic[i] || points[i].is_none() || points[i] != raw[i])
            || scores[right..=right + 4]
                .iter()
                .filter(|&&s| s >= 0.35)
                .count()
                < 3
            || (right..=right + 4).any(|i| {
                distance(
                    points[i].unwrap(),
                    project(end, outgoing, (i - right) as f64),
                ) > 0.013
            })
        {
            continue;
        }
        let mut best: Option<(f64, usize, Vec<[f64; 2]>)> = None;
        let first = right.saturating_sub(settings.max_gap_frames + 1).max(7);
        for left in first..right - 5 {
            let Some(begin) = points[left] else { continue };
            if synthetic[left] || points[left] != raw[left] || distance(begin, sticky) > 0.024 {
                continue;
            }
            let island = &raw[left + 1..right];
            let count = island.iter().flatten().count();
            if count < 5
                || count * 4 < island.len() * 3
                || island
                    .iter()
                    .flatten()
                    .any(|p| (p[0] - sticky[0]).abs() > 0.009)
                || scores[left + 1..right].iter().any(|&s| s >= 0.6)
                || scores[left + 1..right]
                    .iter()
                    .filter(|&&s| s < 0.35)
                    .count()
                    * 2
                    < count
                || island
                    .windows(2)
                    .filter(|pair| {
                        pair[0]
                            .zip(pair[1])
                            .is_some_and(|(a, b)| distance(a, b) <= 0.004)
                    })
                    .count()
                    < 2
            {
                continue;
            }
            let Some(prior) = (left - 6..=left - 3)
                .rev()
                .find(|&i| !synthetic[i] && points[i].is_some() && points[i] == raw[i])
            else {
                continue;
            };
            let incoming = velocity(points[prior].unwrap(), begin, (left - prior) as f64);
            let support = (left - 7..=left)
                .filter(|&i| {
                    !synthetic[i]
                        && points[i].zip(raw[i]).is_some_and(|(p, r)| {
                            p == r
                                && (p[0] - project(begin, incoming, i as f64 - left as f64)[0])
                                    .abs()
                                    <= 0.012
                        })
                })
                .count();
            if support < 4
                || incoming[0] * jump <= 0.0
                || incoming[0].abs() < 0.0025
                || incoming[1] < 0.001
                || incoming[0].hypot(incoming[1]) > max_step
            {
                continue;
            }
            for impact in left + 3..=right - 2 {
                let elapsed = (impact - left) as f64;
                let remaining = (right - impact) as f64;
                let a = project(begin, incoming, elapsed);
                let b = project(end, outgoing, -remaining);
                let error = distance(a, b);
                if error > 0.022 {
                    continue;
                }
                let joint = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
                let v_in = velocity(begin, joint, elapsed);
                let v_out = velocity(joint, end, remaining);
                if !valid_point(joint)
                    || joint[1] - begin[1] < 0.010
                    || joint[1] - end[1] < 0.010
                    || v_in[0] * jump <= 0.0
                    || v_in[1] <= 0.0
                    || v_out[1] >= -0.003
                    || v_in[0].hypot(v_in[1]) > max_step
                    || v_out[0].hypot(v_out[1]) > max_step
                    || distance(v_out, outgoing) > 0.008
                    || distance(v_in, incoming) > 0.006
                {
                    continue;
                }
                let estimates = (left + 1..right)
                    .map(|i| {
                        if i <= impact {
                            project(begin, v_in, (i - left) as f64)
                        } else {
                            project(joint, v_out, (i - impact) as f64)
                        }
                    })
                    .collect::<Vec<_>>();
                if estimates.iter().any(|&p| !valid_point(p))
                    || island
                        .iter()
                        .zip(&estimates)
                        .filter(|(p, q)| p.is_some_and(|p| distance(p, **q) > 0.015))
                        .count()
                        < 3
                {
                    continue;
                }
                let cost = error + 2.0 * distance(v_in, incoming) + 2.0 * distance(v_out, outgoing);
                if best.as_ref().is_none_or(|(old, _, _)| cost < *old) {
                    best = Some((cost, left, estimates));
                }
            }
        }
        if let Some((_, left, estimates)) = best {
            for (offset, estimate) in estimates.into_iter().enumerate() {
                let i = left + 1 + offset;
                if points[i].is_none_or(|p| distance(p, estimate) > 0.002) {
                    points[i] = Some(estimate);
                    synthetic[i] = true;
                    if raw[i].is_some() {
                        repaired.push(i);
                    }
                }
            }
        }
    }
    repaired
}

fn repair_lateral_sampling_steps(
    points: &mut [Option<[f64; 2]>],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    let mut repaired = Vec::new();
    if settings.max_gap_frames < 5 {
        return repaired;
    }
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let mut estimates = Vec::new();
    for boundary in 7..points.len().saturating_sub(7) {
        let (Some(a), Some(b)) = (points[boundary - 1], points[boundary]) else {
            continue;
        };
        let jump = b[0] - a[0];
        let i = if synthetic[boundary - 1] && !synthetic[boundary] {
            boundary - 1
        } else {
            boundary
        };
        if i < 7
            || jump.abs() < 0.025
            || (b[1] - a[1]).abs() > 0.02
            || points[i - 7..=i + 7].iter().any(Option::is_none)
        {
            continue;
        }
        let fit_side = |start: usize| {
            let first = points[start]?;
            let last = points[start + 4]?;
            let v = [(last[0] - first[0]) / 4., (last[1] - first[1]) / 4.];
            if v[0] * jump <= 0.
                || v[0].abs() * 3. > jump.abs()
                || v[0].hypot(v[1]) > max_step
                || synthetic[start..=start + 4].iter().filter(|&&s| s).count() > 2
            {
                return None;
            }
            let project = |t: f64| [first[0] + v[0] * t, first[1] + v[1] * t];
            for k in 1..4 {
                if distance(points[start + k]?, project(k as f64)) > 0.012 {
                    return None;
                }
            }
            Some((v, project(i as f64 - start as f64)))
        };
        let (Some((incoming, left)), Some((outgoing, right))) = (fit_side(i - 7), fit_side(i + 3))
        else {
            continue;
        };
        let rebound = incoming[1] >= 0.001 && outgoing[1] <= -0.003;
        let uninterrupted = synthetic[i]
            && (incoming[0] - outgoing[0]).abs() <= 0.003
            && (incoming[1] - outgoing[1]).abs() <= 0.003;
        if distance(left, right) > 0.016 || !(rebound || uninterrupted) {
            continue;
        }
        let start = points[i - 3].unwrap();
        let end = points[i + 3].unwrap();
        let center = if rebound {
            [(left[0] + right[0]) * 0.5, (left[1] + right[1]) * 0.5]
        } else {
            [(start[0] + end[0]) * 0.5, (start[1] + end[1]) * 0.5]
        };
        if !valid_point(center)
            || (center[0] - start[0]) * jump <= 0.
            || (end[0] - center[0]) * jump <= 0.
            || (rebound && center[1] <= start[1].max(end[1]))
            || distance(start, center).max(distance(end, center)) > 3. * max_step
        {
            continue;
        }
        let path: [_; 5] = std::array::from_fn(|k| {
            let edge = if k < 2 { start } else { end };
            let t = k.abs_diff(2) as f64 / 3.;
            [
                center[0] + (edge[0] - center[0]) * t,
                center[1] + (edge[1] - center[1]) * t,
            ]
        });
        if path
            .iter()
            .enumerate()
            .any(|(k, &p)| distance(p, points[i - 2 + k].unwrap()) > 0.03)
        {
            continue;
        }
        estimates.push((i, path));
    }
    for (i, path) in estimates {
        let before = synthetic[..i - 2].iter().rev().take_while(|&&s| s).count();
        let after = synthetic[i + 3..].iter().take_while(|&&s| s).count();
        if before + path.len() + after > settings.max_gap_frames
            || repaired.last().is_some_and(|&last| last >= i - 3)
        {
            continue;
        }
        for (k, p) in path.into_iter().enumerate() {
            let frame = i - 2 + k;
            if points[frame] == Some(p) {
                continue;
            }
            points[frame] = Some(p);
            synthetic[frame] = true;
            repaired.push(frame);
        }
    }
    repaired
}

fn projected_flight_fit(
    points: &[Option<[f64; 2]>],
    synthetic: &[bool],
    max_step: f64,
) -> Option<[[f64; 2]; 3]> {
    const RADIUS: usize = 7;
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let first = points[0]?;
    let last = points[2 * RADIUS]?;
    if distance(first, last) < 0.025 || points.iter().any(Option::is_none) {
        return None;
    }
    let observed = synthetic.iter().filter(|&&v| !v).count();
    if observed < 11
        || synthetic[..RADIUS].iter().filter(|&&v| !v).count() < 4
        || synthetic[RADIUS + 1..].iter().filter(|&&v| !v).count() < 4
    {
        return None;
    }
    let fit = fit_projected_quadratic(points.iter().zip(synthetic).enumerate().filter_map(
        |(i, (&point, &inferred))| {
            point
                .filter(|_| !inferred)
                .map(|p| (i as f64 - RADIUS as f64, p))
        },
    ))?;
    let acceleration = [2.0 * fit[2][0], 2.0 * fit[2][1]];
    if acceleration[0].abs() > 0.0015 || !(-0.0004..=0.004).contains(&acceleration[1]) {
        return None;
    }
    let mut errors = 0.0;
    let mut deviations = 0;
    let mut prior = None;
    for (i, &p) in points.iter().enumerate() {
        let estimate = evaluate_projected_flight(fit, i as f64 - RADIUS as f64);
        if !valid_point(estimate) || prior.is_some_and(|p| distance(p, estimate) > max_step) {
            return None;
        }
        prior = Some(estimate);
        if synthetic[i] {
            continue;
        }
        let error = distance(p?, estimate);
        if error > 0.035 {
            return None;
        }
        errors += error * error;
        deviations += usize::from(error > 0.006);
    }
    if deviations < 4 || (errors / observed as f64).sqrt() > 0.016 {
        return None;
    }
    let mut noise = 0;
    for triple in points.windows(3) {
        let (a, b, c) = (triple[0]?, triple[1]?, triple[2]?);
        noise += usize::from((a[0] - 2.0 * b[0] + c[0]).hypot(a[1] - 2.0 * b[1] + c[1]) > 0.009);
    }
    if noise < 3 {
        return None;
    }
    for i in 4..points.len() - 4 {
        if synthetic[i - 4..=i + 4].iter().any(|&v| v) {
            continue;
        }
        let a = points[i - 4]?;
        let b = points[i]?;
        let c = points[i + 4]?;
        let incoming = [(b[0] - a[0]) / 4.0, (b[1] - a[1]) / 4.0];
        let outgoing = [(c[0] - b[0]) / 4.0, (c[1] - b[1]) / 4.0];
        let change = [
            outgoing[0] - incoming[0] - 4.0 * acceleration[0],
            outgoing[1] - incoming[1] - 4.0 * acceleration[1],
        ];
        if change[0].hypot(change[1]) <= 0.014 {
            continue;
        }
        let coherent = (i - 4..=i + 4).all(|j| {
            let t = j as f64 - i as f64;
            let v = if j <= i { incoming } else { outgoing };
            points[j].is_some_and(|p| distance(p, [b[0] + t * v[0], b[1] + t * v[1]]) < 0.006)
        });
        if coherent {
            return None;
        }
    }
    Some(fit)
}

fn fit_projected_quadratic(
    observations: impl Iterator<Item = (f64, [f64; 2])>,
) -> Option<[[f64; 2]; 3]> {
    weighted_quadratic(observations.map(|(t, p)| (t, p, 1.0)))
}

fn weighted_quadratic(
    observations: impl Iterator<Item = (f64, [f64; 2], f64)>,
) -> Option<[[f64; 2]; 3]> {
    let mut system = [[0.0; 5]; 3];
    for (t, p, weight) in observations {
        let basis = [1.0, t, t * t];
        for (row, &v) in system.iter_mut().zip(&basis) {
            let v = v * weight;
            for (slot, &b) in row[..3].iter_mut().zip(&basis) {
                *slot += v * b;
            }
            row[3] += v * p[0];
            row[4] += v * p[1];
        }
    }
    for i in 0..3 {
        let pivot = (i..3).max_by(|&a, &b| system[a][i].abs().total_cmp(&system[b][i].abs()))?;
        system.swap(i, pivot);
        let divisor = system[i][i];
        if divisor.abs() < 1e-9 {
            return None;
        }
        for v in &mut system[i] {
            *v /= divisor;
        }
        let row = system[i];
        for (j, other) in system.iter_mut().enumerate() {
            if i != j {
                let factor = other[i];
                for (value, coefficient) in other.iter_mut().zip(row) {
                    *value -= factor * coefficient;
                }
            }
        }
    }
    Some(system.map(|row| [row[3], row[4]]))
}

fn evaluate_projected_flight(fit: [[f64; 2]; 3], t: f64) -> [f64; 2] {
    [
        fit[0][0] + t * (fit[1][0] + t * fit[2][0]),
        fit[0][1] + t * (fit[1][1] + t * fit[2][1]),
    ]
}

fn projected_flight_boundaries(points: &[Option<[f64; 2]>]) -> Vec<bool> {
    let mut protected = vec![false; points.len()];
    let mean = |group: &[Option<[f64; 2]>]| {
        let mut sum = [0.0; 2];
        let mut count = 0;
        for &[x, y] in group.iter().flatten() {
            sum[0] += x;
            sum[1] += y;
            count += 1;
        }
        (count == group.len()).then_some([sum[0] / count as f64, sum[1] / count as f64])
    };
    let velocity = |a: [f64; 2], b: [f64; 2]| [(b[0] - a[0]) / 3.0, (b[1] - a[1]) / 3.0];
    for i in 6..points.len().saturating_sub(6) {
        let Some((a, b, c, d)) = mean(&points[i - 6..i - 3])
            .zip(mean(&points[i - 3..i]))
            .zip(mean(&points[i + 1..i + 4]))
            .zip(mean(&points[i + 4..=i + 6]))
            .map(|(((a, b), c), d)| (a, b, c, d))
        else {
            continue;
        };
        let incoming = velocity(a, b);
        let outgoing = velocity(c, d);
        let change = [outgoing[0] - incoming[0], outgoing[1] - incoming[1]];
        let reverse_vertical = incoming[1] > 0.0025 && outgoing[1] < -0.0025 && change[1] < -0.008;
        let reverse_lateral = incoming[0] * outgoing[0] < 0.0
            && incoming[0].abs().min(outgoing[0].abs()) > 0.0025
            && change[0].abs() > 0.008;
        let dot = incoming[0] * outgoing[0] + incoming[1] * outgoing[1];
        let turn = dot < 0.64 * incoming[0].hypot(incoming[1]) * outgoing[0].hypot(outgoing[1])
            && change[0].hypot(change[1]) > 0.012
            && (change[0].abs() > 0.010 || change[1] < -0.009);
        if reverse_vertical || reverse_lateral || turn {
            protected[i - 4..=i + 4].fill(true);
        }
    }
    protected
}

fn repair_noisy_free_flights(
    points: &mut [Option<[f64; 2]>],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    const RADIUS: usize = 7;
    const BLEND: usize = 3;
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let protected = projected_flight_boundaries(points);
    let fits = (RADIUS..points.len().saturating_sub(RADIUS))
        .filter(|&i| !protected[i])
        .filter_map(|i| {
            projected_flight_fit(
                &points[i - RADIUS..=i + RADIUS],
                &synthetic[i - RADIUS..=i + RADIUS],
                max_step,
            )
            .map(|fit| (i, fit))
        })
        .collect::<Vec<_>>();
    let mut repaired = Vec::new();
    let mut lo = 0;
    for &(i, _) in &fits {
        while fits[lo].0 < i.saturating_sub(BLEND) {
            lo += 1;
        }
        let mut sum = [0.0; 2];
        let mut weight = 0.0;
        for &(j, candidate) in fits[lo..].iter().take_while(|(j, _)| *j <= i + BLEND) {
            let w = (BLEND + 1 - i.abs_diff(j)) as f64;
            let p = evaluate_projected_flight(candidate, i as f64 - j as f64);
            sum[0] += w * p[0];
            sum[1] += w * p[1];
            weight += w;
        }
        let estimate = [sum[0] / weight, sum[1] / weight];
        let Some(old) = points[i] else { continue };
        let movement = (estimate[0] - old[0]).hypot(estimate[1] - old[1]);
        if !valid_point(estimate) || !(0.003..=0.035).contains(&movement) {
            continue;
        }
        repaired.push(i);
        points[i] = Some(estimate);
        synthetic[i] = true;
    }
    repaired
}

fn repair_interpolated_apexes(
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    const SUPPORT: usize = 5;
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let mut repaired = Vec::new();
    let mut previous = None;
    for right in 0..points.len() {
        let reliable = |i: usize| points[i].is_some() && !synthetic[i] && scores[i] >= 0.35;
        if !reliable(right) {
            continue;
        }
        let Some(left) = previous.replace(right) else {
            continue;
        };
        if !(2..=settings.max_gap_frames.min(12)).contains(&(right - left - 1))
            || left + 1 < SUPPORT
            || right + SUPPORT > points.len()
            || !(left + 1..right).any(|i| synthetic[i])
            || points[left + 1..right].iter().any(Option::is_none)
        {
            continue;
        }
        let support = (left + 1 - SUPPORT..=left).chain(right..right + SUPPORT);
        if !support.clone().all(reliable) {
            continue;
        }
        let time = |i: usize| i as f64 - left as f64;
        let Some(fit) =
            fit_projected_quadratic(support.clone().map(|i| (time(i), points[i].unwrap())))
        else {
            continue;
        };
        let estimate = |i| evaluate_projected_flight(fit, time(i));
        let span = time(right);
        let y_curve = fit[2][1];
        if !(0.00015..=0.00125).contains(&y_curve)
            || fit[2][0].abs() > 0.0005
            || !(0.0..=span).contains(&(-fit[1][1] / (2.0 * y_curve)))
            || support
                .clone()
                .any(|i| distance(points[i].unwrap(), estimate(i)) > 0.0045)
        {
            continue;
        }
        let begin = points[left].unwrap();
        let end = points[right].unwrap();
        let a = estimate(left);
        let b = estimate(right);
        let fitted = |i| {
            let p = estimate(i);
            let u = time(i) / span;
            std::array::from_fn(|axis| {
                p[axis] + (1.0 - u) * (begin[axis] - a[axis]) + u * (end[axis] - b[axis])
            })
        };
        let apex = -(fit[1][1] + ((end[1] - b[1]) - (begin[1] - a[1])) / span) / (2.0 * y_curve);
        if !(0.0..=span).contains(&apex)
            || !(left + 1..right).any(|i| distance(points[i].unwrap(), fitted(i)) > 0.006)
            || (left + 1..=right).any(|i| {
                let p = fitted(i);
                !valid_point(p)
                    || distance(fitted(i - 1), p) > max_step
                    || distance(points[i].unwrap(), p) > if synthetic[i] { 0.045 } else { 0.025 }
            })
        {
            continue;
        }
        for i in left + 1..right {
            points[i] = Some(fitted(i));
            synthetic[i] = true;
            repaired.push(i);
        }
    }
    repaired
}

fn repair_jittered_apexes(
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    synthetic: &mut [bool],
    gap_repairs: &[usize],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    let mut protected = projected_flight_boundaries(points);
    for i in 8..points.len().saturating_sub(8) {
        let Some((before, after)) = points[i - 8].zip(points[i + 8]) else {
            continue;
        };
        let peak = points[i - 2..=i + 2]
            .iter()
            .flatten()
            .map(|p| p[1])
            .fold(0.0, f64::max);
        if peak - before[1] > 0.010 && peak - after[1] > 0.023 {
            protected[i.saturating_sub(10)..=i + 4].fill(true);
        }
        let Some((near_before, near_after)) = points[i - 3].zip(points[i + 3]) else {
            continue;
        };
        let entering = (near_before[0] - before[0]) / 5.0;
        let leaving = (after[0] - near_after[0]) / 5.0;
        if entering * leaving < 0.0 && entering.abs().min(leaving.abs()) > 0.0035 {
            protected[i.saturating_sub(13)..=i + 6].fill(true);
        }
    }
    for i in 1..points.len().saturating_sub(1) {
        if scores[i] >= 0.35 {
            continue;
        }
        let Some((before, current, after)) = points[i - 1]
            .zip(points[i])
            .zip(points[i + 1])
            .map(|((before, current), after)| (before, current, after))
        else {
            continue;
        };
        if before[1].min(after[1]) - current[1] > 0.010 && (before[1] - after[1]).abs() < 0.008 {
            protected[i] = false;
        }
    }
    for &frame in gap_repairs {
        let start = frame.saturating_sub(20);
        let end = (frame + 21).min(points.len());
        protected[start..end].fill(true);
    }
    let uncertain = (0..points.len())
        .map(|i| synthetic[i] || scores[i] < 0.35)
        .collect::<Vec<_>>();
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let mut candidates = Vec::new();
    for radius in [7, 9, 11, 13, 16] {
        for (start, window) in points.windows(2 * radius + 1).enumerate() {
            let context = start.saturating_sub(3)..(start + window.len() + 3).min(points.len());
            if !context.clone().any(|i| synthetic[i])
                || !context
                    .clone()
                    .any(|i| scores[i] < 0.35 && points[i].is_some())
            {
                continue;
            }
            let erratic = points[context.clone()].windows(3).any(|p| {
                let Some((a, b, c)) = p[0].zip(p[1]).zip(p[2]).map(|((a, b), c)| (a, b, c)) else {
                    return false;
                };
                (b[1] - a[1]).min(b[1] - c[1]) > 0.0025
            });
            if !erratic && !synthetic[context].windows(6).any(|v| v.iter().all(|&b| b)) {
                continue;
            }
            if synthetic[start + window.len() - 1]
                || window.iter().any(Option::is_none)
                || !uncertain[start..start + window.len()].iter().any(|&v| v)
            {
                continue;
            }
            if let Some((cost, path)) = fit_jittered_apex(
                window,
                &protected[start..start + window.len()],
                &synthetic[start..start + window.len()],
                max_step,
            ) {
                let end = start + path.len() - 1;
                let start_rise = (start.saturating_sub(4).max(2)..start + 2).any(|i| {
                    points[i - 2]
                        .zip(points[i])
                        .is_some_and(|(a, b)| a[1] - b[1] > 0.027)
                });
                let late_loss = points
                    .get(end + 1..end + 4)
                    .is_some_and(|tail| tail.iter().any(Option::is_none))
                    && window[window.len() - 6..]
                        .windows(2)
                        .any(|p| p[1].unwrap()[1] - p[0].unwrap()[1] > 0.020);
                if start_rise || late_loss {
                    continue;
                }
                let continuous = |i: usize, step: usize| {
                    let before = |i: usize| points.get(i).copied().flatten();
                    let after = |i: usize| {
                        if (start..=end).contains(&i) {
                            Some(path[i - start])
                        } else {
                            before(i)
                        }
                    };
                    let curvature = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| {
                        (a[0] - 2.0 * b[0] + c[0]).hypot(a[1] - 2.0 * b[1] + c[1]) / step as f64
                    };
                    let left = i - step;
                    let right = i + step;
                    let Some((a, b, c)) = before(left)
                        .zip(before(i))
                        .zip(before(right))
                        .map(|((a, b), c)| (a, b, c))
                    else {
                        return true;
                    };
                    let old = curvature(a, b, c);
                    let new = curvature(
                        after(left).unwrap(),
                        after(i).unwrap(),
                        after(right).unwrap(),
                    );
                    new <= (old + 0.0025).max(0.009)
                };
                if [2, 4].into_iter().any(|step| {
                    ((start.saturating_sub(step)).max(step)..=end + step)
                        .any(|i| !continuous(i, step))
                }) {
                    continue;
                }
                let join_error = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| {
                    (a[0] - 2.0 * b[0] + c[0]).hypot(a[1] - 2.0 * b[1] + c[1]) / 3.0
                };
                let right = points.get(end + 3).copied().flatten().map_or(0.0, |after| {
                    join_error(path[path.len() - 4], path[path.len() - 1], after)
                });
                let left = start
                    .checked_sub(3)
                    .and_then(|i| points[i])
                    .map_or(0.0, |before| join_error(before, path[0], path[3]));
                let mut continuation = (end + 1..(end + 8).min(points.len()))
                    .filter(|&i| !synthetic[i] && !protected[i] && scores[i] >= 0.45)
                    .filter_map(|i| {
                        let observed = points[i]?;
                        let p = path[path.len() - 1];
                        let before = path[path.len() - 4];
                        let t = (i - end) as f64 / 3.0;
                        Some(
                            (observed[0] - p[0] - t * (p[0] - before[0]))
                                .hypot(observed[1] - p[1] - t * (p[1] - before[1])),
                        )
                    })
                    .take(2);
                let continuation = continuation
                    .next()
                    .zip(continuation.next())
                    .map_or(0.0, |(a, b)| (a + b) * 0.5);
                candidates.push((
                    cost + 0.6 * (left + right) + 1.0 * continuation,
                    start,
                    path,
                ));
            }
        }
    }
    candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut covered = vec![false; points.len()];
    let mut repaired = Vec::new();
    for (_, start, mut path) in candidates {
        let span = start..start + path.len();
        if covered[span.clone()].iter().any(|&v| v) {
            continue;
        }
        preserve_fast_apex_entry(points, start, &mut path);
        covered[span].fill(true);
        let last = path.len() - 1;
        for (offset, p) in path.into_iter().enumerate().take(last).skip(1) {
            let frame = start + offset;
            if points[frame] != Some(p) {
                points[frame] = Some(p);
                synthetic[frame] = true;
                repaired.push(frame);
            }
        }
    }
    repaired
}

fn preserve_fast_apex_entry(points: &[Option<[f64; 2]>], start: usize, path: &mut [[f64; 2]]) {
    const BLEND_FRAMES: usize = 6;
    let Some(entry) = path
        .iter()
        .enumerate()
        .position(|(i, &point)| points[start + i] != Some(point))
    else {
        return;
    };
    let frame = start + entry;
    let Some(before) = frame.checked_sub(4).and_then(|i| points[i]) else {
        return;
    };
    let first = points[frame].unwrap();
    let rise = before[1] - first[1];
    let lateral = (before[0] - first[0]).abs();
    let correction = (path[entry][0] - first[0]).hypot(path[entry][1] - first[1]);
    if rise <= 0.026_f64.max(2.0 * lateral) || correction >= 0.005 {
        return;
    }
    for (offset, point) in path[entry..].iter_mut().take(BLEND_FRAMES).enumerate() {
        let original = points[frame + offset].unwrap();
        let t = offset as f64 / BLEND_FRAMES as f64;
        let weight = t * t * (3.0 - 2.0 * t);
        *point =
            std::array::from_fn(|axis| original[axis] + weight * (point[axis] - original[axis]));
    }
}

fn fit_jittered_apex(
    window: &[Option<[f64; 2]>],
    protected: &[bool],
    synthetic: &[bool],
    max_step: f64,
) -> Option<(f64, Vec<[f64; 2]>)> {
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let first = window[0]?;
    let last = *window.last()?.as_ref()?;
    let lowest_y = window.iter().flatten().map(|p| p[1]).fold(1.0, f64::min);
    if first[1].max(last[1]) - lowest_y < 0.013
        || !window.windows(3).any(|p| {
            let [a, b, c] = [p[0].unwrap(), p[1].unwrap(), p[2].unwrap()];
            distance([a[0] + c[0], a[1] + c[1]], [2.0 * b[0], 2.0 * b[1]]) > 0.008
        })
    {
        return None;
    }
    let radius = window.len() / 2;
    let time = |i| i as f64 - radius as f64;
    let mut observations = window
        .iter()
        .enumerate()
        .map(|(i, point)| (time(i), point.unwrap()))
        .collect::<Vec<_>>();
    let mut fit = fit_projected_quadratic(observations.iter().copied())?;
    for _ in 0..2 {
        observations.sort_by(|a, b| {
            distance(a.1, evaluate_projected_flight(fit, a.0))
                .total_cmp(&distance(b.1, evaluate_projected_flight(fit, b.0)))
        });
        let retained = observations.len() - observations.len() / 5;
        fit = fit_projected_quadratic(observations[..retained].iter().copied())?;
    }
    let limit = (radius - 3) as f64;
    let apex_time = -fit[1][1] / (2.0 * fit[2][1]);
    let apex_y = evaluate_projected_flight(fit, apex_time)[1];
    if !(0.00014..=0.0015).contains(&fit[2][1])
        || fit[2][0].abs() > 0.00075
        || !(-limit..=limit).contains(&apex_time)
        || first[1].min(last[1]) - apex_y < 0.0015
    {
        return None;
    }
    let center = (apex_time + radius as f64).round() as usize;
    let local = center.saturating_sub(7)..(center + 8).min(window.len());
    let reversal = window[local.clone()].windows(3).any(|p| {
        let [a, b, c] = [p[0].unwrap(), p[1].unwrap(), p[2].unwrap()];
        (b[1] - a[1]).min(b[1] - c[1]) > 0.0025 || (a[0] - 2.0 * b[0] + c[0]).abs() > 0.006
    });
    if !reversal && !synthetic[local].windows(5).any(|v| v.iter().all(|&b| b)) {
        return None;
    }
    let estimate = |i| evaluate_projected_flight(fit, time(i));
    let residuals = window
        .iter()
        .enumerate()
        .map(|(i, point)| distance(point.unwrap(), estimate(i)))
        .collect::<Vec<_>>();
    let end = window.len() - 1;
    let edge_error = residuals[..3]
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min)
        .max(
            residuals[end - 2..]
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min),
        );
    let mut sorted = residuals.clone();
    sorted.sort_unstable_by(f64::total_cmp);
    if edge_error > 0.009
        || sorted[3 * end / 4] > 0.011
        || sorted[end] > 0.045
        || residuals[0].max(residuals[end]) > 0.021
        || !residuals[2..end - 1].iter().any(|&v| v > 0.006)
    {
        return None;
    }
    let path: Vec<_> = window
        .iter()
        .enumerate()
        .map(|(i, point)| {
            let observed = point.unwrap();
            let fitted = estimate(i);
            let weight = if protected[i] {
                0.0
            } else {
                {
                    let t = i.min(end - i).min(3) as f64 / 3.0;
                    t * t * (3.0 - 2.0 * t)
                }
            };
            std::array::from_fn(|axis| observed[axis] + weight * (fitted[axis] - observed[axis]))
        })
        .collect();
    if path.iter().any(|&p| !valid_point(p))
        || path.windows(2).any(|p| distance(p[0], p[1]) > max_step)
    {
        return None;
    }
    let cost = sorted[2 * end / 3] + 0.5 * edge_error - radius as f64 * 0.00024;
    Some((cost, path))
}

fn restore_supported_apex_gaps(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    settings: BallStabilizerSettings,
) {
    let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let max_step = settings.max_step_fraction.min(0.05);
    let max_link = (settings.max_gap_frames + 1).min(5);
    let mut previous = None;
    for right in 0..points.len() {
        let Some(end) = points[right] else { continue };
        let left = previous.replace(right);
        let Some(left) = left else { continue };
        let span = right - left;
        if !(8..=4 * settings.max_gap_frames + 1).contains(&span) {
            continue;
        }
        let begin = points[left].unwrap();
        let candidates = &raw[left..=right];
        let mut path = vec![None; span + 1];
        path[0] = Some((1usize, 0.0f64, 0usize));
        for i in 1..=span {
            let Some(point) = candidates[i] else { continue };
            if i == span && point != end {
                continue;
            }
            for j in i.saturating_sub(max_link)..i {
                let Some((count, cost, _)) = path[j] else {
                    continue;
                };
                let prev = if j == 0 {
                    begin
                } else {
                    candidates[j].unwrap()
                };
                let elapsed = (i - j) as f64;
                let displacement = distance(prev, point);
                if displacement > max_step * elapsed {
                    continue;
                }
                let candidate = (count + 1, cost + displacement.powi(2) / elapsed, j);
                if path[i].is_none_or(|(n, c, _)| {
                    candidate.0 > n || (candidate.0 == n && candidate.1 < c)
                }) {
                    path[i] = Some(candidate);
                }
            }
        }
        let Some((count, _, _)) = path[span] else {
            continue;
        };
        if count * 4 < (span + 1) * 3 {
            continue;
        }
        let mut chain = Vec::with_capacity(count);
        let mut cursor = span;
        while cursor > 0 {
            chain.push((cursor, candidates[cursor].unwrap()));
            cursor = path[cursor].unwrap().2;
        }
        chain.push((0, begin));
        chain.reverse();
        let Some((apex_index, &(apex, top))) = chain
            .iter()
            .enumerate()
            .min_by(|a, b| a.1 .1[1].total_cmp(&b.1 .1[1]))
        else {
            continue;
        };
        if apex < 4
            || span - apex < 4
            || begin[1] - top[1] < 0.02
            || end[1] - top[1] < 0.02
            || chain[..apex_index]
                .iter()
                .filter(|(i, p)| {
                    apex - i <= 6
                        && distance(*p, top) <= 0.025
                        && (p[1] - top[1]) <= 0.015
                        && begin[1].min(end[1]) - p[1] >= 0.012
                })
                .count()
                < 2
            || chain[apex_index + 1..]
                .iter()
                .filter(|(i, p)| {
                    i - apex <= 6
                        && distance(*p, top) <= 0.025
                        && (p[1] - top[1]) <= 0.015
                        && begin[1].min(end[1]) - p[1] >= 0.012
                })
                .count()
                < 2
        {
            continue;
        }
        let wrong_way = |part: &[(usize, [f64; 2])], direction: f64| {
            part.windows(2)
                .map(|w| ((w[0].1[1] - w[1].1[1]) * direction).max(0.0))
                .sum::<f64>()
        };
        if wrong_way(&chain[..=apex_index], -1.0) > 0.03 + (begin[1] - top[1]) * 0.5
            || wrong_way(&chain[apex_index..], 1.0) > 0.03 + (end[1] - top[1]) * 0.5
        {
            continue;
        }
        for (i, point) in chain.into_iter().skip(1).take(count - 2) {
            points[left + i] = Some(point);
        }
    }
}
mod flight_estimation;
const FLIGHT_FIT_WINDOW: usize = 15;

fn finish_ball_motion(
    mut motion: StabilizedBallMotion,
    raw: &[Option<[f64; 2]>],
    scores: &[f32],
    settings: BallStabilizerSettings,
) -> Result<StabilizedBallMotion, &'static str> {
    let frames = raw.len();
    let mut unobserved = 0;
    for (frame, sample) in raw.iter().enumerate() {
        if sample.is_some() {
            unobserved = 0;
            continue;
        }
        unobserved += 1;
        if unobserved == settings.max_gap_frames + 1 {
            let gap = frame - settings.max_gap_frames..=frame;
            motion.points[gap.clone()].fill(None);
            motion.interpolated[gap].fill(false);
        } else if unobserved > settings.max_gap_frames {
            motion.points[frame] = None;
            motion.interpolated[frame] = false;
        }
    }
    let mut intervals = Vec::new();
    let mut start = 0;
    let mut cursor = 0;
    while cursor < frames {
        if motion.points[cursor].is_some() {
            cursor += 1;
            continue;
        }
        let gap = cursor;
        let mut missing = 0;
        let mut longest = 0;
        while cursor < frames && motion.points[cursor].is_none() {
            missing = if raw[cursor].is_none() {
                missing + 1
            } else {
                0
            };
            longest = longest.max(missing);
            cursor += 1;
        }
        if gap == 0
            || cursor == frames
            || longest > settings.max_gap_frames
            || !flight_estimation::estimate_gap(&mut motion, raw, scores, gap - 1, cursor, settings)
        {
            if gap > start {
                intervals.push((start as u64, gap as u64 - 1));
            }
            start = cursor;
        }
    }
    if start < frames {
        intervals.push((start as u64, frames as u64 - 1));
    }
    motion
        .flight_refined_frames
        .retain(|&i| motion.interpolated[i]);
    motion.flight_refined_frames.sort_unstable();
    motion.flight_refined_frames.dedup();
    motion.complete_segment_gaps(&intervals, settings)?;
    restore_rising_prefix(raw, &mut motion, settings.max_step_fraction);
    Ok(motion)
}

pub fn stabilize_ball_motion(
    samples: &[ScoredBallSample],
    frames: usize,
    requested: BallStabilizerSettings,
) -> Result<StabilizedBallMotion, &'static str> {
    requested.validate()?;
    if frames == 0 || frames > 48 * 3600 * 30 {
        return Err("Invalid Ball Stabilizer frame count");
    }
    let settings = BallStabilizerSettings {
        max_gap_frames: FLIGHT_FIT_WINDOW,
        ..requested
    };
    let mut points = vec![None; frames];
    let mut scores = vec![f32::NEG_INFINITY; frames];
    let blended = flight_estimation::select_observations(samples, &mut points, &mut scores)?;
    let confidence_frames = points.iter().filter(|p| p.is_some()).count();
    let raw_points = points.clone();
    let mut rejected_frames = reject_preexisting_remote_ball(
        &points,
        settings.max_step_fraction,
        settings.max_gap_frames,
    );
    for &index in &rejected_frames {
        points[index] = None;
    }
    rejected_frames.extend(reject_recurring_static_hotspots(
        &points,
        settings.max_step_fraction,
    ));
    for &index in &rejected_frames {
        points[index] = None;
    }
    for index in 0..frames {
        let Some(point) = points[index] else {
            continue;
        };
        let start = index.saturating_sub(4);
        let end = (index + 5).min(frames);
        let mut support = 0;
        for (neighbor, &candidate) in points.iter().enumerate().take(end).skip(start) {
            if neighbor == index {
                continue;
            }
            if let Some(other) = candidate {
                let limit = settings.max_step_fraction * index.abs_diff(neighbor) as f64;
                if (point[0] - other[0]).hypot(point[1] - other[1]) <= limit {
                    support += 1;
                    if support == 2 {
                        break;
                    }
                }
            }
        }
        if support < 2 {
            rejected_frames.push(index);
        }
    }
    for &index in &rejected_frames {
        points[index] = None;
    }
    for index in reject_interleaved_outliers(&points, settings.max_step_fraction) {
        points[index] = None;
        rejected_frames.push(index);
    }
    let mut segments = Vec::<(usize, usize, usize)>::new();
    for index in 0..frames {
        if points[index].is_none() {
            continue;
        }
        if let Some(last) = segments.last_mut() {
            let gap = index - last.1;
            let prev = points[last.1].expect("segment end is observed");
            let current = points[index].expect("anchor is observed");
            if gap <= 4
                && (prev[0] - current[0]).hypot(prev[1] - current[1])
                    <= settings.max_step_fraction * gap as f64
            {
                last.1 = index;
                last.2 += 1;
                continue;
            }
        }
        segments.push((index, index, 1));
    }
    let mut rejected_islands = Vec::new();
    for triple in segments.windows(3) {
        let (_, before_end, before_count) = triple[0];
        let (island_start, island_end, island_count) = triple[1];
        let (after_start, _, after_count) = triple[2];
        if after_count < 4
            || island_count > 4
            || after_start - before_end > settings.max_gap_frames + 5
        {
            continue;
        }
        let before = points[before_end].expect("segment end is observed");
        let after = points[after_start].expect("segment start is observed");
        let island_first = points[island_start].expect("island start is observed");
        let island_last = points[island_end].expect("island end is observed");
        let bounded_static_island = before_count >= 1
            && (2..=4).contains(&island_count)
            && island_end - island_start <= 4
            && island_start - before_end <= 2
            && after_start - island_end <= 2
            && (before[0] - island_first[0]).hypot(before[1] - island_first[1])
                > settings.max_step_fraction * (island_start - before_end) as f64
            && (island_last[0] - after[0]).hypot(island_last[1] - after[1])
                > settings.max_step_fraction * (after_start - island_end) as f64
            && (island_first[0] - island_last[0]).hypot(island_first[1] - island_last[1])
                <= settings.max_step_fraction * 0.25;
        if (before_count >= 4 || bounded_static_island)
            && (before[0] - after[0]).hypot(before[1] - after[1])
                <= settings.max_step_fraction * (after_start - before_end) as f64
        {
            rejected_islands.push((island_start, island_end));
        }
    }
    for (island_start, island_end) in rejected_islands {
        for (index, slot) in points
            .iter_mut()
            .enumerate()
            .take(island_end + 1)
            .skip(island_start)
        {
            if slot.take().is_some() {
                rejected_frames.push(index);
            }
        }
    }
    reject_unsupported_weak_branches(&mut points, &scores, settings);
    reject_unlinked_motion(&raw_points, &mut points, settings);
    restore_supported_vertical_rebounds(&raw_points, &mut points, settings.max_step_fraction);
    let detour_repairs =
        restore_rebound_after_weak_detour(&raw_points, &mut points, &scores, settings);
    let weak_repairs = reject_weak_rebound_islands(&mut points, &scores, settings.max_gap_frames);
    reject_unsupported_weak_branches(&mut points, &scores, settings);
    let reception_repairs =
        recover_supported_reception_gaps(&raw_points, &mut points, &scores, settings);
    restore_supported_apex_gaps(&raw_points, &mut points, settings);
    restore_interrupted_launch(&raw_points, &mut points, &scores, settings);
    flight_estimation::reject_isolated_anchors(
        &mut points,
        &raw_points,
        settings.max_step_fraction,
    );

    let mut interpolated = interpolate_short_gaps_bounded(&mut points, settings.max_gap_frames);

    for (start, estimates) in weak_repairs {
        for (offset, point) in estimates.into_iter().enumerate() {
            points[start + offset] = Some(point);
            interpolated[start + offset] = true;
        }
    }
    for (frame, point) in detour_repairs {
        if points[frame].is_none() || interpolated[frame] {
            points[frame] = Some(point);
            interpolated[frame] = true;
        }
    }
    let mut flight_refined_frames = Vec::new();
    for (frame, point) in reception_repairs {
        flight_refined_frames.push(frame);
        points[frame] = Some(point);
        interpolated[frame] = true;
    }
    interpolate_stabilizer_rebounds(&mut points, &mut interpolated, settings.max_gap_frames);
    recover_single_flight_gaps(
        &raw_points,
        &mut points,
        &scores,
        &mut interpolated,
        settings,
    );
    recover_supported_contact_gaps(
        &raw_points,
        &mut points,
        &scores,
        &mut interpolated,
        settings,
    );
    fill_remaining_short_motion_gaps(&mut points, &mut interpolated, settings);
    recover_supported_transition_gaps(&raw_points, &mut points, &mut interpolated, settings);
    recover_upper_frame_flights(&mut points, &mut interpolated, settings);
    repair_noisy_rebound_observations(&mut points, &scores, &mut interpolated, settings);
    repair_lateral_sticky_receptions(
        &raw_points,
        &mut points,
        &scores,
        &mut interpolated,
        settings,
    );
    flight_refined_frames.extend(repair_noisy_free_flights(
        &mut points,
        &mut interpolated,
        settings,
    ));
    flight_refined_frames.extend(repair_lateral_sampling_steps(
        &mut points,
        &mut interpolated,
        settings,
    ));
    let gap_repairs = repair_interpolated_apexes(&mut points, &scores, &mut interpolated, settings);
    flight_refined_frames.extend(repair_jittered_apexes(
        &mut points,
        &scores,
        &mut interpolated,
        &gap_repairs,
        settings,
    ));
    flight_refined_frames.extend(flight_estimation::refine_inferred_flights(
        &raw_points,
        &mut points,
        &interpolated,
        settings,
    ));
    let estimated = flight_estimation::recover_flights(&raw_points, &mut points, &scores, settings);
    for &i in &estimated {
        interpolated[i] = true;
    }
    flight_refined_frames.extend(flight_estimation::smooth_flights(
        &raw_points,
        &scores,
        &mut points,
        &mut interpolated,
        settings,
    ));
    for i in blended {
        if points[i].is_some() {
            interpolated[i] = true;
            flight_refined_frames.push(i);
        }
    }
    restore_short_rebounds(&raw_points, &mut points, &mut interpolated, requested);
    flight_refined_frames.extend(estimated);
    flight_refined_frames.extend(gap_repairs);

    let rejected_frames: Vec<_> = raw_points
        .iter()
        .enumerate()
        .filter_map(|(i, raw)| {
            (raw.is_some() && (interpolated[i] || points[i].is_none())).then_some(i)
        })
        .collect();
    let observed_frames = confidence_frames - rejected_frames.len();
    finish_ball_motion(
        StabilizedBallMotion {
            points,
            interpolated,
            rejected_frames,
            flight_refined_frames,
            confidence_frames,
            observed_frames,
        },
        &raw_points,
        &scores,
        requested,
    )
}

fn recover_supported_contact_gaps(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) {
    let sub = |a: [f64; 2], b: [f64; 2]| [a[0] - b[0], a[1] - b[1]];
    let norm = |v: [f64; 2]| v[0].hypot(v[1]);
    let distance = |a, b| norm(sub(a, b));
    let velocity =
        |a: [f64; 2], b: [f64; 2], span: f64| [(b[0] - a[0]) / span, (b[1] - a[1]) / span];
    let project = |p: [f64; 2], v: [f64; 2], t: f64| [p[0] + v[0] * t, p[1] + v[1] * t];
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let mut previous = None;
    for right in 0..points.len() {
        let observed = |i: usize| {
            (!synthetic[i] && scores[i] >= 0.35 && points[i] == raw[i])
                .then_some(points[i])
                .flatten()
        };
        let Some(end) = observed(right) else { continue };
        let left = previous.replace(right);
        let Some(left) = left else { continue };
        let missing = right - left - 1;
        if !(2..=settings.max_gap_frames).contains(&missing)
            || left < 3
            || right + 2 >= points.len()
            || (left - 3..=left).any(|i| observed(i).is_none())
            || (right..=right + 2).any(|i| observed(i).is_none())
            || (left + 1..right).any(|i| points[i].is_some() && !synthetic[i])
        {
            continue;
        }
        let begin = points[left].unwrap();
        let incoming = velocity(points[left - 3].unwrap(), begin, 3.0);
        let outgoing = velocity(end, points[right + 2].unwrap(), 2.0);
        let span = (right - left) as f64;
        let chord = velocity(begin, end, span);
        if incoming[1] < 0.015 || norm(incoming) > max_step || norm(outgoing) > max_step {
            continue;
        }
        let peak = (left + 1..right)
            .filter(|&i| scores[i] >= 0.35 && raw[i].is_some())
            .max_by(|&a, &b| {
                raw[a].unwrap()[1]
                    .total_cmp(&raw[b].unwrap()[1])
                    .then_with(|| b.cmp(&a))
            });
        if let Some(at) = peak {
            let impact = raw[at].unwrap();
            let elapsed = (at - left) as f64;
            let remaining = (right - at) as f64;
            let inbound = velocity(begin, impact, elapsed);
            let outbound = velocity(impact, end, remaining);
            let supported = outgoing[1] <= -0.015
                && impact[1] - begin[1] >= 0.035
                && impact[1] - end[1] >= 0.035
                && distance(impact, project(begin, incoming, elapsed)) <= 0.045
                && distance(impact, project(end, outgoing, -remaining)) <= 0.045
                && norm(inbound).max(norm(outbound)) <= max_step
                && (left + 1..right).all(|i| {
                    scores[i] >= 0.35
                        && raw[i].is_some_and(|p| {
                            let expected = if i <= at {
                                project(begin, inbound, (i - left) as f64)
                            } else {
                                project(impact, outbound, (i - at) as f64)
                            };
                            distance(p, expected) <= 0.055
                        })
                })
                && (left + 1..right)
                    .filter(|&i| distance(raw[i].unwrap(), impact) <= 0.025)
                    .count()
                    >= 2
                && (left..right).all(|i| {
                    let a = raw[i].unwrap();
                    let b = raw[i + 1].unwrap();
                    distance(a, b) <= max_step
                        && if i < at {
                            b[1] >= a[1] - 0.008
                        } else {
                            b[1] <= a[1] + 0.008
                        }
                });
            if supported {
                points[left + 1..right].copy_from_slice(&raw[left + 1..right]);
                synthetic[left + 1..right].fill(false);
                continue;
            }
        }
        if chord[1] < 0.02
            || norm(chord) > max_step
            || incoming[0] * chord[0] + incoming[1] * chord[1] < 0.95 * norm(incoming) * norm(chord)
            || !(0.55..=1.6).contains(&(norm(incoming) / norm(chord)))
            || outgoing[1] < -0.005
        {
            continue;
        }
        let near_chord = |i: usize| {
            raw[i].filter(|&p| {
                scores[i] >= 0.35 && distance(p, project(begin, chord, (i - left) as f64)) <= 0.018
            })
        };
        let support = (left + 1..right)
            .filter(|&i| near_chord(i).is_some())
            .count();
        if support < 3 || support * 3 < missing * 2 {
            continue;
        }
        let mut last = begin;
        let mut repairs = Vec::with_capacity(missing);
        for i in left + 1..right {
            let observed =
                near_chord(i).filter(|&p| p[1] >= last[1] - 0.004 && distance(p, last) <= max_step);
            let point = observed.unwrap_or_else(|| project(begin, chord, (i - left) as f64));
            repairs.push((point, observed.is_none()));
            last = point;
        }
        if repairs.windows(2).any(|pair| {
            distance(pair[0].0, pair[1].0) > max_step || pair[1].0[1] < pair[0].0[1] - 0.004
        }) || distance(last, end) > max_step
            || end[1] < last[1] - 0.004
        {
            continue;
        }
        for (offset, (point, inferred)) in repairs.into_iter().enumerate() {
            points[left + 1 + offset] = Some(point);
            synthetic[left + 1 + offset] = inferred;
        }
    }
}

fn fill_remaining_short_motion_gaps(
    points: &mut [Option<[f64; 2]>],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) {
    let sub = |a: [f64; 2], b: [f64; 2]| [a[0] - b[0], a[1] - b[1]];
    let norm = |v: [f64; 2]| v[0].hypot(v[1]);
    let lerp =
        |a: [f64; 2], b: [f64; 2], t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let mut previous = None;
    for right in 0..points.len() {
        let Some(end) = points[right] else { continue };
        let left = previous.replace(right);
        let Some(left) = left else { continue };
        let missing = right - left - 1;
        if !(1..=settings.max_gap_frames).contains(&missing) || synthetic[left] || synthetic[right]
        {
            continue;
        }
        let Some(begin) = points[left] else { continue };
        let duration = (right - left) as f64;
        let delta = sub(end, begin);
        if norm(delta) > max_step * duration {
            continue;
        }
        let incoming = (left.saturating_sub(3)..left).find_map(|i| {
            (!synthetic[i]).then_some(points[i]).flatten().map(|p| {
                let t = (left - i) as f64;
                [(begin[0] - p[0]) / t, (begin[1] - p[1]) / t]
            })
        });
        let outgoing = (right + 1..(right + 4).min(points.len()))
            .rev()
            .find_map(|i| {
                (!synthetic[i]).then_some(points[i]).flatten().map(|p| {
                    let t = (i - right) as f64;
                    [(p[0] - end[0]) / t, (p[1] - end[1]) / t]
                })
            });
        if norm(delta) < 0.008
            && incoming.is_none_or(|v| norm(v) < 0.003)
            && outgoing.is_none_or(|v| norm(v) < 0.003)
        {
            continue;
        }
        let joint = incoming.zip(outgoing).and_then(|(a, b)| {
            if norm(a) > max_step || norm(b) > max_step || norm(sub(a, b)) < 0.008 {
                return None;
            }
            (1..=missing)
                .filter_map(|offset| {
                    let t = offset as f64;
                    let p = [begin[0] + a[0] * t, begin[1] + a[1] * t];
                    let q = [
                        end[0] - b[0] * (duration - t),
                        end[1] - b[1] * (duration - t),
                    ];
                    let joint = lerp(p, q, 0.5);
                    let error = norm(sub(p, q));
                    (valid_point(joint)
                        && error <= 0.06
                        && norm(sub(joint, begin)) <= max_step * t
                        && norm(sub(end, joint)) <= max_step * (duration - t))
                        .then_some((error, offset, joint))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
        });
        let joint = joint.or_else(|| {
            if missing != 1 || left < 3 || right + 3 >= points.len() {
                return None;
            }
            let (incoming, outgoing) = incoming.zip(outgoing)?;
            let measured = |i: usize| (!synthetic[i]).then_some(points[i]).flatten();
            let before = [measured(left - 2)?, measured(left - 1)?, begin];
            let after = [
                end,
                measured(right + 1)?,
                measured(right + 2)?,
                measured(right + 3)?,
            ];
            let joint = [begin[0] + incoming[0], begin[1] + incoming[1]];
            let deflection = sub(end, joint);
            let speed = norm(deflection);
            let direction = deflection[0] * outgoing[0] + deflection[1] * outgoing[1];
            (valid_point(joint)
                && incoming[1] >= 0.012
                && incoming[0].abs() <= incoming[1] * 0.5
                && norm(incoming) <= max_step
                && deflection[1] <= -0.02
                && deflection[0].abs() >= 0.035
                && speed <= max_step
                && norm(outgoing) >= 0.012
                && direction >= 0.8 * speed * norm(outgoing)
                && before
                    .windows(2)
                    .all(|pair| norm(sub(sub(pair[1], pair[0]), incoming)) <= 0.008)
                && after.windows(2).all(|pair| {
                    let step = sub(pair[1], pair[0]);
                    step[0] * outgoing[0] > 0.0 && norm(step) <= max_step
                }))
            .then_some((0.0, 1, joint))
        });
        let chord = [delta[0] / duration, delta[1] / duration];
        if joint.is_none()
            && incoming
                .into_iter()
                .chain(outgoing)
                .any(|velocity| norm(sub(velocity, chord)) > (norm(chord) * 0.45).max(0.012))
        {
            continue;
        }
        for offset in 1..=missing {
            let point = match joint {
                Some((_, at, p)) if offset <= at => lerp(begin, p, offset as f64 / at as f64),
                Some((_, at, p)) => lerp(p, end, (offset - at) as f64 / (right - left - at) as f64),
                None => lerp(begin, end, offset as f64 / duration),
            };
            points[left + offset] = Some(point);
            synthetic[left + offset] = true;
        }
    }
}

fn recover_supported_transition_gaps(
    raw: &[Option<[f64; 2]>],
    points: &mut [Option<[f64; 2]>],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) {
    let sub = |a: [f64; 2], b: [f64; 2]| [a[0] - b[0], a[1] - b[1]];
    let norm = |v: [f64; 2]| v[0].hypot(v[1]);
    let velocity = |a: [f64; 2], b: [f64; 2], t: f64| [(b[0] - a[0]) / t, (b[1] - a[1]) / t];
    let project = |p: [f64; 2], v: [f64; 2], t: f64| [p[0] + v[0] * t, p[1] + v[1] * t];
    let max_step = settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME);
    let mut previous = None;
    for right in 0..points.len() {
        let Some(end) = points[right] else { continue };
        let left = previous.replace(right);
        let Some(left) = left else { continue };
        let missing = right - left - 1;
        if !(1..=settings.max_gap_frames).contains(&missing)
            || synthetic[left]
            || synthetic[right]
            || left < 2
            || right + 2 >= points.len()
        {
            continue;
        }
        let measured = |i: usize| (!synthetic[i]).then_some(points[i]).flatten();
        let (Some(a0), Some(a1), Some(begin), Some(b1), Some(b2)) = (
            measured(left - 2),
            measured(left - 1),
            measured(left),
            measured(right + 1),
            measured(right + 2),
        ) else {
            continue;
        };
        let incoming = velocity(a0, begin, 2.0);
        let outgoing = velocity(end, b2, 2.0);
        if norm(incoming) > max_step
            || norm(outgoing) > max_step
            || norm(sub(a1, project(a0, incoming, 1.0))) > 0.018
            || norm(sub(b1, project(end, outgoing, 1.0))) > 0.018
        {
            continue;
        }
        let duration = (right - left) as f64;
        if norm(sub(end, begin)) > max_step * duration {
            continue;
        }
        let mut best: Option<(usize, f64, usize, [f64; 2])> = None;
        for at in left + 1..right {
            let Some(point) = raw[at] else { continue };
            let before = (at - left) as f64;
            let after = (right - at) as f64;
            let first = velocity(begin, point, before);
            let second = velocity(point, end, after);
            let error_in = norm(sub(first, incoming));
            let error_out = norm(sub(second, outgoing));
            if norm(first) > max_step
                || norm(second) > max_step
                || !((norm(incoming) >= 0.004 && error_in <= 0.018)
                    || (norm(outgoing) >= 0.004 && error_out <= 0.018))
            {
                continue;
            }
            let support = (left + 1..right)
                .filter(|&frame| {
                    let predicted = if frame <= at {
                        project(begin, first, (frame - left) as f64)
                    } else {
                        project(point, second, (frame - at) as f64)
                    };
                    raw[frame].is_some_and(|p| norm(sub(p, predicted)) <= 0.02)
                })
                .count();
            if support * 2 < missing {
                continue;
            }
            let error = error_in + error_out;
            if best.is_none_or(|(count, previous_error, ..)| {
                support > count || (support == count && error < previous_error)
            }) {
                best = Some((support, error, at, point));
            }
        }
        let fallback = || {
            [
                (
                    left + 1,
                    project(end, outgoing, -(missing as f64)),
                    outgoing,
                ),
                (
                    right - 1,
                    project(begin, incoming, missing as f64),
                    incoming,
                ),
            ]
            .into_iter()
            .filter_map(|(at, joint, supported_velocity)| {
                if !valid_point(joint) || norm(supported_velocity) < 0.004 {
                    return None;
                }
                let first = velocity(begin, joint, (at - left) as f64);
                let second = velocity(joint, end, (right - at) as f64);
                let chord = velocity(begin, end, duration);
                (norm(first) <= max_step
                    && norm(second) <= max_step
                    && norm(sub(chord, supported_velocity)) * duration <= 0.06)
                    .then_some((
                        0,
                        norm(sub(first, incoming)) + norm(sub(second, outgoing)),
                        at,
                        joint,
                    ))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
        };
        let Some((_, _, at, joint)) = best.or_else(fallback) else {
            continue;
        };
        let first = velocity(begin, joint, (at - left) as f64);
        let second = velocity(joint, end, (right - at) as f64);
        let mut repairs = Vec::with_capacity(missing);
        let mut last = begin;
        for (frame, raw_point) in raw.iter().enumerate().take(right).skip(left + 1) {
            let predicted = if frame <= at {
                project(begin, first, (frame - left) as f64)
            } else {
                project(joint, second, (frame - at) as f64)
            };
            let measured = raw_point.filter(|&p| {
                norm(sub(p, predicted)) <= 0.012
                    && norm(sub(p, last)) <= max_step
                    && norm(sub(end, p)) <= max_step * (right - frame) as f64
            });
            let point = measured.unwrap_or(predicted);
            repairs.push((point, measured.is_none()));
            last = point;
        }
        if repairs.iter().any(|(point, _)| !valid_point(*point))
            || repairs
                .windows(2)
                .any(|w| norm(sub(w[1].0, w[0].0)) > max_step)
            || norm(sub(repairs[0].0, begin)) > max_step
            || norm(sub(end, last)) > max_step
        {
            continue;
        }
        for (offset, (point, inferred)) in repairs.into_iter().enumerate() {
            points[left + 1 + offset] = Some(point);
            synthetic[left + 1 + offset] = inferred;
        }
    }
}

pub fn interpolate_short_gaps(points: &mut [Option<[f64; 2]>]) -> Vec<bool> {
    interpolate_short_gaps_bounded(points, MAX_MISSING_BALL_FRAMES)
}

fn reject_weak_rebound_islands(
    points: &mut [Option<[f64; 2]>],
    scores: &[f32],
    max_missing_frames: usize,
) -> Vec<(usize, Vec<[f64; 2]>)> {
    let mut repairs = Vec::new();
    let synthetic = vec![false; points.len()];
    let mut left = 3;
    while left + 6 < points.len() {
        let start = left + 1;
        if points[left - 3..=left].iter().any(Option::is_none)
            || scores[left - 3..=left]
                .iter()
                .filter(|&&s| s >= 0.5)
                .count()
                < 2
            || scores[start] >= 0.45
        {
            left += 1;
            continue;
        }
        let max_right = (left + 1 + max_missing_frames).min(points.len() - 4);
        let mut repair = None;
        for right in left + 4..=max_right {
            if scores[start..right].iter().any(|&s| s >= 0.45) {
                break;
            }
            if points[right..right + 4].iter().any(Option::is_none)
                || scores[right..right + 4]
                    .iter()
                    .filter(|&&s| s >= 0.5)
                    .count()
                    < 2
            {
                continue;
            }
            let Some(estimates) = reconstruct_occluded_rebound(
                points,
                left,
                right,
                &synthetic,
                max_missing_frames,
                true,
            ) else {
                continue;
            };
            let mut contradictions = 0;
            let incompatible =
                points[start..right]
                    .iter()
                    .zip(&estimates)
                    .all(|(point, estimate)| {
                        let Some(point) = point else { return true };
                        let contradicts = estimate[1] - point[1] >= 0.014;
                        contradictions += usize::from(contradicts);
                        contradicts
                    });
            if incompatible && contradictions >= 3 {
                repair = Some((right, estimates));
                break;
            }
        }
        if let Some((right, estimates)) = repair {
            points[start..right].fill(None);
            repairs.push((start, estimates));
            left = right;
        } else {
            left += 1;
        }
    }
    repairs
}

fn reconstruct_occluded_rebound(
    points: &[Option<[f64; 2]>],
    left: usize,
    right: usize,
    synthetic: &[bool],
    max_missing_frames: usize,
    weak_island: bool,
) -> Option<Vec<[f64; 2]>> {
    let missing = right.checked_sub(left + 1)?;
    if !(1..=max_missing_frames.min(MAX_MISSING_BALL_FRAMES)).contains(&missing)
        || left < 2
        || right + 2 >= points.len()
        || synthetic[left - 1]
        || synthetic[left - 2]
        || synthetic[right + 1]
        || synthetic[right + 2]
    {
        return None;
    }
    let begin = points[left]?;
    let end = points[right]?;
    let before = points[left - 1]?;
    let before_prev = points[left - 2]?;
    let after = points[right + 1]?;
    let after_next = points[right + 2]?;
    let incoming_step = [begin[0] - before[0], begin[1] - before[1]];
    let incoming_previous = [before[0] - before_prev[0], before[1] - before_prev[1]];
    let outgoing_step = [after[0] - end[0], after[1] - end[1]];
    let outgoing_next = [after_next[0] - after[0], after_next[1] - after[1]];
    let incoming = [
        (begin[0] - before_prev[0]) * 0.5,
        (begin[1] - before_prev[1]) * 0.5,
    ];
    let outgoing = [
        (after_next[0] - end[0]) * 0.5,
        (after_next[1] - end[1]) * 0.5,
    ];
    let norm = |v: [f64; 2]| v[0].hypot(v[1]);
    let speed_in = norm(incoming);
    let speed_out = norm(outgoing);
    if speed_in < if weak_island { 0.009 } else { 0.012 }
        || speed_out < if weak_island { 0.004 } else { 0.012 }
        || speed_in > MAX_DISPLACEMENT_PER_FRAME
        || speed_out > MAX_DISPLACEMENT_PER_FRAME
        || norm([
            incoming_step[0] - incoming_previous[0],
            incoming_step[1] - incoming_previous[1],
        ]) > 0.012
        || norm([
            outgoing_step[0] - outgoing_next[0],
            outgoing_step[1] - outgoing_next[1],
        ]) > 0.012
    {
        return None;
    }
    let cosine = (incoming[0] * outgoing[0] + incoming[1] * outgoing[1]) / (speed_in * speed_out);
    if cosine > 0.15
        || norm([outgoing[0] - incoming[0], outgoing[1] - incoming[1]])
            < if weak_island { 0.015 } else { 0.028 }
        || (weak_island && (incoming[1] < 0.009 || outgoing[1] > -0.002))
        || (incoming[1] < -0.004 && outgoing[1] > 0.004)
    {
        return None;
    }
    let duration = (right - left) as f64;
    let mut closest: Option<(f64, usize, [f64; 2])> = None;
    for impact in left..right {
        let t = (impact - left) as f64;
        let predicted_in = [begin[0] + incoming[0] * t, begin[1] + incoming[1] * t];
        let predicted_out = [
            end[0] - outgoing[0] * (duration - t),
            end[1] - outgoing[1] * (duration - t),
        ];
        let separation = norm([
            predicted_in[0] - predicted_out[0],
            predicted_in[1] - predicted_out[1],
        ]);
        if (predicted_in[0] - predicted_out[0]).abs() > if weak_island { 0.012 } else { 0.024 }
            || separation > if weak_island { 0.025 } else { 0.055 }
        {
            continue;
        }
        let joint = if impact == left {
            begin
        } else {
            [
                (predicted_in[0] + predicted_out[0]) * 0.5,
                (predicted_in[1] + predicted_out[1]) * 0.5,
            ]
        };
        if !valid_point(joint) {
            continue;
        }
        if closest.is_none_or(|(error, _, _)| separation < error) {
            closest = Some((separation, impact, joint));
        }
    }
    let (_, impact, joint) = closest?;
    let slope_after = [
        (end[0] - joint[0]) / (right - impact) as f64,
        (end[1] - joint[1]) / (right - impact) as f64,
    ];
    if norm([slope_after[0] - outgoing[0], slope_after[1] - outgoing[1]]) > 0.025
        || norm(slope_after) > MAX_DISPLACEMENT_PER_FRAME
    {
        return None;
    }
    let slope_before = if impact > left {
        [
            (joint[0] - begin[0]) / (impact - left) as f64,
            (joint[1] - begin[1]) / (impact - left) as f64,
        ]
    } else {
        incoming
    };
    if norm(slope_before) > MAX_DISPLACEMENT_PER_FRAME {
        return None;
    }
    let estimates = (left + 1..right)
        .map(|frame| {
            if frame <= impact {
                let t = (frame - left) as f64;
                [
                    begin[0] + slope_before[0] * t,
                    begin[1] + slope_before[1] * t,
                ]
            } else {
                let t = (frame - impact) as f64;
                [joint[0] + slope_after[0] * t, joint[1] + slope_after[1] * t]
            }
        })
        .collect::<Vec<_>>();
    estimates
        .iter()
        .all(|point| valid_point(*point))
        .then_some(estimates)
}

fn interpolate_stabilizer_rebounds(
    points: &mut [Option<[f64; 2]>],
    synthetic: &mut [bool],
    max_missing_frames: usize,
) {
    let mut previous: Option<usize> = None;
    for right in 0..points.len() {
        if points[right].is_none() {
            continue;
        }
        if let Some(left) = previous {
            if !synthetic[left] && !synthetic[right] {
                if let Some(estimates) = reconstruct_occluded_rebound(
                    points,
                    left,
                    right,
                    synthetic,
                    max_missing_frames,
                    false,
                ) {
                    for (offset, point) in estimates.into_iter().enumerate() {
                        let frame = left + offset + 1;
                        points[frame] = Some(point);
                        synthetic[frame] = true;
                    }
                }
            }
        }
        previous = Some(right);
    }
}

fn interpolate_short_gaps_bounded(
    points: &mut [Option<[f64; 2]>],
    max_missing_frames: usize,
) -> Vec<bool> {
    let mut synthetic = vec![false; points.len()];
    let mut previous: Option<usize> = None;
    for right in 0..points.len() {
        let Some(end) = points[right].filter(|p| valid_point(*p)) else {
            if points[right].is_some() {
                previous = None;
            }
            continue;
        };
        if let Some(left) = previous {
            let missing = right - left - 1;
            if (1..=max_missing_frames.min(MAX_MISSING_BALL_FRAMES)).contains(&missing) {
                let begin = points[left].expect("observed left anchor");
                let duration = (right - left) as f64;
                let delta = [end[0] - begin[0], end[1] - begin[1]];
                if delta[0].hypot(delta[1]) <= MAX_DISPLACEMENT_PER_FRAME * duration {
                    // Velocity at each edge is measured outside the gap only.
                    let left_velocity = left
                        .checked_sub(1)
                        .filter(|&i| !synthetic[i])
                        .and_then(|i| points[i].filter(|p| valid_point(*p)))
                        .map(|p| [begin[0] - p[0], begin[1] - p[1]]);
                    let right_velocity = (right + 1 < points.len())
                        .then_some(right + 1)
                        .and_then(|i| points[i].filter(|p| valid_point(*p)))
                        .map(|p| [p[0] - end[0], p[1] - end[1]]);
                    let noisy_rebound = (missing <= 8
                        && left >= 4
                        && right + 4 < points.len()
                        && !synthetic[left - 4..=left].iter().any(|&v| v)
                        && left_velocity.is_some_and(|v| v[1] <= 0.002))
                    .then(|| {
                        let earlier = points[left - 4]?;
                        let later = points[right + 4]?;
                        if (begin[1] - earlier[1]) / 4.0 < 0.004
                            || (later[1] - end[1]) / 4.0 > -0.004
                        {
                            return None;
                        }
                        let (at, joint) =
                            two_sided_gap_join(points, left, right, MAX_DISPLACEMENT_PER_FRAME)?;
                        (joint[1] > begin[1].max(end[1]) + 0.008
                            && (begin[0] - end[0]).abs() <= 0.08
                            && joint[0] >= begin[0].min(end[0])
                            && joint[0] <= begin[0].max(end[0]))
                        .then_some((at, joint))
                    })
                    .flatten();
                    if let Some((at, joint)) = noisy_rebound {
                        for i in left + 1..right {
                            let (origin, target, t) = if i <= at {
                                (begin, joint, (i - left) as f64 / (at - left) as f64)
                            } else {
                                (joint, end, (i - at) as f64 / (right - at) as f64)
                            };
                            points[i] = Some([
                                origin[0] + (target[0] - origin[0]) * t,
                                origin[1] + (target[1] - origin[1]) * t,
                            ]);
                            synthetic[i] = true;
                        }
                        previous = Some(right);
                        continue;
                    }
                    // Fit x(t), y(t) = P_left + v_left*t + 0.5*a*t^2,
                    // exactly constrained by the other observed endpoint.
                    let v_left =
                        left_velocity.unwrap_or([delta[0] / duration, delta[1] / duration]);
                    let acceleration = [
                        2.0 * (delta[0] - v_left[0] * duration) / duration.powi(2),
                        2.0 * (delta[1] - v_left[1] * duration) / duration.powi(2),
                    ];
                    // Long gaps need observed velocities from *both* sides; a
                    // chord alone does not determine the flight parabola.
                    let enough_anchors =
                        missing <= 12 || (left_velocity.is_some() && right_velocity.is_some());
                    let compatible = enough_anchors
                        && acceleration[0].abs() <= MAX_HORIZONTAL_ACCEL
                        && acceleration[1] >= -0.0015
                        && acceleration[1] <= MAX_VERTICAL_ACCEL
                        && right_velocity.is_none_or(|v| {
                            (v[0] - v_left[0] - acceleration[0] * duration)
                                .hypot(v[1] - v_left[1] - acceleration[1] * duration)
                                <= MAX_ENDPOINT_VELOCITY_MISMATCH
                        });
                    if compatible {
                        let estimates: Vec<_> = (1..=missing)
                            .map(|offset| {
                                let t = offset as f64;
                                [
                                    begin[0] + v_left[0] * t + 0.5 * acceleration[0] * t * t,
                                    begin[1] + v_left[1] * t + 0.5 * acceleration[1] * t * t,
                                ]
                            })
                            .collect();
                        if estimates.iter().all(|p| valid_point(*p)) {
                            for (offset, point) in estimates.into_iter().enumerate() {
                                let index = left + offset + 1;
                                points[index] = Some(point);
                                synthetic[index] = true;
                            }
                        }
                    }
                }
            }
        }
        previous = Some(right);
    }
    synthetic
}

/// Display-only reconstruction of a short gap that may contain a player
/// contact. Unlike one ballistic parabola, the two observed flights are
/// joined at a single velocity-changing kink within a tracked player's body
/// reach. Neither the interpolated samples nor this candidate impact frame
/// are authoritative Touch evidence.
pub fn interpolate_player_rebound_gaps(
    points: &mut [Option<[f64; 2]>],
    synthetic: &mut [bool],
    players: &[Vec<[f64; 4]>],
    width: u32,
    height: u32,
) {
    if points.len() < 6
        || points.len() != synthetic.len()
        || points.len() != players.len()
        || width < 64
        || height < 64
    {
        return;
    }
    let w = f64::from(width);
    let h = f64::from(height);
    let mut left = 0;
    while left + 2 < points.len() {
        let Some(begin) = points[left].filter(|p| valid_point(*p)) else {
            left += 1;
            continue;
        };
        let mut right = left + 1;
        while right < points.len() && points[right].is_none() {
            right += 1;
        }
        if right >= points.len() {
            break;
        }
        let missing = right - left - 1;
        if !(2..=MAX_MISSING_BALL_FRAMES).contains(&missing) {
            left = right;
            continue;
        }
        let Some(end) = points[right].filter(|p| valid_point(*p)) else {
            left = right;
            continue;
        };
        // Both velocities come from real VBallNet samples only, not from
        // earlier interpolation or a single questionable position.
        let previous = (left.saturating_sub(3)..left)
            .rev()
            .find(|&i| !synthetic[i] && points[i].is_some());
        let next = (right + 1..(right + 4).min(points.len()))
            .find(|&i| !synthetic[i] && points[i].is_some());
        let (Some(previous), Some(next)) = (previous, next) else {
            left = right;
            continue;
        };
        let Some(before) = points[previous] else {
            left = right;
            continue;
        };
        let Some(after) = points[next] else {
            left = right;
            continue;
        };
        let px = |p: [f64; 2]| [p[0] * w, p[1] * h];
        let (a, b) = (px(begin), px(end));
        let before = px(before);
        let after = px(after);
        let duration_before = (left - previous) as f64;
        let duration_after = (next - right) as f64;
        let incoming = [
            (a[0] - before[0]) / duration_before,
            (a[1] - before[1]) / duration_before,
        ];
        let outgoing = [
            (after[0] - b[0]) / duration_after,
            (after[1] - b[1]) / duration_after,
        ];
        let speed_before = incoming[0].hypot(incoming[1]);
        let speed_after = outgoing[0].hypot(outgoing[1]);
        if speed_before < 3.0 || speed_after < 3.0 {
            left = right;
            continue;
        }
        let cosine =
            (incoming[0] * outgoing[0] + incoming[1] * outgoing[1]) / (speed_before * speed_after);
        let turn = cosine.clamp(-1.0, 1.0).acos().to_degrees();
        let residual = (incoming[0] - outgoing[0]).hypot(incoming[1] - outgoing[1]);
        if turn < 70.0 || residual < 10.0 {
            left = right;
            continue;
        }
        let mut best: Option<(f64, usize, [f64; 2])> = None;
        for (impact, nearby_players) in players.iter().enumerate().take(right).skip(left + 1) {
            let da = (impact - left) as f64;
            let db = (impact as i64 - right as i64) as f64;
            let from_left = [a[0] + da * incoming[0], a[1] + da * incoming[1]];
            let from_right = [b[0] + db * outgoing[0], b[1] + db * outgoing[1]];
            let error = (from_left[0] - from_right[0]).hypot(from_left[1] - from_right[1]);
            if error > 32.0 {
                continue;
            }
            let joint = [
                (from_left[0] + from_right[0]) * 0.5,
                (from_left[1] + from_right[1]) * 0.5,
            ];
            if !valid_point([joint[0] / w, joint[1] / h]) {
                continue;
            }
            let near_athlete = nearby_players.iter().any(|rect| {
                let [x1, y1, x2, y2] = *rect;
                if ![x1, y1, x2, y2].iter().all(|v| v.is_finite()) || x2 <= x1 || y2 <= y1 {
                    return false;
                }
                let athlete_height = (y2 - y1) * h;
                let reach = (athlete_height * 0.42).clamp(12.0, 140.0);
                joint[0] >= x1 * w - reach
                    && joint[0] <= x2 * w + reach
                    // Jump attacks may contact the ball well above the
                    // detected upper-body box while hands are extended.
                    && joint[1] >= y1 * h - athlete_height * 0.55
                    && joint[1] <= y2 * h + athlete_height * 0.15
            });
            if near_athlete && best.is_none_or(|value| error < value.0) {
                best = Some((error, impact, joint));
            }
        }
        let Some((_, impact, joint)) = best else {
            left = right;
            continue;
        };
        // A piecewise flight is valid only if the reconstructed samples
        // remain in frame and move at bounded, physically plausible speeds.
        let reconstructed = (left + 1..right)
            .map(|index| {
                let candidate = if index <= impact {
                    let t = (index - left) as f64 / (impact - left) as f64;
                    [a[0] + (joint[0] - a[0]) * t, a[1] + (joint[1] - a[1]) * t]
                } else {
                    let t = (index - impact) as f64 / (right - impact) as f64;
                    [
                        joint[0] + (b[0] - joint[0]) * t,
                        joint[1] + (b[1] - joint[1]) * t,
                    ]
                };
                [candidate[0] / w, candidate[1] / h]
            })
            .collect::<Vec<_>>();
        let mut previous_point = a;
        let mut plausible = true;
        for point in reconstructed.iter().copied().chain(std::iter::once(end)) {
            let value = px(point);
            if !valid_point(point)
                || (value[0] - previous_point[0]).hypot(value[1] - previous_point[1]) > 65.0
            {
                plausible = false;
                break;
            }
            previous_point = value;
        }
        if plausible {
            for (index, sample) in (left + 1..right).zip(reconstructed) {
                points[index] = Some(sample);
                synthetic[index] = true;
            }
        }
        left = right;
    }
}

fn valid_point(point: [f64; 2]) -> bool {
    point
        .iter()
        .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_rising_launch_keeps_supported_prefix_across_one_bad_detection() {
        let samples = [
            (0.91, 0.971),
            (0.85, 0.861),
            (0.84, 0.861),
            (0.818, 0.774),
            (0.795, 0.809),
            (0.791, 0.632),
            (0.783, 0.573),
            (0.771, 0.535),
            (0.760, 0.486),
            (0.742, 0.462),
            (0.725, 0.434),
            (0.715, 0.413),
            (0.713, 0.392),
            (0.699, 0.368),
            (0.682, 0.361),
            (0.684, 0.351),
            (0.676, 0.344),
            (0.668, 0.337),
            (0.664, 0.333),
            (0.658, 0.330),
        ]
        .into_iter()
        .enumerate()
        .map(|(frame, (x, y))| ScoredBallSample {
            frame,
            point: [x, y],
            confidence: 0.4,
        })
        .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, samples.len(), BallStabilizerSettings::default())
                .unwrap();
        assert_eq!(result.points[1], Some(samples[1].point));
        assert!(result.points[1..11].iter().all(Option::is_some));
        assert!(result.interpolated[4]);
    }

    #[test]
    fn nearby_candidates_contribute_without_counting_a_fitted_point_as_observed() {
        let mut samples = (0..23)
            .map(|frame| ScoredBallSample {
                frame,
                point: [0.3 + 0.006 * frame as f64, 0.4],
                confidence: 0.6,
            })
            .collect::<Vec<_>>();
        samples[11].point[1] = 0.405;
        samples.push(ScoredBallSample {
            frame: 11,
            point: [0.366, 0.395],
            confidence: 0.3,
        });
        let m = stabilize_ball_motion(&samples, 23, Default::default()).unwrap();
        let y = m.points[11].unwrap()[1];
        assert!((0.4..0.403).contains(&y));
        assert!(m.interpolated[11]);
        assert_eq!(m.confidence_frames, 23);
        assert_eq!(m.observed_frames, 22);
    }

    #[test]
    fn coherent_apex_pair_bends_a_flattened_estimate_between_fixed_endpoints() {
        let mut points = (0..=12)
            .map(|i| {
                let t = i as f64 - 6.0;
                Some([0.45, 0.35 + 0.0002 * t * t])
            })
            .collect::<Vec<_>>();
        let mut raw = points.clone();
        raw[5] = Some([0.44, 0.342]);
        raw[6] = Some([0.441, 0.342]);
        let synthetic = (0..=12).map(|i| i > 0 && i < 12).collect::<Vec<_>>();
        let changed = flight_estimation::refine_inferred_flights(
            &raw,
            &mut points,
            &synthetic,
            Default::default(),
        );
        assert_eq!(changed.len(), 11);
        assert_eq!(points[0], raw[0]);
        assert_eq!(points[12], raw[12]);
        assert!((0.342..0.348).contains(&points[6].unwrap()[1]));
    }

    #[test]
    fn uninterrupted_competition_prefers_moving_flight_to_static_clutter() {
        let samples = (0..35)
            .flat_map(|frame| {
                let t = frame as f64 - 17.0;
                [
                    ScoredBallSample {
                        frame,
                        point: [0.5 + 0.009 * t, 0.2 + 0.0004 * t * t],
                        confidence: 0.23,
                    },
                    ScoredBallSample {
                        frame,
                        point: [0.85, 0.76],
                        confidence: 0.91,
                    },
                ]
            })
            .collect::<Vec<_>>();
        let m = stabilize_ball_motion(&samples, 35, Default::default()).unwrap();
        assert_eq!(m.observed_frames, 35);
        assert!(m.points.iter().all(|p| p.is_some_and(|p| p[1] < 0.4)));
    }
    #[test]
    fn small_free_flight_errors_are_smoothed_without_flattening_the_arc() {
        let flight = |frame: usize| {
            let t = frame as f64 - 20.0;
            [0.35 + 0.006 * t, 0.28 + t * t * 0.00036]
        };
        let samples = (0..41)
            .map(|frame| {
                let [x, y] = flight(frame);
                ScoredBallSample {
                    frame,
                    point: [x, y + if frame % 2 == 0 { 0.0025 } else { -0.0025 }],
                    confidence: 0.6,
                }
            })
            .collect::<Vec<_>>();
        let m = stabilize_ball_motion(&samples, 41, Default::default()).unwrap();
        let error = (9..=31)
            .map(|i| (m.points[i].unwrap()[1] - flight(i)[1]).abs())
            .sum::<f64>()
            / 23.0;
        assert!(error < 0.001, "{error}");
        assert!(m.points[20].unwrap()[1] < m.points[10].unwrap()[1] - 0.03);
    }

    #[test]
    fn trajectory_support_beats_a_stronger_competing_detection() {
        let flight = |frame: usize| {
            let t = frame as f64 - 18.0;
            [0.42 + t * 0.008, 0.29 + t * t * 0.00055]
        };
        let mut samples = (0..37)
            .map(|frame| ScoredBallSample {
                frame,
                point: flight(frame),
                confidence: if (12..=23).contains(&frame) {
                    0.14
                } else {
                    0.7
                },
            })
            .collect::<Vec<_>>();
        samples.extend((12..=23).map(|frame| ScoredBallSample {
            frame,
            point: [0.77, 0.64],
            confidence: 0.92,
        }));
        for _ in 0..2 {
            let result = stabilize_ball_motion(&samples, 37, Default::default()).unwrap();
            assert_eq!(result.confidence_frames, 37);
            for i in 12..=23 {
                assert_eq!(result.points[i], Some(flight(i)));
                assert!(!result.interpolated[i]);
            }
            samples.reverse();
        }
    }

    #[test]
    fn weak_arc_with_scattered_clutter_keeps_the_turn() {
        let flight = |i: usize| {
            let t = i as f64 - 30.0;
            if i <= 46 {
                [0.48 + t * 0.003, 0.32 + t * t * 0.00032]
            } else {
                [0.528 + (t - 16.0) * 0.008, 0.40192 - (t - 16.0) * 0.006]
            }
        };
        let samples = (0..70)
            .map(|frame| ScoredBallSample {
                frame,
                point: match frame {
                    16..=21 | 23..=33 | 42 => [0.82, 0.75],
                    _ => flight(frame),
                },
                confidence: if (16..=46).contains(&frame) {
                    0.16
                } else {
                    0.65
                },
            })
            .collect::<Vec<_>>();
        let m = stabilize_ball_motion(&samples, 70, Default::default()).unwrap();
        for i in 16..=46 {
            let p = m.points[i].expect("continuous flight");
            let q = flight(i);
            assert!((p[0] - q[0]).hypot(p[1] - q[1]) < 0.012, "{i} {p:?}");
        }
        assert!(m.interpolated[25]);
        assert!(!m.interpolated[36]);
    }

    #[test]
    fn reception_over_interrupted_launch_rejects_both_replaced_samples() {
        let samples = (0..21)
            .map(|frame| {
                let t = frame as f64 - 8.0;
                let (point, confidence) = match frame {
                    0..=6 => ([0.21, 0.45 + 0.015 * t], 0.6),
                    7 => ([0.34, 0.38], 0.24),
                    8 => ([0.215, 0.452], 0.43),
                    _ => ([0.21 + 0.014 * t, 0.45 - 0.018 * t], 0.6),
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence,
                }
            })
            .collect::<Vec<_>>();
        let motion =
            stabilize_ball_motion(&samples, samples.len(), BallStabilizerSettings::default())
                .unwrap();
        assert_eq!(motion.interpolated[7..=8], [true, true]);
        assert_eq!(motion.rejected_frames, [7, 8]);
        assert_eq!(motion.observed_frames, 19);
    }

    #[test]
    fn fast_vertical_apex_entry_preserves_the_observed_launch() {
        let flight = |frame: usize, lateral_step: f64| {
            [
                0.30 + lateral_step * frame as f64,
                0.50 - 0.008 * frame as f64,
            ]
        };
        for lateral_step in [0.001, 0.006] {
            let points = (0..20)
                .map(|frame| Some(flight(frame, lateral_step)))
                .collect::<Vec<_>>();
            let mut path = (5..15)
                .map(|frame| {
                    let [x, y] = flight(frame, lateral_step);
                    [x, y - 0.002]
                })
                .collect::<Vec<_>>();
            let proposed = path.clone();
            preserve_fast_apex_entry(&points, 5, &mut path);
            if lateral_step < 0.004 {
                assert_eq!(path[0], points[5].unwrap());
                assert!(path[1][1] > proposed[1][1]);
                assert_eq!(path[6..], proposed[6..]);
            } else {
                assert_eq!(path, proposed);
            }
        }
    }

    #[test]
    fn short_apex_flight_smooths_jitter_across_observed_and_interpolated_points() {
        let flight = |frame: usize| {
            let t = frame as f64 - 17.0;
            [0.45 + 0.002 * t, 0.27 + 0.00035 * t * t]
        };
        let samples = (0..35)
            .filter(|&frame| frame != 15)
            .map(|frame| {
                let mut point = flight(frame);
                let jitter = match frame {
                    13 => 0.010,
                    16 => -0.010,
                    18 => 0.012,
                    20 => 0.006,
                    _ => 0.0,
                };
                point[1] += jitter;
                let confidence = if jitter == 0.0 { 0.60 } else { 0.25 };
                ScoredBallSample {
                    frame,
                    point,
                    confidence,
                }
            })
            .collect::<Vec<_>>();
        let points = stabilize_ball_motion(&samples, 35, Default::default())
            .unwrap()
            .points;
        for (offset, point) in points[13..=20].iter().enumerate() {
            assert!((point.unwrap()[1] - flight(13 + offset)[1]).abs() < 0.004);
        }
    }

    #[test]
    fn short_apex_gap_uses_supported_flight_instead_of_weak_edge_observations() {
        let flight = |frame: usize| {
            let t = frame as f64 - 17.0;
            [0.35 + t * (0.002 + 0.00012 * t), 0.22 + 0.00025 * t * t]
        };
        let samples = (0..35)
            .filter(|frame| !(17..22).contains(frame))
            .map(|frame| {
                let mut point = flight(frame);
                let confidence = if (13..17).contains(&frame) {
                    point[0] += 0.009;
                    point[1] += 0.014;
                    0.28
                } else {
                    0.60
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence,
                }
            })
            .collect::<Vec<_>>();
        let motion = stabilize_ball_motion(&samples, 35, Default::default()).unwrap();
        for frame in 13..22 {
            let point = motion.points[frame].unwrap();
            let expected = flight(frame);
            assert!(
                (point[0] - expected[0]).hypot(point[1] - expected[1]) < 0.002,
                "{frame}: {point:?}"
            );
            assert!(motion.interpolated[frame]);
        }
        assert_eq!(motion.points[12], Some(flight(12)));
        assert_eq!(motion.points[22], Some(flight(22)));
    }

    #[test]
    fn single_frame_gap_preserves_the_end_of_a_descent_before_fast_deflection() {
        let observations = [
            Some([0.664, 0.297]),
            Some([0.668, 0.314]),
            Some([0.669, 0.331]),
            Some([0.671, 0.348]),
            None,
            Some([0.597, 0.322]),
            Some([0.549, 0.304]),
            Some([0.543, 0.310]),
            Some([0.537, 0.314]),
        ];
        let mut points = observations;
        let mut interpolated = vec![false; points.len()];
        fill_remaining_short_motion_gaps(&mut points, &mut interpolated, Default::default());
        let recovered = points[4].expect("recover the end of the descending flight");
        assert!(interpolated[4]);
        assert!((recovered[0] - 0.673).abs() < 0.004);
        assert!(recovered[1] > 0.360);
        assert_eq!(points[5], Some([0.597, 0.322]));

        let mut inconsistent = observations;
        inconsistent[7] = Some([0.562, 0.310]);
        interpolated.fill(false);
        fill_remaining_short_motion_gaps(&mut inconsistent, &mut interpolated, Default::default());
        assert_eq!(inconsistent[4], None);

        let mut limited = observations;
        fill_remaining_short_motion_gaps(
            &mut limited,
            &mut interpolated,
            BallStabilizerSettings {
                max_step_fraction: 0.06,
                ..Default::default()
            },
        );
        assert_eq!(limited[4], None);
    }

    #[test]
    fn lateral_step_needs_two_consistent_flights_and_room_to_interpolate() {
        let mut points = (0..15)
            .map(|i| {
                let t = i as f64 - 7.;
                Some([0.5 + 0.006 * t, 0.5 - 0.005 * t.abs()])
            })
            .collect::<Vec<_>>();
        points[6] = Some([0.484, 0.495]);
        points[7] = Some([0.516, 0.495]);
        let mut synthetic = vec![false; 15];
        let original = points.clone();
        let short = BallStabilizerSettings {
            max_gap_frames: 4,
            ..Default::default()
        };
        assert!(repair_lateral_sampling_steps(&mut points, &mut synthetic, short).is_empty());
        assert_eq!(points, original);
        let mut unrelated = original.clone();
        for p in unrelated[10..].iter_mut().flatten() {
            p[1] += 0.04;
        }
        assert!(
            repair_lateral_sampling_steps(&mut unrelated, &mut synthetic, Default::default())
                .is_empty()
        );
        assert!(
            !repair_lateral_sampling_steps(&mut points, &mut synthetic, Default::default())
                .is_empty()
        );
        assert_eq!(points[7], Some([0.5, 0.5]));
    }

    #[test]
    fn steep_descent_recovers_a_short_attenuated_rebound_but_not_a_remote_track() {
        let mut raw: Vec<_> = (0..8)
            .map(|i| Some([0.35, 0.52 + i as f64 * 0.03]))
            .collect();
        raw.extend(
            [
                [0.354, 0.757],
                [0.356, 0.764],
                [0.35, 0.635],
                [0.35, 0.656],
                [0.323, 0.712],
                [0.302, 0.726],
            ]
            .map(Some),
        );
        let mut points = raw.clone();
        points[8..].fill(None);
        let mut estimated = vec![false; raw.len()];
        raw[13] = Some([0.8, 0.726]);
        restore_short_rebounds(&raw, &mut points, &mut estimated, Default::default());
        assert!(points[8..].iter().all(Option::is_none));
        raw[13] = Some([0.302, 0.726]);
        restore_short_rebounds(&raw, &mut points, &mut estimated, Default::default());
        assert_eq!(&points[8..=9], &raw[8..=9]);
        assert_eq!(&estimated[8..], &[false, false, true, true, false, false]);
        assert!(points[10].unwrap()[1] > points[11].unwrap()[1]);
    }

    #[test]
    fn lateral_sampling_steps_do_not_move_a_rebound_into_free_flight() {
        let xy = [
            (266, 94),
            (263, 93),
            (263, 93),
            (260, 92),
            (251, 94),
            (249, 93),
            (245, 92),
            (244, 92),
            (237, 93),
            (232, 92),
            (229, 92),
            (226, 93),
            (224, 93),
            (222, 94),
            (282, 122),
            (205, 97),
            (202, 96),
            (201, 95),
            (197, 96),
            (194, 96),
            (189, 98),
            (187, 99),
            (187, 98),
            (170, 96),
            (170, 97),
            (169, 98),
            (166, 96),
            (163, 94),
            (160, 92),
            (158, 89),
            (152, 88),
            (149, 87),
            (144, 85),
            (141, 84),
            (138, 82),
            (134, 81),
            (131, 80),
        ];
        for sign in [1., -1.] {
            let samples = xy
                .iter()
                .enumerate()
                .map(|(frame, &(x, y))| ScoredBallSample {
                    frame,
                    point: [0.5 + sign * (x as f64 - 200.) / 512., y as f64 / 288.],
                    confidence: if (14..=15).contains(&frame) {
                        0.21
                    } else {
                        0.5
                    },
                })
                .collect::<Vec<_>>();
            let motion =
                stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
            let points = motion
                .points
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let [x, y] = p.unwrap();
                    crate::motion::BallObservation {
                        frame: i as i64,
                        x: x * 2160.,
                        y: y * 3840.,
                    }
                })
                .collect::<Vec<_>>();
            let events = crate::motion::trajectory_direction_breaks(&points, Default::default());
            assert_eq!(events.iter().map(|e| e.frame).collect::<Vec<_>>(), [23]);
            assert!(points[11..=17]
                .windows(2)
                .all(|p| p[0].y <= p[1].y && (p[0].x - p[1].x) * sign > 0.));
            assert!(points[20..=23].windows(2).all(|p| p[0].y < p[1].y));
            assert!(points[23..=26].windows(2).all(|p| p[0].y > p[1].y));
        }
    }

    #[test]
    fn displaced_plateau_requires_a_consistent_approach_and_departure() {
        let points = [
            Some([0.3, 0.38]),
            Some([0.3, 0.40]),
            Some([0.3, 0.42]),
            None,
            None,
            Some([0.3, 0.48]),
            None,
            Some([0.34, 0.48]),
            Some([0.34, 0.48]),
            Some([0.3, 0.41]),
            Some([0.3, 0.40]),
            Some([0.3, 0.39]),
        ];
        assert_eq!(recent_motion_anchor(&points, 8, 9, 0.12), Some(5));
        for (frame, point) in [(0, [0.3, 0.45]), (10, [0.38, 0.40]), (11, [0.3, 0.42])] {
            let mut unrelated = points;
            unrelated[frame] = Some(point);
            assert_eq!(recent_motion_anchor(&unrelated, 8, 9, 0.12), None);
        }
    }

    #[test]
    fn vertical_return_after_a_displaced_plateau_preserves_the_rising_branch() {
        let coords = [
            (77, 98),
            (76, 100),
            (73, 104),
            (70, 109),
            (67, 112),
            (65, 117),
            (65, 122),
            (65, 126),
            (62, 136),
            (357, 166),
            (357, 166),
            (356, 160),
            (57, 153),
            (354, 160),
            (73, 153),
            (73, 153),
            (57, 134),
            (58, 133),
            (54, 130),
            (67, 121),
            (66, 120),
            (66, 118),
            (67, 115),
            (70, 112),
            (71, 110),
        ];
        let samples = coords
            .iter()
            .enumerate()
            .map(|(frame, &(x, y))| ScoredBallSample {
                frame,
                point: [x as f64 / 512., y as f64 / 288.],
                confidence: if (8..=15).contains(&frame) || (18..=19).contains(&frame) {
                    0.28
                } else {
                    0.5
                },
            })
            .collect::<Vec<_>>();
        let motion = stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
        for i in [12, 16, 17, 18] {
            assert_eq!(motion.points[i], Some(samples[i].point));
            assert!(!motion.interpolated[i] && !motion.rejected_frames.contains(&i));
        }
        for i in 13..16 {
            assert!(motion.interpolated[i] && motion.rejected_frames.contains(&i));
            assert!(motion.points[i].unwrap()[1] < motion.points[i - 1].unwrap()[1]);
        }
        let points = motion
            .points
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let [x, y] = (*p)?;
                Some(crate::motion::BallObservation {
                    frame: i as i64,
                    x: x * 2160.,
                    y: y * 3840.,
                })
            })
            .collect::<Vec<_>>();
        let frames = crate::motion::trajectory_direction_breaks(&points, Default::default())
            .into_iter()
            .map(|e| e.frame)
            .collect::<Vec<_>>();
        assert_eq!(frames, [12]);
    }

    #[test]
    fn lateral_sticky_observations_do_not_hide_a_reception() {
        let samples = (0..42)
            .map(|frame| {
                let t = frame as f64;
                let point = if frame <= 14 {
                    [0.58 - 0.005 * t, 0.37 + 0.00055 * (t - 10.0).powi(2)]
                } else if frame <= 24 {
                    [
                        0.506 + if frame < 18 { 0.004 } else { 0.0 },
                        0.365 - 0.003 * (frame % 3) as f64,
                    ]
                } else {
                    [
                        0.466 + 0.0003 * (t - 25.0),
                        0.375 - 0.007 * (t - 25.0) + 0.00012 * (t - 25.0).powi(2),
                    ]
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence: if (15..=22).contains(&frame) {
                        0.23
                    } else {
                        0.45
                    },
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 42, BallStabilizerSettings::default()).unwrap();
        let observations = result
            .points
            .iter()
            .enumerate()
            .filter_map(|(frame, point)| {
                let [x, y] = (*point)?;
                Some(crate::motion::BallObservation {
                    frame: frame as i64,
                    x: x * 2160.0,
                    y: y * 3840.0,
                })
            })
            .collect::<Vec<_>>();
        let contacts = crate::motion::trajectory_direction_breaks(
            &observations,
            crate::motion::DirectionBreakConfig::default(),
        );
        assert!(
            contacts.iter().any(|c| (20..=24).contains(&c.frame)),
            "{contacts:?} {:?}",
            &result.points[14..30]
        );
        assert!(
            result.points[22].unwrap()[1] > 0.38,
            "{:?}",
            &result.points[14..30]
        );
        assert!(result.interpolated[22] && result.rejected_frames.contains(&22));
        assert_eq!(result.points[26], Some(samples[26].point));
        let unrelated = samples
            .iter()
            .map(|sample| {
                let mut s = *sample;
                if s.frame >= 25 {
                    s.point[0] -= 0.25;
                }
                s
            })
            .collect::<Vec<_>>();
        let no_join =
            stabilize_ball_motion(&unrelated, 42, BallStabilizerSettings::default()).unwrap();
        assert!(!no_join.interpolated[22] || no_join.points[22].unwrap()[1] < 0.38);
    }

    #[test]
    fn continuous_staircase_observations_recover_a_smooth_flight_without_losing_coverage() {
        let flight = |frame: usize| {
            let t = frame as f64;
            [0.2 + 0.006 * t, 0.5 - 0.020 * t + 0.0004 * t * t]
        };
        let samples = (0..50)
            .map(|frame| {
                let p = flight(frame);
                ScoredBallSample {
                    frame,
                    point: [(p[0] / 0.02).round() * 0.02, (p[1] / 0.025).round() * 0.025],
                    confidence: 0.4,
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 50, BallStabilizerSettings::default()).unwrap();
        assert!(result.points.iter().all(Option::is_some));
        let roughness = |points: &[[f64; 2]]| {
            points
                .windows(3)
                .map(|p| {
                    (p[0][0] - 2.0 * p[1][0] + p[2][0]).powi(2)
                        + (p[0][1] - 2.0 * p[1][1] + p[2][1]).powi(2)
                })
                .sum::<f64>()
        };
        let before = samples.iter().map(|s| s.point).collect::<Vec<_>>();
        let after = result.points.iter().copied().flatten().collect::<Vec<_>>();
        assert!(roughness(&after[8..42]) < 0.30 * roughness(&before[8..42]));
        for (frame, &point) in after.iter().enumerate().take(42).skip(8) {
            let expected = flight(frame);
            assert!((point[0] - expected[0]).hypot(point[1] - expected[1]) < 0.012);
            if point != before[frame] {
                assert!(result.interpolated[frame]);
                assert!(result.rejected_frames.contains(&frame));
            }
        }
        let mut completed = result.clone();
        completed
            .complete_segment_gaps(&[(0, 49)], BallStabilizerSettings::default())
            .unwrap();
        assert_eq!(completed.points, result.points);
        let clean = samples
            .iter()
            .map(|s| ScoredBallSample {
                point: flight(s.frame),
                ..*s
            })
            .collect::<Vec<_>>();
        let untouched =
            stabilize_ball_motion(&clean, 50, BallStabilizerSettings::default()).unwrap();
        assert!(untouched.rejected_frames.is_empty());
        assert_eq!(
            untouched.points,
            clean.iter().map(|s| Some(s.point)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn weak_noisy_rebound_is_reconstructed_without_moving_reliable_anchors() {
        let expected = |frame: usize| {
            let t = frame as f64 - 12.0;
            if t <= 0.0 {
                [0.25 + 0.004 * t, 0.33 + 0.006 * t]
            } else {
                [0.25 + 0.007 * t, 0.33 - 0.015 * t + 0.0007 * t * t]
            }
        };
        let samples = (0..30)
            .map(|frame| {
                let mut point = expected(frame);
                let noise = [0.0, -0.018, 0.011, 0.024, -0.015, 0.021];
                if (12..18).contains(&frame) {
                    point[1] += noise[frame - 12];
                }
                ScoredBallSample {
                    frame,
                    point,
                    confidence: if (12..18).contains(&frame) {
                        0.24
                    } else {
                        0.75
                    },
                }
            })
            .collect::<Vec<_>>();
        let motion =
            stabilize_ball_motion(&samples, 30, BallStabilizerSettings::default()).unwrap();
        for sample in &samples {
            let p = motion.points[sample.frame].unwrap();
            if sample.confidence >= 0.35 {
                assert_eq!(p, sample.point, "reliable frame {}", sample.frame);
                assert!(!motion.interpolated[sample.frame]);
            } else {
                assert!(
                    (p[1] - expected(sample.frame)[1]).abs() < 0.012,
                    "noisy frame {}: {p:?}",
                    sample.frame
                );
                if p != sample.point {
                    assert!(motion.interpolated[sample.frame]);
                    assert!(motion.rejected_frames.contains(&sample.frame));
                }
            }
        }
        assert!(motion.points[12].unwrap()[1] > motion.points[11].unwrap()[1]);
        assert!(motion.points[12].unwrap()[1] > motion.points[13].unwrap()[1]);
        let clean_samples = samples
            .iter()
            .map(|s| ScoredBallSample {
                point: expected(s.frame),
                ..*s
            })
            .collect::<Vec<_>>();
        let clean =
            stabilize_ball_motion(&clean_samples, 30, BallStabilizerSettings::default()).unwrap();
        for sample in clean_samples {
            assert_eq!(clean.points[sample.frame], Some(sample.point));
            assert!(!clean.interpolated[sample.frame]);
        }
        let observations = motion
            .points
            .iter()
            .enumerate()
            .filter_map(|(frame, p)| {
                let [x, y] = (*p)?;
                Some(crate::motion::BallObservation {
                    frame: frame as i64,
                    x: x * 2160.0,
                    y: y * 3840.0,
                })
            })
            .collect::<Vec<_>>();
        let contacts = crate::motion::trajectory_direction_breaks(
            &observations,
            crate::motion::DirectionBreakConfig::default(),
        );
        assert_eq!(contacts.len(), 1, "{contacts:?}");
        assert!(contacts[0].frame.abs_diff(12) <= 1, "{contacts:?}");
    }

    #[test]
    fn weak_sticky_ball_after_contact_is_repaired_from_outbound_flight() {
        let samples = (0..35)
            .map(|frame| {
                let t = frame as f64 - 18.0;
                let point = if frame < 13 {
                    [0.70, 0.410 + 0.006 * (t + 6.0)]
                } else if frame == 13 {
                    [0.70, 0.425]
                } else if frame <= 18 {
                    [0.70, 0.43 + 0.003 * (t + 1.0).max(0.0)]
                } else if frame < 21 {
                    [0.722, 0.433]
                } else if frame == 21 {
                    [0.695, 0.375]
                } else {
                    [0.684 - 0.009 * (t - 3.0), 0.435 - 0.02 * t]
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence: if (16..21).contains(&frame) { 0.25 } else { 0.6 },
                }
            })
            .collect::<Vec<_>>();
        let mut points = samples.iter().map(|s| Some(s.point)).collect::<Vec<_>>();
        let scores = samples.iter().map(|s| s.confidence).collect::<Vec<_>>();
        let mut synthetic = vec![false; points.len()];
        let repaired = repair_noisy_rebound_observations(
            &mut points,
            &scores,
            &mut synthetic,
            BallStabilizerSettings::default(),
        );
        assert!(!repaired.is_empty(), "{points:?}");
        assert!(points[20].unwrap()[1] < points[18].unwrap()[1] - 0.02);
        for sample in samples.iter().filter(|s| s.confidence >= 0.35) {
            assert_eq!(points[sample.frame], Some(sample.point));
            assert!(!synthetic[sample.frame]);
        }
    }

    #[test]
    fn upper_frame_exit_reconstructs_ballistic_arc() {
        let samples = (0..=48)
            .filter_map(|frame| {
                let t = frame as f64 - 24.0;
                let y = 0.00065 * t * t - 0.12;
                (y >= 0.0).then_some(ScoredBallSample {
                    frame,
                    point: [0.46 - 0.001 * frame as f64, y],
                    confidence: 0.9,
                })
            })
            .collect::<Vec<_>>();
        let motion = stabilize_ball_motion(
            &samples,
            50,
            BallStabilizerSettings {
                max_gap_frames: 27,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(motion.points[24].is_some_and(|p| p[1] < -0.07));
        assert!(motion.interpolated[24]);
        for sample in samples {
            assert_eq!(motion.points[sample.frame], Some(sample.point));
        }
        assert!(motion.points[49].is_none());
    }

    #[test]
    fn supported_raw_rebound_is_not_replaced_by_a_shorter_synthetic_arc() {
        let coords = [
            [0.55, 0.34],
            [0.55, 0.37],
            [0.55, 0.40],
            [0.55, 0.43],
            [0.55, 0.46],
            [0.55, 0.46],
            [0.55, 0.50],
            [0.55, 0.52],
            [0.55, 0.52],
            [0.54, 0.43],
            [0.53, 0.40],
            [0.52, 0.37],
            [0.51, 0.34],
        ];
        let raw = coords.map(Some);
        let mut points = raw;
        let mut synthetic = [false; 13];
        for i in 6..=8 {
            points[i] = Some([0.55, 0.46]);
            synthetic[i] = true;
        }
        let scores = [0.55; 13];
        recover_supported_contact_gaps(
            &raw,
            &mut points,
            &scores,
            &mut synthetic,
            BallStabilizerSettings::default(),
        );
        assert_eq!(&points[6..=8], &raw[6..=8]);
        assert!(synthetic[6..=8].iter().all(|v| !v));
    }

    #[test]
    fn supported_approach_gap_is_filled_before_visible_rebound() {
        let coords = [
            [0.40, 0.04],
            [0.40, 0.07],
            [0.40, 0.10],
            [0.40, 0.13],
            [0.40, 0.16],
            [0.40, 0.20],
            [0.41, 0.24],
            [0.41, 0.28],
            [0.41, 0.32],
            [0.41, 0.32],
            [0.42, 0.45],
            [0.42, 0.44],
            [0.42, 0.46],
            [0.42, 0.48],
            [0.42, 0.45],
        ];
        let raw = coords.map(Some);
        let mut points = raw;
        points[5..11].fill(None);
        let mut synthetic = [false; 15];
        let scores = [0.55; 15];
        recover_supported_contact_gaps(
            &raw,
            &mut points,
            &scores,
            &mut synthetic,
            BallStabilizerSettings::default(),
        );
        assert!(points[5..11].iter().all(Option::is_some));
        assert_eq!(&points[5..9], &raw[5..9]);
        assert!(synthetic[9] && synthetic[10]);
    }
    #[test]
    fn fast_continuous_flight_repairs_single_gap_despite_noisy_incoming_velocity() {
        let coords = [
            Some([0.910, 0.934]),
            Some([0.902, 0.896]),
            None,
            Some([0.852, 0.722]),
            Some([0.830, 0.660]),
            Some([0.809, 0.594]),
            Some([0.793, 0.535]),
            Some([0.768, 0.472]),
            Some([0.748, 0.431]),
            Some([0.732, 0.385]),
        ];
        let samples = coords
            .iter()
            .enumerate()
            .filter_map(|(frame, p)| {
                Some(ScoredBallSample {
                    frame,
                    point: (*p)?,
                    confidence: 0.6,
                })
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(&samples, coords.len(), Default::default()).unwrap();
        assert!(result.interpolated[2], "{:?}", result.points);
        let point = result.points[2].unwrap();
        assert!((point[0] - 0.876).abs() < 0.01 && (point[1] - 0.785).abs() < 0.015);
        assert_eq!(result.points[3], coords[3]);
        let mut unrelated = samples.clone();
        for sample in unrelated.iter_mut().filter(|s| s.frame >= 3) {
            sample.point[0] += 0.09;
        }
        let result = stabilize_ball_motion(&unrelated, coords.len(), Default::default()).unwrap();
        assert!(!result.interpolated[2]);
    }

    #[test]
    fn fast_rebound_replaces_weak_stationary_island_and_recovers_outbound_observations() {
        let coords = [
            (0.412, 0.226, 0.64),
            (0.414, 0.229, 0.64),
            (0.416, 0.236, 0.63),
            (0.420, 0.243, 0.64),
            (0.420, 0.253, 0.67),
            (0.422, 0.267, 0.66),
            (0.426, 0.278, 0.61),
            (0.430, 0.295, 0.68),
            (0.432, 0.309, 0.64),
            (0.436, 0.330, 0.61),
            (0.439, 0.351, 0.65),
            (0.443, 0.375, 0.56),
            (0.447, 0.396, 0.55),
            (0.449, 0.417, 0.55),
            (0.451, 0.451, 0.47),
            (0.459, 0.483, 0.49),
            (0.459, 0.486, 0.38),
            (0.459, 0.486, 0.25),
            (0.459, 0.486, 0.28),
            (0.457, 0.486, 0.30),
            (0.438, 0.417, 0.57),
            (0.430, 0.382, 0.60),
            (0.424, 0.354, 0.58),
            (0.416, 0.333, 0.65),
            (0.412, 0.306, 0.59),
            (0.404, 0.278, 0.53),
            (0.402, 0.267, 0.57),
            (0.395, 0.243, 0.62),
            (0.391, 0.233, 0.61),
            (0.385, 0.222, 0.67),
            (0.381, 0.212, 0.69),
            (0.377, 0.201, 0.65),
        ];
        let samples = coords
            .iter()
            .enumerate()
            .map(|(frame, &(x, y, confidence))| ScoredBallSample {
                frame,
                point: [x, y],
                confidence,
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(&samples, coords.len(), Default::default()).unwrap();
        assert!(
            result.points[13..=25].iter().all(Option::is_some),
            "{:?}",
            result.points
        );
        assert!(result.interpolated[16..20].iter().all(|&flag| flag));
        assert_eq!(result.points[20], Some([0.438, 0.417]));
        assert_eq!(result.points[21], Some([0.430, 0.382]));
        assert!(!result.interpolated[20] && !result.interpolated[21]);
        assert!(result.points[16..20].iter().flatten().any(|p| p[1] > 0.50));
        assert!((16..20).all(|i| result.rejected_frames.contains(&i)));
        use crate::touch_pipeline::{
            detect_ball_trajectory_touches, TouchBall, TouchFrame, INTERPOLATED_BALL_SOURCE,
        };
        let frames = result
            .points
            .iter()
            .enumerate()
            .map(|(frame, p)| TouchFrame {
                frame_index: frame as u64,
                players: Vec::new(),
                selected_ball: p.map(|[x, y]| TouchBall {
                    source_model: if result.interpolated[frame] {
                        INTERPOLATED_BALL_SOURCE
                    } else {
                        "vballnet"
                    }
                    .into(),
                    score: 0.8,
                    bbox_xyxy_norm: [x - 0.005, y - 0.005, x + 0.005, y + 0.005],
                }),
            })
            .collect::<Vec<_>>();
        let events = detect_ball_trajectory_touches(
            &frames,
            3840,
            2160,
            0,
            frames.len() as u64,
            Default::default(),
            None,
            None,
            &mut Vec::new(),
        )
        .unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.frame_index.abs_diff(16) <= 2 && !e.ball_occluded_at_contact),
            "{events:?}"
        );

        let raw = samples.iter().map(|s| Some(s.point)).collect::<Vec<_>>();
        let scores = samples.iter().map(|s| s.confidence).collect::<Vec<_>>();
        let mut accepted = raw.clone();
        let repairs =
            recover_supported_reception_gaps(&raw, &mut accepted, &scores, Default::default());
        assert!((16..20).all(|i| repairs.iter().any(|(frame, _)| *frame == i)));

        let mut unrelated = samples.clone();
        for sample in &mut unrelated[20..] {
            sample.point[0] += 0.18;
        }
        let result = stabilize_ball_motion(&unrelated, coords.len(), Default::default()).unwrap();
        assert!(!(16..20).all(|i| result.interpolated[i] && result.rejected_frames.contains(&i)));
    }

    #[test]
    fn slow_reception_recovers_after_weak_foreign_ball() {
        let coords = [
            (0.432, 0.254, 0.7),
            (0.427, 0.261, 0.7),
            (0.422, 0.270, 0.7),
            (0.416, 0.275, 0.7),
            (0.412, 0.281, 0.7),
            (0.410, 0.288, 0.7),
            (0.405, 0.294, 0.7),
            (0.406, 0.293, 0.39),
            (0.406, 0.289, 0.28),
            (0.404, 0.312, 0.23),
            (0.404, 0.312, 0.20),
            (0.665, 0.906, 0.17),
            (0.650, 0.877, 0.19),
            (0.650, 0.877, 0.27),
            (0.650, 0.877, 0.35),
            (0.648, 0.875, 0.36),
            (0.400, 0.278, 0.56),
            (0.400, 0.267, 0.64),
            (0.404, 0.253, 0.65),
            (0.406, 0.239, 0.67),
            (0.410, 0.225, 0.67),
            (0.412, 0.212, 0.66),
            (0.414, 0.201, 0.67),
            (0.418, 0.188, 0.65),
            (0.420, 0.181, 0.70),
            (0.424, 0.167, 0.70),
        ];
        let samples = coords
            .iter()
            .enumerate()
            .map(|(frame, &(x, y, confidence))| ScoredBallSample {
                frame,
                point: [x, y],
                confidence,
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(&samples, coords.len(), Default::default()).unwrap();
        assert!(
            result.points[6..=21].iter().all(Option::is_some),
            "{:?}",
            result.points
        );
        assert!(result.interpolated[11..16].iter().all(|&flag| flag));
        assert_eq!(result.points[16], Some([0.400, 0.278]));
        assert!(!result.interpolated[16]);
        assert!(result.points[7..16].iter().flatten().any(|p| p[1] > 0.315));
        let points = result
            .points
            .iter()
            .enumerate()
            .filter_map(|(frame, p)| {
                let [x, y] = (*p)?;
                Some(crate::motion::BallObservation {
                    frame: frame as i64,
                    x: x * 3840.0,
                    y: y * 2160.0,
                })
            })
            .collect::<Vec<_>>();
        let breaks = crate::motion::trajectory_direction_breaks(&points, Default::default());
        assert!(
            breaks.iter().any(|b| b.frame.abs_diff(11) <= 3),
            "{breaks:?}"
        );
    }

    #[test]
    fn supported_reception_survives_weak_detour_before_contact() {
        let coords = [
            (0.50, 0.29, 0.55),
            (0.505, 0.32, 0.55),
            (0.51, 0.365, 0.55),
            (0.515, 0.41, 0.55),
            (0.517, 0.414, 0.29),
            (0.55, 0.414, 0.32),
            (0.53, 0.54, 0.48),
            (0.533, 0.566, 0.48),
            (0.535, 0.58, 0.55),
            (0.536, 0.57, 0.55),
            (0.538, 0.56, 0.46),
            (0.538, 0.55, 0.36),
            (0.54, 0.445, 0.60),
            (0.541, 0.411, 0.60),
            (0.542, 0.377, 0.60),
            (0.543, 0.345, 0.60),
            (0.544, 0.315, 0.60),
            (0.545, 0.287, 0.60),
            (0.546, 0.261, 0.60),
            (0.547, 0.237, 0.60),
        ];
        let samples = coords
            .iter()
            .enumerate()
            .map(|(frame, &(x, y, confidence))| ScoredBallSample {
                frame,
                point: [x, y],
                confidence,
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(&samples, coords.len(), Default::default()).unwrap();
        assert_eq!(result.points[8], Some([0.535, 0.58]), "{:?}", result.points);
        assert!(!result.interpolated[8]);
        let points = result
            .points
            .iter()
            .enumerate()
            .filter_map(|(frame, point)| {
                let [x, y] = (*point)?;
                Some(crate::motion::BallObservation {
                    frame: frame as i64,
                    x: x * 3840.0,
                    y: y * 2160.0,
                })
            })
            .collect::<Vec<_>>();
        let breaks = crate::motion::trajectory_direction_breaks(&points, Default::default());
        assert!(
            breaks.iter().any(|b| b.frame.abs_diff(8) <= 2),
            "{breaks:?}"
        );
    }
    #[test]
    fn fast_rebound_survives_short_interleaved_false_ball_island() {
        let samples = (0..53)
            .map(|frame| {
                let t = frame as f64;
                let y = match frame {
                    0..=18 => 0.025 + 0.019 * t + 0.00115 * t * t,
                    19 => 0.75,
                    20 => 0.825,
                    21 => 0.82,
                    22..=24 => 0.675 - 0.055 * (t - 22.0),
                    25..=27 => 0.76,
                    28..=42 => 0.355 - 0.047 * (t - 28.0) + 0.0017 * (t - 28.0).powi(2),
                    _ => 0.03 + 0.0015 * (t - 42.0).powi(2),
                };
                ScoredBallSample {
                    frame,
                    point: [0.42 + 0.0065 * t.min(20.0) + 0.001 * (t - 20.0).max(0.0), y],
                    confidence: 0.6,
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 53, BallStabilizerSettings::default()).unwrap();
        assert!(
            result.points[20].is_some_and(|p| p[1] > 0.8),
            "{:?}",
            &result.points[17..43]
        );
        assert!(result.points[24].is_some_and(|p| p[1] < 0.60));
        assert!(result.points[30].is_some_and(|p| p[1] < 0.35));
        assert!(result.rejected_frames.contains(&26));
        let points = result
            .points
            .iter()
            .enumerate()
            .filter_map(|(frame, point)| {
                let [x, y] = (*point)?;
                Some(crate::motion::BallObservation {
                    frame: frame as i64,
                    x: x * 1920.0,
                    y: y * 1080.0,
                })
            })
            .collect::<Vec<_>>();
        let breaks = crate::motion::trajectory_direction_breaks(&points, Default::default());
        assert!(
            breaks.iter().any(|e| (18..=22).contains(&e.frame)),
            "{breaks:?}"
        );
    }

    #[test]
    fn ball_stabilizer_does_not_panic_when_adjacent_segment_windows_share_a_rejected_island() {
        let mut samples = Vec::new();
        for (start, end, x, y) in [
            (0, 3, 0.20, 0.30),
            (8, 10, 0.80, 0.78),
            (15, 18, 0.23, 0.32),
            (23, 26, 0.55, 0.39),
        ] {
            for frame in start..=end {
                samples.push(ScoredBallSample {
                    frame,
                    point: [x + (frame - start) as f64 * 0.003, y],
                    confidence: 0.82,
                });
            }
        }
        let result = stabilize_ball_motion(&samples, 27, BallStabilizerSettings::default())
            .expect("overlapping segment windows must not access removed observations");
        assert!((8..=10).all(|frame| result.rejected_frames.contains(&frame)));
        assert!(result.points[15].is_some());
    }
    #[test]
    fn idle_source_switch_removes_remote_prefix_without_losing_flight() {
        let samples = (0..100)
            .map(|frame| ScoredBallSample {
                frame,
                point: if frame < 60 {
                    [0.93 + (frame % 3) as f64 * 0.002, 0.58]
                } else {
                    [
                        0.41 + (frame - 60) as f64 * 0.002,
                        0.90 - (frame - 60) as f64 * 0.012,
                    ]
                },
                confidence: 0.9,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 100, BallStabilizerSettings::default()).unwrap();
        assert!(result.points[..60].iter().all(Option::is_none));
        assert!(result.rejected_frames.contains(&59));
        assert!(result.points[60..].iter().all(Option::is_some));
        assert!(!result.interpolated[..60].iter().any(|&v| v));
    }

    #[test]
    fn idle_source_switch_survives_two_frame_remote_glitch() {
        let samples = (0..100)
            .map(|frame| ScoredBallSample {
                frame,
                point: match frame {
                    35..=36 => [0.25, 0.82],
                    0..=59 => [0.93 + (frame % 3) as f64 * 0.002, 0.58],
                    _ => [
                        0.41 + (frame - 60) as f64 * 0.002,
                        0.90 - (frame - 60) as f64 * 0.012,
                    ],
                },
                confidence: 0.9,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 100, BallStabilizerSettings::default()).unwrap();
        assert!(result.points[..60].iter().all(Option::is_none));
        assert!(result.points[60..].iter().all(Option::is_some));
        assert!(!result.interpolated[..60].iter().any(|&v| v));
    }

    #[test]
    fn idle_lock_rejects_remote_motion_that_returns_to_original_ball() {
        let samples = (0..100)
            .map(|frame| ScoredBallSample {
                frame,
                point: if (45..60).contains(&frame) {
                    [0.20 + (frame - 45) as f64 * 0.008, 0.35]
                } else {
                    [0.85, 0.75]
                },
                confidence: 0.9,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 100, BallStabilizerSettings::default()).unwrap();
        assert!(result.rejected_frames.contains(&45));
        assert!(result.points[45].is_none());
    }
    #[test]
    fn quantized_incoming_flight_survives_dropout_before_observed_rebound() {
        let coords = [
            Some([0.40, 0.30]),
            Some([0.40, 0.32]),
            Some([0.40, 0.34]),
            Some([0.40, 0.36]),
            Some([0.40, 0.36]),
            None,
            Some([0.40, 0.414]),
            Some([0.42, 0.445]),
            Some([0.42, 0.465]),
            Some([0.42, 0.482]),
            Some([0.42, 0.488]),
            Some([0.42, 0.49]),
            Some([0.42, 0.488]),
            Some([0.42, 0.486]),
            Some([0.42, 0.462]),
            Some([0.42, 0.438]),
            Some([0.41, 0.415]),
            Some([0.41, 0.39]),
            Some([0.40, 0.37]),
            Some([0.40, 0.35]),
            Some([0.39, 0.33]),
            Some([0.39, 0.31]),
        ];
        let samples = coords
            .iter()
            .enumerate()
            .filter_map(|(frame, point)| {
                point.map(|point| ScoredBallSample {
                    frame,
                    point,
                    confidence: if (1..=4).contains(&frame) || (6..=10).contains(&frame) {
                        0.28
                    } else {
                        0.55
                    },
                })
            })
            .collect::<Vec<_>>();
        let mut points = coords;
        reject_unlinked_motion(&coords, &mut points, BallStabilizerSettings::default());
        assert_eq!(points[6], coords[6]);
        assert_eq!(points[11], coords[11]);
        let result =
            stabilize_ball_motion(&samples, coords.len(), BallStabilizerSettings::default())
                .unwrap();
        assert_eq!(result.points[11], coords[11]);
        assert!(!result.interpolated[11]);
    }

    #[test]
    fn ball_stabilizer_keeps_lock_through_long_false_detection_burst() {
        let samples = (0..66)
            .map(|frame| ScoredBallSample {
                frame,
                point: if (24..=31).contains(&frame) {
                    [0.84 + (frame - 24) as f64 * 0.004, 0.82]
                } else {
                    [0.20 + frame as f64 * 0.004, 0.36]
                },
                confidence: if (24..=31).contains(&frame) {
                    0.99
                } else {
                    0.07
                },
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 66, BallStabilizerSettings::default()).unwrap();
        for frame in 24..=31 {
            assert!(result.rejected_frames.contains(&frame), "frame {frame}");
            assert!(result.interpolated[frame], "frame {frame}");
            assert!(
                (result.points[frame].unwrap()[0] - (0.20 + frame as f64 * 0.004)).abs() < 0.01
            );
        }
        assert_eq!(result.confidence_frames, 66);
        assert_eq!(result.observed_frames, 58);
    }

    #[test]
    fn ball_stabilizer_rejects_physically_reachable_false_detour_that_rejoins() {
        let samples = (0..62)
            .map(|frame| ScoredBallSample {
                frame,
                point: if (22..=29).contains(&frame) {
                    [0.18 + frame as f64 * 0.003, 0.48]
                } else {
                    [0.18 + frame as f64 * 0.003, 0.39]
                },
                confidence: 0.85,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 62, BallStabilizerSettings::default()).unwrap();
        for frame in 22..=29 {
            assert!(result.rejected_frames.contains(&frame), "frame {frame}");
            assert!(result.interpolated[frame], "frame {frame}");
        }
        assert!(result.rejected_frames.iter().all(|f| (22..=29).contains(f)));
        assert_eq!(result.observed_frames, 54);
    }

    #[test]
    fn ball_stabilizer_keeps_touch_when_ball_crosses_old_prediction_once() {
        let y_after = [0.36, 0.42, 0.48, 0.37, 0.26, 0.15, 0.04];
        let samples = (0..28)
            .map(|frame| ScoredBallSample {
                frame,
                point: [
                    0.38,
                    if frame <= 20 {
                        0.30
                    } else {
                        y_after[frame - 21]
                    },
                ],
                confidence: 0.12,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 28, BallStabilizerSettings::default()).unwrap();
        assert!(
            result.rejected_frames.is_empty(),
            "{:?}",
            result.rejected_frames
        );
        assert!(result.interpolated.iter().all(|flag| !flag));
        assert_eq!(result.points[25], Some([0.38, 0.26]));
    }

    #[test]
    fn ball_stabilizer_retains_supported_abrupt_touch_direction_change() {
        let samples = (0..29)
            .map(|frame| ScoredBallSample {
                frame,
                point: if frame <= 17 {
                    [0.15 + frame as f64 * 0.027, 0.27]
                } else {
                    [0.15 + 17.0 * 0.027 - (frame - 17) as f64 * 0.047, 0.27]
                },
                confidence: 0.11,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 42, BallStabilizerSettings::default()).unwrap();
        assert!(
            result.rejected_frames.is_empty(),
            "{:?}",
            result.rejected_frames
        );
        assert_eq!(result.observed_frames, 29);
        assert_eq!(result.points[18], Some([0.15 + 17.0 * 0.027 - 0.047, 0.27]));
    }

    #[test]
    fn ball_stabilizer_rejects_remote_false_positives_before_interpolation() {
        let samples: Vec<_> = (0..42)
            .filter(|&frame| frame != 17 && frame != 18)
            .map(|frame| ScoredBallSample {
                frame,
                point: if frame == 12 || frame == 13 {
                    [0.92, 0.88]
                } else {
                    [0.2 + frame as f64 * 0.003, 0.3]
                },
                confidence: if frame == 5 { 0.50 } else { 0.9 },
            })
            .collect();
        let result =
            stabilize_ball_motion(&samples, 42, BallStabilizerSettings::default()).unwrap();
        assert!(result.rejected_frames.contains(&12));
        assert!(result.rejected_frames.contains(&13));
        assert!(result.points[5].is_some());
        assert!(result.points[12].is_some());
        assert!(result.interpolated[12]);
        assert!(result.interpolated[17]);
        assert!(result.interpolated[18]);
        assert!(!result.interpolated[14]);
        assert!(result.points[41].is_some());
    }

    #[test]
    fn ball_stabilizer_rejects_short_consistent_false_island() {
        let samples = (0..45)
            .map(|frame| ScoredBallSample {
                frame,
                point: if (18..=20).contains(&frame) {
                    [0.88 + (frame - 18) as f64 * 0.004, 0.8]
                } else {
                    [0.20 + frame as f64 * 0.004, 0.4]
                },
                confidence: 0.95,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 45, BallStabilizerSettings::default()).unwrap();
        for frame in 18..=20 {
            assert!(result.rejected_frames.contains(&frame));
            assert!(result.interpolated[frame]);
            assert!(result.points[frame].unwrap()[0] < 0.4);
        }
    }

    #[test]
    fn ball_stabilizer_rejects_interleaved_corner_false_detections() {
        let samples = (0..48)
            .map(|frame| {
                let (point, confidence) = match frame {
                    19 | 20 => ([0.932, 0.576], 0.63),
                    22 => ([0.934, 0.576], 0.67),
                    _ => (
                        [0.42 - frame as f64 * 0.004, 0.43 + frame as f64 * 0.005],
                        0.68,
                    ),
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence,
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 48, BallStabilizerSettings::default()).unwrap();
        for frame in [19, 20, 22] {
            assert!(
                result.rejected_frames.contains(&frame),
                "false corner detection at frame {frame} survived"
            );
            assert!(result.interpolated[frame]);
            assert!(result.points[frame].unwrap()[0] < 0.5);
        }
        for frame in [17, 18, 21, 23, 24] {
            assert!(!result.rejected_frames.contains(&frame));
            assert!(!result.interpolated[frame]);
        }
    }

    #[test]
    fn ball_stabilizer_keeps_real_sustained_corner_and_fast_motion() {
        for fast in [false, true] {
            let samples = (0..35)
                .map(|frame| ScoredBallSample {
                    frame,
                    point: if fast {
                        [0.06 + frame as f64 * 0.025, 0.12 + frame as f64 * 0.019]
                    } else {
                        [0.86 + frame as f64 * 0.002, 0.73 + frame as f64 * 0.002]
                    },
                    confidence: 0.72,
                })
                .collect::<Vec<_>>();
            let result =
                stabilize_ball_motion(&samples, 35, BallStabilizerSettings::default()).unwrap();
            assert!(result.rejected_frames.is_empty());
            assert_eq!(result.observed_frames, 35);
            assert!(result.interpolated.iter().all(|&value| !value));
        }
    }

    #[test]
    fn ball_stabilizer_rejects_recurrent_static_false_detection_in_any_image_area() {
        let mut samples = Vec::new();
        for frame in 0..900 {
            if (10..59).contains(&frame)
                || (180..226).contains(&frame)
                || (540..583).contains(&frame)
                || (750..775).contains(&frame)
            {
                samples.push(ScoredBallSample {
                    frame,
                    point: [
                        0.63 + (frame % 3) as f64 * 0.001,
                        0.55 + (frame % 4) as f64 * 0.001,
                    ],
                    confidence: 0.84,
                });
            } else if (300..343).contains(&frame) {
                samples.push(ScoredBallSample {
                    frame,
                    point: [0.15 + (frame - 300) as f64 * 0.004, 0.30],
                    confidence: 0.84,
                });
            }
        }
        let result =
            stabilize_ball_motion(&samples, 900, BallStabilizerSettings::default()).unwrap();
        for frame in [10, 25, 180, 200, 540, 560, 750] {
            assert!(result.rejected_frames.contains(&frame));
            assert_eq!(result.points[frame], None);
        }
        assert!((result.points[320].unwrap()[0] - 0.23).abs() < 1e-12);
        assert_eq!(result.points[320].unwrap()[1], 0.30);
    }

    #[test]
    fn ball_stabilizer_preserves_genuine_motion_through_a_recurrent_static_hotspot() {
        let mut samples = Vec::new();
        for frame in 0..900 {
            if (10..59).contains(&frame)
                || (180..226).contains(&frame)
                || (540..583).contains(&frame)
                || (750..775).contains(&frame)
            {
                samples.push(ScoredBallSample {
                    frame,
                    point: [0.63 + (frame % 3) as f64 * 0.001, 0.55],
                    confidence: 0.84,
                });
            } else if (310..321).contains(&frame) {
                samples.push(ScoredBallSample {
                    frame,
                    point: [0.505 + (frame - 310) as f64 * 0.025, 0.55],
                    confidence: 0.84,
                });
            }
        }
        let result =
            stabilize_ball_motion(&samples, 900, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.points[315], Some([0.63, 0.55]));
        assert!(!result.rejected_frames.contains(&315));
        assert!(!result.interpolated[315]);
    }

    #[test]
    fn ball_stabilizer_rejects_jittering_recurrent_hotspot_before_flight() {
        let mut samples = Vec::new();
        for frame in 0..900 {
            let point = if frame < 140 || (350..390).contains(&frame) || (700..760).contains(&frame)
            {
                [
                    0.932 + (frame % 3) as f64 * 0.002,
                    0.57 + (frame % 4) as f64 * 0.0055,
                ]
            } else if (140..172).contains(&frame) {
                [
                    0.408 + (frame - 140) as f64 * 0.002,
                    0.94 - (frame - 140) as f64 * 0.018,
                ]
            } else {
                continue;
            };
            samples.push(ScoredBallSample {
                frame,
                point,
                confidence: 0.8,
            });
        }
        let result =
            stabilize_ball_motion(&samples, 900, BallStabilizerSettings::default()).unwrap();
        assert!(result.points[..140].iter().all(Option::is_none));
        assert_eq!(result.points[140], Some([0.408, 0.94]));
        assert!(!result.interpolated[140]);
        assert!(!result.rejected_frames.contains(&140));
    }

    #[test]
    fn gap_rebound_uses_both_flights_instead_of_last_noisy_incoming_step() {
        let mut points = [
            Some([0.52, 0.32]),
            Some([0.516, 0.33]),
            Some([0.504, 0.345]),
            Some([0.50, 0.345]),
            Some([0.48, 0.342]),
            None,
            None,
            None,
            None,
            None,
            Some([0.456, 0.34]),
            Some([0.452, 0.333]),
            Some([0.448, 0.326]),
            Some([0.444, 0.319]),
            Some([0.440, 0.312]),
        ];
        let original = points;
        let inferred = interpolate_short_gaps_bounded(&mut points, 15);
        assert!(
            points[5..10].iter().flatten().any(|p| p[1] > 0.353),
            "{points:?}"
        );
        assert!(points[4..=10]
            .windows(2)
            .all(|p| p[1].unwrap()[0] <= p[0].unwrap()[0]));
        assert!(inferred[5..10].iter().all(|v| *v));
        assert_eq!(&points[..5], &original[..5]);
        assert_eq!(&points[10..], &original[10..]);
    }

    #[test]
    fn short_remote_glitch_does_not_hide_slow_reception_and_departure() {
        let samples = (0..100)
            .map(|frame| ScoredBallSample {
                frame,
                confidence: if (40..57).contains(&frame) { 0.15 } else { 0.6 },
                point: match frame {
                    0..=19 => [0.46, 0.36],
                    20..=39 => [
                        0.45 - (39 - frame) as f64 * 0.004,
                        0.35 - (39 - frame) as f64 * 0.007,
                    ],
                    40..=41 => [0.58, 0.66],
                    42..=56 => [0.46, 0.36],
                    57..=66 => [0.46, 0.36 + (frame - 57) as f64 * 0.003],
                    _ => [
                        0.46 + (frame - 66) as f64 * 0.006,
                        0.387 - (frame - 66) as f64 * 0.008,
                    ],
                },
            })
            .collect::<Vec<_>>();
        let m = stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
        assert_eq!(m.points[66], Some(samples[66].point));
        assert!(m.interpolated[40..42].iter().all(|v| *v));
        assert!(m.points[39..90].iter().all(Option::is_some));
        let mut stationary = samples
            .iter()
            .map(|sample| Some(sample.point))
            .collect::<Vec<_>>();
        stationary[42..].fill(Some([0.46, 0.36]));
        let rejected = reject_preexisting_remote_ball(&stationary, 0.12, 15);
        assert!(rejected.contains(&66));
    }

    #[test]
    fn short_remote_burst_does_not_lock_out_supported_returning_flight() {
        let mut points = vec![None; 130];
        for i in [3, 5, 20, 22] {
            points[i] = Some([0.45, 0.35]);
        }
        let coords = [
            [0.55, 0.31],
            [0.54, 0.32],
            [0.53, 0.33],
            [0.52, 0.34],
            [0.51, 0.35],
            [0.50, 0.35],
            [0.49, 0.36],
            [0.96, 0.88],
            [0.96, 0.88],
            [0.96, 0.88],
            [0.96, 0.88],
            [0.96, 0.80],
            [0.45, 0.35],
            [0.445, 0.343],
            [0.44, 0.336],
            [0.435, 0.329],
            [0.43, 0.322],
            [0.425, 0.315],
            [0.42, 0.308],
            [0.415, 0.301],
        ];
        for (i, point) in coords.into_iter().enumerate() {
            points[80 + i] = Some(point);
        }
        let rejected = reject_preexisting_remote_ball(&points, 0.12, 15);
        assert!(rejected.contains(&87));
        assert!(!rejected.contains(&92), "{rejected:?}");
    }

    #[test]
    fn ball_stabilizer_does_not_reacquire_preexisting_remote_ball_after_loss() {
        let samples = (0..100)
            .filter_map(|frame| {
                let point = match frame {
                    0..=19 => [0.28, 0.21 + (frame % 5) as f64 * 0.004],
                    40..=59 => [0.68 - (frame - 40) as f64 * 0.008, 0.25],
                    60 => [0.28, 0.215],
                    78..=99 => [
                        0.28 + (frame % 3) as f64 * 0.002,
                        0.21 + (frame % 5) as f64 * 0.005,
                    ],
                    _ => return None,
                };
                Some(ScoredBallSample {
                    frame,
                    point,
                    confidence: 0.8,
                })
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 100, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.points[59], Some([0.528, 0.25]));
        assert!(result.points[60..].iter().all(Option::is_none));
        assert!(result.rejected_frames.contains(&78));
        assert!(!result.interpolated[60..].iter().any(|&v| v));
    }

    #[test]
    fn ball_stabilizer_keeps_continuous_return_through_preexisting_ball_area() {
        let samples = (0..85)
            .filter_map(|frame| {
                let point = match frame {
                    0..=19 => [0.28, 0.21 + (frame % 5) as f64 * 0.004],
                    40..=84 => [0.68 - (frame - 40) as f64 * 0.01, 0.22],
                    _ => return None,
                };
                Some(ScoredBallSample {
                    frame,
                    point,
                    confidence: 0.8,
                })
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 85, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.points[80], Some([0.28, 0.22]));
        assert!(!result.rejected_frames.contains(&80));
    }

    #[test]
    fn ball_stabilizer_keeps_a_stationary_ball_seen_in_one_episode() {
        let samples = (15..70)
            .map(|frame| ScoredBallSample {
                frame,
                point: [
                    0.63 + (frame % 3) as f64 * 0.001,
                    0.55 + (frame % 4) as f64 * 0.001,
                ],
                confidence: 0.85,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 300, BallStabilizerSettings::default()).unwrap();
        assert!(result.rejected_frames.is_empty());
        assert_eq!(result.observed_frames, 55);
    }

    #[test]
    fn ball_stabilizer_rejects_short_static_island_with_one_previous_anchor() {
        let samples = (24..37)
            .map(|frame| ScoredBallSample {
                frame,
                point: if frame == 24 {
                    [0.553, 0.562]
                } else if (25..=27).contains(&frame) {
                    [0.562, 0.76 + (frame % 2) as f64 * 0.004]
                } else {
                    [
                        0.553 + (frame - 28) as f64 * 0.002,
                        0.354 - (frame - 28) as f64 * 0.035,
                    ]
                },
                confidence: 0.8,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 48, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.points[24], Some([0.553, 0.562]));
        assert_eq!(result.points[28], Some([0.553, 0.354]));
        for frame in 25..=27 {
            assert!(result.rejected_frames.contains(&frame), "frame {frame}");
            assert!(result.interpolated[frame]);
            let point = result.points[frame].unwrap();
            assert!(point[1] < 0.56 && point[1] > 0.35);
        }
        assert!(result
            .rejected_frames
            .iter()
            .all(|&frame| (25..=27).contains(&frame)));
    }

    #[test]
    fn weak_false_island_does_not_erase_a_supported_rebound() {
        let data = [
            (0.4727, 0.1944, 0.67),
            (0.4707, 0.2049, 0.65),
            (0.4707, 0.2188, 0.62),
            (0.4707, 0.2326, 0.65),
            (0.4668, 0.2465, 0.67),
            (0.4668, 0.2639, 0.65),
            (0.4648, 0.2812, 0.67),
            (0.4668, 0.2986, 0.53),
            (0.4668, 0.3090, 0.39),
            (0.4668, 0.3264, 0.326),
            (0.4805, 0.3125, 0.32),
            (0.4805, 0.3090, 0.327),
            (0.4785, 0.3056, 318.0 / 1000.0),
            (0.4785, 0.3056, 0.357),
            (0.4805, 0.3056, 0.38),
            (0.4766, 0.2917, 0.433),
            (0.4883, 0.3299, 0.322),
            (0.4961, 0.3229, 0.394),
            (0.4980, 0.3194, 0.518),
            (0.5039, 0.3125, 0.616),
            (0.5098, 0.3125, 0.599),
            (0.5117, 0.3090, 0.477),
            (0.5156, 0.3056, 0.339),
            (0.5254, 0.3021, 0.34),
            (0.5410, 0.2917, 0.382),
            (0.5410, 0.3021, 0.644),
            (0.5469, 0.3056, 0.684),
            (0.5508, 0.3090, 0.656),
        ];
        let samples = data
            .iter()
            .enumerate()
            .map(|(frame, &(x, y, confidence))| ScoredBallSample {
                frame,
                point: [x, y],
                confidence,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, data.len(), BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.points[9], Some(samples[9].point));
        assert_eq!(result.points[16], Some(samples[16].point));
        assert!(
            result.interpolated[10..16].iter().all(|&b| b),
            "{:?}",
            result.points
        );
        let peak = result.points[10..16]
            .iter()
            .flatten()
            .map(|p| p[1])
            .fold(0.0_f64, f64::max);
        assert!(peak > 0.345, "peak {peak}");
        let observations = result
            .points
            .iter()
            .enumerate()
            .filter_map(|(frame, point)| {
                point.map(|[x, y]| crate::motion::BallObservation {
                    frame: frame as i64,
                    x: x * 3840.0,
                    y: y * 2160.0,
                })
            })
            .collect::<Vec<_>>();
        let breaks = crate::motion::trajectory_direction_breaks(
            &observations,
            crate::motion::DirectionBreakConfig::default(),
        );
        assert!(
            breaks
                .iter()
                .any(|b| b.frame.abs_diff(11) <= 1 && b.motion.angle >= 90.0),
            "{breaks:?}"
        );
        assert!(
            result
                .rejected_frames
                .iter()
                .filter(|&&f| (10..16).contains(&f))
                .count()
                == 6
        );
        let strong = samples
            .iter()
            .cloned()
            .map(|mut p| {
                p.confidence = 0.9;
                p
            })
            .collect::<Vec<_>>();
        let protected =
            stabilize_ball_motion(&strong, data.len(), BallStabilizerSettings::default()).unwrap();
        assert!(!protected.interpolated[10..16].iter().all(|&b| b));
    }

    #[test]
    fn short_confirmed_rebound_gaps_preserve_the_turn() {
        for missing in 1..=4 {
            let samples = (0..=20)
                .filter(|frame| !(10..10 + missing).contains(frame))
                .map(|frame| {
                    let t = frame as f64 - 10.0;
                    let y = if t <= 0.0 {
                        0.54 + 0.022 * t
                    } else {
                        0.54 - 0.030 * t
                    };
                    ScoredBallSample {
                        frame,
                        point: [0.60 + 0.0015 * t, (y * 288.0).round() / 288.0],
                        confidence: 0.8,
                    }
                })
                .collect::<Vec<_>>();
            let result =
                stabilize_ball_motion(&samples, 21, BallStabilizerSettings::default()).unwrap();
            assert!(
                result.interpolated[10..10 + missing]
                    .iter()
                    .all(|&flag| flag),
                "gap {missing}: {:?}",
                result.points
            );
            let peak = result.points[9..=10 + missing]
                .iter()
                .flatten()
                .map(|p| p[1])
                .fold(0.0_f64, f64::max);
            assert!(
                peak > result.points[9].unwrap()[1] + 0.005,
                "gap {missing}: {peak}"
            );
            let points = result
                .points
                .iter()
                .enumerate()
                .filter_map(|(frame, point)| {
                    point.map(|p| crate::motion::BallObservation {
                        frame: frame as i64,
                        x: p[0] * 3840.0,
                        y: p[1] * 2160.0,
                    })
                })
                .collect::<Vec<_>>();
            let breaks = crate::motion::trajectory_direction_breaks(
                &points,
                crate::motion::DirectionBreakConfig::default(),
            );
            assert!(
                breaks.iter().any(|b| b.frame.abs_diff(10) <= 1),
                "gap {missing}: {breaks:?}"
            );
        }
    }
    #[test]
    fn ball_stabilizer_reconstructs_an_occluded_rebound_instead_of_erasing_it() {
        let samples = |offset: f64| {
            (407..=435)
                .filter(|frame| !(420..=427).contains(frame))
                .map(|frame| {
                    let t = (frame as i64 - 419) as f64;
                    ScoredBallSample {
                        frame,
                        point: [
                            (1035.0 + 2.5 * t + if frame > 419 { offset } else { 0.0 }) / 1920.0,
                            (if frame <= 419 {
                                820.0 + 48.0 * t + 0.15 * t * t
                            } else {
                                790.0 - 42.0 * t + 0.20 * t * t
                            }) / 1080.0,
                        ],
                        confidence: 0.85,
                    }
                })
                .collect::<Vec<_>>()
        };
        let result =
            stabilize_ball_motion(&samples(0.0), 436, BallStabilizerSettings::default()).unwrap();
        for frame in 420..=427 {
            assert!(
                result.interpolated[frame],
                "missing synthetic frame {frame}"
            );
            assert!(result.points[frame].is_some());
        }
        assert!(result.points[419].unwrap()[1] > result.points[418].unwrap()[1]);
        assert!(result.points[420].unwrap()[1] < result.points[419].unwrap()[1]);
        assert!(result.points[429].unwrap()[1] < result.points[428].unwrap()[1]);
        assert!(!result.interpolated[419]);
        assert!(!result.interpolated[428]);

        let switched =
            stabilize_ball_motion(&samples(260.0), 436, BallStabilizerSettings::default()).unwrap();
        assert!(!switched.interpolated[424]);
        assert!(switched.points[424].is_none());
        let apex = (407..=435)
            .filter(|frame| !(420..=427).contains(frame))
            .map(|frame| {
                let t = (frame as i64 - 420) as f64;
                ScoredBallSample {
                    frame,
                    point: [0.52, (350.0 + 0.20 * t * t) / 1080.0],
                    confidence: 0.90,
                }
            })
            .collect::<Vec<_>>();
        let smooth = stabilize_ball_motion(&apex, 436, BallStabilizerSettings::default()).unwrap();
        assert!(smooth.points[420..=427].iter().all(Option::is_some));
        assert!(smooth.points[418].unwrap()[1] > smooth.points[419].unwrap()[1]);
        assert!(smooth.points[429].unwrap()[1] > smooth.points[428].unwrap()[1]);
    }
    #[test]
    fn one_rally_keeps_a_continuous_ball_without_bridging_between_rallies() {
        let points = (0..20)
            .map(|frame| {
                let t = frame as f64;
                if (8..11).contains(&frame) {
                    None
                } else if frame < 8 {
                    Some([0.3 + 0.003 * t, 0.6 - 0.001 * t])
                } else {
                    Some([0.44 + 0.004 * (t - 11.0), 0.38 - 0.009 * (t - 11.0)])
                }
            })
            .collect::<Vec<_>>();
        let mut motion = StabilizedBallMotion {
            points,
            interpolated: vec![false; 20],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 17,
            observed_frames: 17,
        };
        let before = motion.clone();
        let settings = BallStabilizerSettings::default();
        assert_eq!(
            motion
                .complete_segment_gaps(&[(0, 7), (11, 19)], settings)
                .unwrap(),
            0
        );
        assert_eq!(motion.points, before.points);
        assert_eq!(
            motion.complete_segment_gaps(&[(0, 19)], settings).unwrap(),
            3
        );
        assert!(motion.points.iter().all(Option::is_some));
        assert!(motion.interpolated[8..11].iter().all(|&v| v));
        assert_eq!(motion.observed_frames, before.observed_frames);
        assert_eq!(motion.points[7], before.points[7]);
        assert_eq!(motion.points[11], before.points[11]);
    }

    #[test]
    fn rally_completion_reconstructs_one_flight_without_synthetic_zigzag_anchors() {
        let flight = |frame: usize| {
            let t = frame as f64;
            [0.4 + 0.003 * t, 0.2 + 0.005 * t + 0.0005 * t * t]
        };
        let mut points = (0..12).map(|i| Some(flight(i))).collect::<Vec<_>>();
        let mut interpolated = vec![false; 12];
        points[4..8].fill(None);
        points[5] = Some([flight(5)[0] + 0.035, flight(5)[1]]);
        points[7] = Some([flight(7)[0] - 0.025, flight(7)[1]]);
        interpolated[5] = true;
        interpolated[7] = true;
        let mut motion = StabilizedBallMotion {
            points,
            interpolated,
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 8,
            observed_frames: 8,
        };
        assert_eq!(
            motion
                .complete_segment_gaps(&[(0, 11)], BallStabilizerSettings::default())
                .unwrap(),
            4
        );
        assert_eq!(
            motion
                .complete_segment_gaps(&[(0, 11)], BallStabilizerSettings::default())
                .unwrap(),
            0
        );
        motion.points[5] = Some([flight(5)[0] + 0.035, flight(5)[1]]);
        assert_eq!(
            motion
                .complete_segment_gaps(&[(0, 11)], BallStabilizerSettings::default())
                .unwrap(),
            1
        );
        for i in 0..12 {
            let point = motion.points[i].unwrap();
            let expected = flight(i);
            assert!((point[0] - expected[0]).hypot(point[1] - expected[1]) < 0.004);
            assert_eq!(motion.interpolated[i], (4..8).contains(&i));
        }
    }

    #[test]
    fn confirmed_rally_always_bridges_long_internal_loss() {
        let points = (0..100)
            .map(|i| {
                if (10..48).contains(&i) {
                    None
                } else {
                    Some([0.3 + i as f64 * 0.002, 0.25])
                }
            })
            .collect::<Vec<_>>();
        let mut motion = StabilizedBallMotion {
            points,
            interpolated: vec![false; 100],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 62,
            observed_frames: 62,
        };
        let settings = BallStabilizerSettings::default();
        assert_eq!(
            motion.complete_segment_gaps(&[(0, 99)], settings).unwrap(),
            38
        );
        assert_eq!(
            motion.complete_segment_gaps(&[(0, 99)], settings).unwrap(),
            0
        );
        assert_eq!(
            motion
                .rally_continuity(&[(0, 99)], settings)
                .unwrap()
                .internal_gap_count,
            0
        );
        assert!(motion.interpolated[10..48].iter().all(|&v| v));
        assert_eq!(motion.observed_frames, 62);
        assert!((motion.points[30].unwrap()[0] - 0.36).abs() < 1e-10);
    }

    #[test]
    fn rally_completion_bridges_every_internal_gap_between_observed_anchors() {
        let points = vec![
            None,
            Some([0.1, 0.1]),
            None,
            Some([0.9, 0.9]),
            None,
            None,
            None,
            Some([0.8, 0.8]),
            None,
            Some([0.7, 0.8]),
            None,
        ];
        let mut motion = StabilizedBallMotion {
            points,
            interpolated: vec![false; 11],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 4,
            observed_frames: 4,
        };
        let settings = BallStabilizerSettings {
            max_gap_frames: 2,
            ..BallStabilizerSettings::default()
        };
        assert_eq!(
            motion.complete_segment_gaps(&[(0, 10)], settings).unwrap(),
            5
        );
        assert!(motion.points[0].is_none());
        assert!(motion.points[10].is_none());
        for frame in [2, 4, 5, 6, 8] {
            assert!(motion.points[frame].is_some(), "frame {frame}");
            assert!(motion.interpolated[frame], "frame {frame}");
        }
        assert_eq!(motion.points[2], Some([0.5, 0.5]));
        assert_eq!(
            motion.complete_segment_gaps(&[(0, 10)], settings).unwrap(),
            0
        );
    }

    #[test]
    fn rally_continuity_counts_only_internal_short_gaps_and_keeps_edge_context_separate() {
        let motion = StabilizedBallMotion {
            points: vec![
                None,
                Some([0.3, 0.4]),
                None,
                None,
                Some([0.4, 0.5]),
                None,
                Some([0.5, 0.5]),
                None,
            ],
            interpolated: vec![false, false, false, false, true, false, false, false],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 2,
            observed_frames: 2,
        };
        let stats = motion
            .rally_continuity(
                &[(0, 7)],
                BallStabilizerSettings {
                    max_gap_frames: 1,
                    ..BallStabilizerSettings::default()
                },
            )
            .unwrap();
        assert_eq!(
            stats,
            RallyContinuityStats {
                frames: 8,
                observed_frames: 2,
                interpolated_frames: 1,
                missing_frames: 5,
                edge_missing_frames: 2,
                internal_gap_count: 2,
                short_internal_gap_count: 1,
                short_internal_missing_frames: 1,
            }
        );
        assert!(motion
            .rally_continuity(&[(0, 4), (4, 7)], BallStabilizerSettings::default())
            .is_err());
    }

    #[test]
    fn short_missing_contact_sample_uses_supported_outgoing_flight() {
        let samples = (0..20)
            .filter(|&frame| frame != 10)
            .map(|frame| {
                let t = frame as f64;
                let point = if frame < 10 {
                    [0.30 + t * 0.001, 0.62 - t * 0.001]
                } else {
                    [0.322 + (t - 10.0) * 0.009, 0.53 - (t - 10.0) * 0.037]
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence: 0.65,
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 20, BallStabilizerSettings::default()).unwrap();
        let recovered = result.points[10].unwrap();
        assert!((recovered[1] - 0.53).abs() < 0.015);
        assert!(result.interpolated[10]);
    }

    #[test]
    fn abrupt_contact_keeps_the_first_supported_outgoing_ball_observation() {
        let samples = (0..20)
            .map(|frame| {
                let t = frame as f64;
                let point = if frame < 10 {
                    [0.30 + t * 0.001, 0.62 - t * 0.001]
                } else {
                    [0.322 + (t - 10.0) * 0.009, 0.53 - (t - 10.0) * 0.037]
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence: 0.65,
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 20, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.points[10], Some(samples[10].point));
        assert!(!result.interpolated[10]);
    }

    #[test]
    fn short_gap_with_noisy_boundary_motion_is_recovered() {
        let samples = (0..40)
            .filter(|f| !(15..30).contains(f))
            .map(|frame| {
                let t = frame as f64;
                let noise = if frame == 14 {
                    0.016
                } else if frame == 30 {
                    -0.015
                } else {
                    0.0
                };
                ScoredBallSample {
                    frame,
                    point: [0.2 + 0.006 * t, 0.3 + 0.002 * t + noise],
                    confidence: 0.8,
                }
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(
            &samples,
            40,
            BallStabilizerSettings {
                max_gap_frames: 15,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(result.points[15..30].iter().all(Option::is_some));
        assert!(result.interpolated[15..30].iter().all(|&v| v));
    }

    #[test]
    fn half_second_gap_at_hit_reconstructs_both_flights() {
        let samples = (0..60)
            .filter(|f| !(20..35).contains(f))
            .map(|frame| {
                let t = frame as f64 - 27.0;
                let point = if t <= 0.0 {
                    [0.55 + 0.009 * t, 0.6 + 0.012 * t]
                } else {
                    [0.55 + 0.014 * t, 0.6 - 0.008 * t]
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence: 0.9,
                }
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(
            &samples,
            60,
            BallStabilizerSettings {
                max_gap_frames: 15,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(result.interpolated[20..35].iter().all(|&v| v));
        assert!(result.points[20..35].iter().all(Option::is_some));
        assert!(result.points[27].unwrap()[1] > 0.57);
        assert_eq!(result.points[19], Some(samples[19].point));
        assert_eq!(result.points[35], Some(samples[20].point));
    }

    #[test]
    fn ball_stabilizer_keeps_real_turns_and_refuses_long_gaps() {
        let mut samples = Vec::new();
        for frame in (0..=80).filter(|f| !(30..=55).contains(f)) {
            let x = if frame <= 15 {
                0.20 + frame as f64 * 0.004
            } else {
                0.26 - (frame as f64 - 15.0) * 0.003
            };
            samples.push(ScoredBallSample {
                frame,
                point: [x, 0.35],
                confidence: 0.95,
            });
        }
        let result =
            stabilize_ball_motion(&samples, 81, BallStabilizerSettings::default()).unwrap();
        assert!(result.points[15].is_some());
        assert!(result.points[40].is_none());
        assert!(result.points[20].is_some());
    }

    #[test]
    fn isolated_clutter_cannot_launch_a_flight_into_a_distant_toss() {
        let samples = (0..70)
            .map(|frame| {
                let (point, confidence) = match frame {
                    0..=8 => ([0.59, 0.43], 0.12),
                    10 => ([0.11, 0.656], 0.38),
                    9..=17 => ([0.11, 0.632], 0.22),
                    18 => ([0.58, 0.424], 0.15),
                    19..=25 => ([0.19, 0.632], 0.14),
                    26 => ([0.205, 0.628], 0.19),
                    27..=55 => {
                        let t = frame as f64 - 41.0;
                        ([0.385 - 0.0007 * t, 0.274 + 0.00023 * t * t], 0.6)
                    }
                    _ => {
                        let t = (frame - 55) as f64;
                        ([0.375 - 0.003 * t, 0.319 - 0.007 * t + 0.0002 * t * t], 0.7)
                    }
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence,
                }
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
        assert!(
            result.points[9..27].iter().all(Option::is_none),
            "{:?}",
            &result.points[9..27]
        );
        assert!(result.interpolated[9..27].iter().all(|v| !v));
        assert!(result.rejected_frames.contains(&10));
        assert!(result.rejected_frames.contains(&23));
        assert!(result.points[27..].iter().all(Option::is_some));
        assert_eq!(result.points[55], Some(samples[55].point));
        assert_eq!(result.observed_count(), result.observed_frames);
    }

    #[test]
    fn isolated_anchor_needs_a_consistent_approach_or_departure() {
        for (x, speed, keep) in [(0.2, 0.06, true), (0.2, 0.01, true), (0.3, 0.01, false)] {
            let mut points = vec![
                Some([x, 0.4]),
                None,
                None,
                Some([0.2 + 3.0 * speed, 0.4]),
                Some([0.2 + 4.0 * speed, 0.4]),
                Some([0.2 + 5.0 * speed, 0.4]),
            ];
            for frame in [0, 5] {
                let mut filtered = points.clone();
                flight_estimation::reject_isolated_anchors(&mut filtered, &points, 0.12);
                assert_eq!(filtered[frame].is_some(), keep);
                points.reverse();
            }
        }
    }

    #[test]
    fn unsupported_remote_turn_does_not_connect_two_slow_tracks() {
        let mut points = vec![None; 45];
        points[..5].fill(Some([0.15, 0.32]));
        points[32] = Some([0.46, 0.45]);
        points[39..].fill(Some([0.26, 0.36]));
        let mut raw = points.clone();
        raw[5..18].fill(points[4]);
        raw[18..32].fill(points[32]);
        raw[33..39].fill(points[39]);
        let motion = StabilizedBallMotion {
            points: points.clone(),
            interpolated: vec![false; 45],
            rejected_frames: (5..32).chain(33..39).collect(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 45,
            observed_frames: 12,
        };
        let result = finish_ball_motion(motion, &raw, &[0.3; 45], Default::default()).unwrap();
        assert_eq!(result.points, points);
        assert!(result.interpolated.iter().all(|v| !v));
    }

    #[test]
    fn fast_flight_with_matching_boundary_speed_can_span_a_large_distance() {
        let points = vec![
            Some([0.11, 0.4]),
            Some([0.15, 0.4]),
            None,
            None,
            None,
            None,
            Some([0.35, 0.4]),
            Some([0.39, 0.4]),
        ];
        let motion = StabilizedBallMotion {
            points: points.clone(),
            interpolated: vec![false; 8],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 4,
            observed_frames: 4,
        };
        let result = finish_ball_motion(motion, &points, &[0.8; 8], Default::default()).unwrap();
        assert!(result.interpolated[2..6].iter().all(|v| *v));
        assert!(result.points.iter().all(Option::is_some));
    }

    #[test]
    fn a_vertical_jump_between_slow_flights_cannot_be_filled_by_the_final_pass() {
        let points = (0..15)
            .map(|i| match i {
                0..=5 => Some([0.4, 0.7 - 0.002 * i as f64]),
                9.. => Some([0.4, 0.4 - 0.002 * i as f64]),
                _ => None,
            })
            .collect::<Vec<_>>();
        let motion = StabilizedBallMotion {
            points: points.clone(),
            interpolated: vec![false; 15],
            rejected_frames: Vec::new(),
            flight_refined_frames: Vec::new(),
            confidence_frames: 12,
            observed_frames: 12,
        };
        let result = finish_ball_motion(motion, &points, &[0.8; 15], Default::default()).unwrap();
        assert_eq!(result.points, points);
        assert!(!result.interpolated.iter().any(|&v| v));
    }

    #[test]
    fn weak_foreign_prefix_cannot_block_a_supported_fast_flight() {
        let samples = (0..60)
            .map(|frame| {
                let (point, confidence) = if frame < 16 {
                    ([0.20 + frame as f64 * 0.001, 0.65], 0.09)
                } else {
                    (
                        [
                            0.85 - (frame - 16) as f64 * 0.009,
                            0.8 - (frame - 16) as f64 * 0.015,
                        ],
                        0.65,
                    )
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence,
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 60, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.points[16], Some(samples[16].point));
        assert_eq!(result.points[20], Some(samples[20].point));
        assert!(!result.interpolated[16]);
        assert!(result.points[10].is_none());
    }

    #[test]
    fn supported_weak_apex_is_not_erased_by_long_gap_reconstruction() {
        let samples = (0..61)
            .map(|frame| {
                let t = frame as f64 - 30.0;
                let point = if matches!(frame, 31 | 32 | 36) {
                    [0.83, 0.78]
                } else {
                    [
                        0.52 - t * 0.0015,
                        0.32 + 0.00008 * t * t + 0.00000010 * t.powi(4),
                    ]
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence: if (9..52).contains(&frame) { 0.19 } else { 0.72 },
                }
            })
            .collect::<Vec<_>>();
        let mut result =
            stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
        result
            .complete_segment_gaps(&[(0, 60)], Default::default())
            .unwrap();
        assert_eq!(result.points[30], Some(samples[30].point));
        assert!(!result.interpolated[30]);
        assert!(!result.rejected_frames.contains(&30));
        for frame in [31, 32, 36] {
            assert_ne!(result.points[frame], Some(samples[frame].point));
        }
    }

    #[test]
    fn isolated_weak_apex_candidate_cannot_restore_a_false_arc() {
        let samples = (0..61)
            .map(|frame| ScoredBallSample {
                frame,
                point: [
                    0.52 - frame as f64 * 0.0015,
                    if frame == 30 { 0.30 } else { 0.34 },
                ],
                confidence: if (9..52).contains(&frame) { 0.19 } else { 0.72 },
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
        assert_ne!(result.points[30], Some(samples[30].point));
        assert!(result.rejected_frames.contains(&30));
    }

    #[test]
    fn weak_motion_between_supported_flights_does_not_create_a_false_bridge() {
        let samples = (0..120)
            .map(|frame| {
                let (point, confidence) = if frame < 30 {
                    ([0.2 + frame as f64 * 0.003, 0.3], 0.65)
                } else if frame < 90 {
                    ([0.29 + (frame - 30) as f64 * 0.003, 0.3], 0.09)
                } else {
                    ([0.47 + (frame - 90) as f64 * 0.003, 0.3], 0.65)
                };
                ScoredBallSample {
                    frame,
                    point,
                    confidence,
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 120, BallStabilizerSettings::default()).unwrap();
        assert!(result.points[45..75].iter().all(Option::is_none));
        assert!(result.rejected_frames.contains(&60));
        assert!(result.points[10].is_some());
        assert!(result.points[100].is_some());
    }

    #[test]
    fn ball_stabilizer_accepts_continuous_low_confidence_observations() {
        let samples = (0..40)
            .map(|frame| ScoredBallSample {
                frame,
                point: [0.2 + frame as f64 * 0.003, 0.4],
                confidence: 0.08,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 40, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.confidence_frames, 40);
        assert_eq!(result.observed_frames, 40);
        assert!(result.rejected_frames.is_empty());
        assert!(result.points.iter().all(Option::is_some));
    }

    #[test]
    fn ball_stabilizer_rejects_remote_false_detection_even_at_high_confidence() {
        let samples = (0..42)
            .map(|frame| {
                let expected = [0.20 + frame as f64 * 0.004, 0.35];
                ScoredBallSample {
                    frame,
                    point: match frame {
                        12 => [expected[0] + 0.014, expected[1] + 0.012],
                        13 => [expected[0] - 0.012, expected[1] - 0.010],
                        22 => [0.92, 0.83],
                        _ => expected,
                    },
                    confidence: if frame == 22 { 0.99 } else { 0.06 },
                }
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 42, BallStabilizerSettings::default()).unwrap();
        for frame in [12, 13] {
            assert!(!result.rejected_frames.contains(&frame));
            assert!(!result.interpolated[frame]);
            assert_eq!(result.points[frame], Some(samples[frame].point));
        }
        assert!(result.rejected_frames.contains(&22));
        assert!(result.interpolated[22]);
        assert!((result.points[22].unwrap()[0] - (0.20 + 22.0 * 0.004)).abs() < 1e-9);
        assert_eq!(result.observed_frames, 41);
    }

    #[test]
    fn ball_stabilizer_does_not_require_strong_anchors() {
        let samples = (0..37)
            .map(|frame| ScoredBallSample {
                frame,
                point: [0.2 + frame as f64 * 0.003, 0.4],
                confidence: 0.05,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 37, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.observed_frames, 37);
        assert!(result.points.iter().all(Option::is_some));
        assert!(result.interpolated.iter().all(|&flag| !flag));
    }

    #[test]
    fn ball_stabilizer_does_not_bridge_long_gaps_or_extrapolate() {
        let samples = (0..44)
            .filter(|frame| !(6..=37).contains(frame))
            .map(|frame| ScoredBallSample {
                frame,
                point: [0.22 + frame as f64 * 0.002, 0.32],
                confidence: 0.05,
            })
            .collect::<Vec<_>>();
        let result =
            stabilize_ball_motion(&samples, 44, BallStabilizerSettings::default()).unwrap();
        for frame in [8, 15, 22, 31, 36] {
            assert_eq!(result.points[frame], None, "frame {frame}");
        }
        assert_eq!(result.observed_frames, 12);
        assert!(result.points[0].is_some());
        assert!(result.points[43].is_some());
    }

    #[test]
    fn ball_stabilizer_accepts_old_profile_without_reintroducing_confidence_gate() {
        let settings: BallStabilizerSettings = serde_json::from_str(
            r#"{"min_confidence":0.70,"max_gap_frames":12,"max_step_fraction":0.12}"#,
        )
        .unwrap();
        assert_eq!(
            settings,
            BallStabilizerSettings {
                max_gap_frames: 12,
                ..BallStabilizerSettings::default()
            }
        );
        assert!(!serde_json::to_string(&settings)
            .unwrap()
            .contains("min_confidence"));
        assert!(serde_json::from_str::<BallStabilizerSettings>(
            r#"{"unsupported_threshold":0.70}"#
        )
        .is_err());
        assert!(BallStabilizerSettings {
            max_gap_frames: 99,
            ..Default::default()
        }
        .validate()
        .is_err());
        let points = (5..9)
            .map(|frame| ScoredBallSample {
                frame,
                point: [0.25 + frame as f64 * 0.001, 0.4],
                confidence: 0.05,
            })
            .collect::<Vec<_>>();
        let result = stabilize_ball_motion(&points, 20, BallStabilizerSettings::default()).unwrap();
        assert_eq!(result.points[0], None);
        assert_eq!(result.points[19], None);
        assert_eq!(result.observed_frames, 4);
    }

    #[test]
    fn reconstruction_removes_single_false_ball_and_bridges_short_smooth_gaps() {
        let raw: Vec<_> = (0..65)
            .filter(|frame| ![27, 28].contains(frame))
            .map(|frame| {
                let t = frame as f64 - 32.0;
                crate::motion::BallObservation {
                    frame,
                    x: 580.0 + 4.0 * t + if frame == 18 { 1100.0 } else { 0.0 },
                    y: 230.0 + 0.16 * t * t,
                }
            })
            .collect();
        let restored = reconstruct_short_ball_motion(&raw, 1920, 1080, 28.0).unwrap();
        assert_eq!(restored.rejected_frames, [18]);
        assert!(restored.interpolated_frames.contains(&27));
        assert!(restored.interpolated_frames.contains(&28));
        assert!(restored.observations.iter().any(|p| p.frame == 18));
        assert!(restored.observations.iter().all(|p| p.x < 1000.0));
        for &frame in &[17, 19, 26, 29] {
            let before = raw.iter().find(|p| p.frame == frame).unwrap();
            let after = restored
                .observations
                .iter()
                .find(|p| p.frame == frame)
                .unwrap();
            assert!((before.x - after.x).abs() < 1e-9);
            assert!((before.y - after.y).abs() < 1e-9);
        }
    }

    #[test]
    fn reconstruction_never_extrapolates_or_bridges_an_unobserved_large_gap() {
        let raw: Vec<_> = (0..44)
            .filter(|frame| ![0, 22, 23, 24, 43].contains(frame))
            .map(|frame| crate::motion::BallObservation {
                frame,
                x: 450.0 + 2.0 * frame as f64,
                y: 240.0,
            })
            .collect();
        let restored = reconstruct_short_ball_motion(&raw, 1920, 1080, 28.0).unwrap();
        assert!(restored
            .interpolated_frames
            .iter()
            .all(|frame| ![0, 22, 23, 24, 43].contains(frame)));
        assert!(restored
            .observations
            .iter()
            .all(|p| ![0, 22, 23, 24, 43].contains(&p.frame)));
    }

    #[test]
    fn primary_gap_limit_counts_only_consecutive_frames_without_detections() {
        let settings = BallStabilizerSettings::default();
        assert_eq!(settings.max_gap_frames, 10);
        let samples = |missing: usize| {
            (0..64)
                .filter(|i| !(20..20 + missing).contains(i))
                .map(|frame| ScoredBallSample {
                    frame,
                    point: [0.2 + frame as f64 * 0.005, 0.3],
                    confidence: 0.9,
                })
                .collect::<Vec<_>>()
        };
        let accepted = stabilize_ball_motion(&samples(10), 64, settings).unwrap();
        assert!(accepted.interpolated[20..30].iter().all(|v| *v));
        let blocked = stabilize_ball_motion(&samples(11), 64, settings).unwrap();
        assert!(blocked.points[20..31].iter().all(Option::is_none));
        assert!(blocked.interpolated[20..31].iter().all(|v| !*v));
        let custom = BallStabilizerSettings {
            max_gap_frames: 11,
            ..settings
        };
        let allowed = stabilize_ball_motion(&samples(11), 64, custom).unwrap();
        assert!(allowed.interpolated[20..31].iter().all(|v| *v));
    }

    #[test]
    fn primary_estimates_noisy_flight_across_weak_detections_despite_small_gap_limit() {
        let samples = (0..96)
            .map(|frame| {
                let weak = (30..66).contains(&frame);
                let noise = if frame % 2 == 0 { 0.005 } else { -0.005 };
                ScoredBallSample {
                    frame,
                    point: [
                        0.2 + frame as f64 * 0.003,
                        if weak { 0.3 + noise } else { 0.3 },
                    ],
                    confidence: if weak { 0.09 } else { 0.9 },
                }
            })
            .collect::<Vec<_>>();
        let settings = BallStabilizerSettings {
            max_gap_frames: 2,
            ..Default::default()
        };
        let result = stabilize_ball_motion(&samples, 96, settings).unwrap();
        assert!(result.points[36..60]
            .iter()
            .all(|p| p.is_some_and(|p| (p[1] - 0.3).abs() < 0.004)));
        assert!(result.interpolated[36..60].iter().all(|v| *v));
        assert_eq!(result.observed_count(), result.observed_frames);
    }

    #[test]
    fn reconstruction_does_not_splice_two_flights_across_a_contact() {
        let raw: Vec<_> = (0..80)
            .filter(|frame| *frame != 41)
            .map(|frame| {
                let t = frame as f64 - 40.0;
                let rebound = t.max(0.0);
                crate::motion::BallObservation {
                    frame,
                    x: 900.0 - 3.0 * t,
                    y: 600.0 + 6.0 * t - 15.0 * rebound + 0.06 * t * t,
                }
            })
            .collect();
        let restored = reconstruct_short_ball_motion(&raw, 1920, 1080, 28.0).unwrap();
        assert!(!restored.interpolated_frames.contains(&41));
    }

    #[test]
    fn fills_only_interior_gaps_preserving_observations() {
        let mut points = [None, Some([0.2, 0.4]), None, None, Some([0.5, 0.4]), None];
        let flags = interpolate_short_gaps(&mut points);
        assert_eq!(flags, [false, false, true, true, false, false]);
        assert_eq!(points[0], None);
        assert_eq!(points[1], Some([0.2, 0.4]));
        assert!((points[2].unwrap()[0] - 0.3).abs() < 1e-12);
        assert!((points[3].unwrap()[0] - 0.4).abs() < 1e-12);
        assert_eq!(points[4], Some([0.5, 0.4]));
        assert_eq!(points[5], None);
    }

    #[test]
    fn does_not_bridge_long_missing_segments() {
        let mut points = vec![Some([0.2, 0.2])];
        points.extend([None; MAX_MISSING_BALL_FRAMES + 1]);
        points.push(Some([0.3, 0.2]));
        assert!(!interpolate_short_gaps(&mut points).iter().any(|flag| *flag));
        assert!(points[1..points.len() - 1].iter().all(Option::is_none));
    }

    #[test]
    fn does_not_join_implausible_switch_or_invalid_coordinates() {
        let mut points = [
            Some([0.05, 0.05]),
            None,
            Some([0.95, 0.95]),
            Some([f64::NAN, 0.3]),
            None,
            Some([0.6, 0.6]),
        ];
        assert!(!interpolate_short_gaps(&mut points).iter().any(|flag| *flag));
        assert_eq!(points[1], None);
        assert_eq!(points[4], None);
    }

    #[test]
    fn recovers_parabolic_flight_using_both_real_boundaries() {
        let flight = |i: usize| {
            let t = i as f64;
            [0.31 + 0.004 * t, 0.22 + 0.003 * t + 0.00045 * t * t]
        };
        let mut points = (0..18).map(|i| Some(flight(i))).collect::<Vec<_>>();
        for row in &mut points[5..=9] {
            *row = None;
        }
        let mask = interpolate_short_gaps(&mut points);
        for i in 5..=9 {
            assert!(mask[i]);
            let point = points[i].unwrap();
            let actual = flight(i);
            assert!((point[0] - actual[0]).abs() < 0.003);
            assert!((point[1] - actual[1]).abs() < 0.003);
        }
        assert!(!mask[4] && !mask[10]);
    }

    #[test]
    fn refuses_gap_with_hidden_velocity_reversal() {
        let mut points = [
            Some([0.20, 0.30]),
            Some([0.21, 0.30]),
            None,
            None,
            Some([0.24, 0.30]),
            Some([0.20, 0.30]),
        ];
        let mask = interpolate_short_gaps(&mut points);
        assert!(!mask.iter().any(|flag| *flag));
        assert!(points[2].is_none() && points[3].is_none());
    }

    #[test]
    fn refuses_ballistic_path_leaving_image_and_never_fills_tails() {
        let mut points = [
            None,
            Some([0.50, 0.016]),
            Some([0.50, 0.004]),
            None,
            None,
            None,
            Some([0.50, 0.004]),
            Some([0.50, 0.016]),
            None,
        ];
        let mask = interpolate_short_gaps(&mut points);
        assert!(!mask.iter().any(|flag| *flag));
        assert!(points[0].is_none() && points[8].is_none());
        assert!(points[3..6].iter().all(Option::is_none));
    }
    #[test]
    fn supported_flight_resumes_after_noisy_last_step() {
        let samples = (0..36)
            .map(|frame| ScoredBallSample {
                frame,
                confidence: 0.6,
                point: match frame {
                    0..=7 => [0.645 - frame as f64 * 0.01, 0.355 - frame as f64 * 0.006],
                    8 => [0.567, 0.299],
                    9 => [0.56, 0.296],
                    10 => [0.558, 0.296],
                    11..=16 => [0.98, 0.75],
                    _ => [
                        0.501 - (frame - 17) as f64 * 0.004,
                        0.334 - (frame - 17) as f64 * 0.001,
                    ],
                },
            })
            .collect::<Vec<_>>();
        let m = stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
        assert_eq!(m.points[17], Some(samples[17].point));
        assert!(m.interpolated[11..17].iter().all(|v| *v));
        assert!(m.points.iter().all(Option::is_some));
    }

    #[test]
    fn supported_flight_keeps_descent_after_lateral_jitter() {
        let samples = (0..25)
            .map(|frame| ScoredBallSample {
                frame,
                confidence: if (10..14).contains(&frame) { 0.2 } else { 0.6 },
                point: match frame {
                    10 => [0.61, 0.36],
                    11 => [0.598, 0.368],
                    16 => [0.51, 0.48],
                    0..=15 => [0.635, 0.07 + frame as f64 * 0.031],
                    _ => [
                        0.63 - (frame - 17) as f64 * 0.025,
                        0.595 - (frame - 17) as f64 * 0.021,
                    ],
                },
            })
            .collect::<Vec<_>>();
        let m = stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
        for i in [13, 14, 15, 17, 18] {
            assert_eq!(m.points[i], Some(samples[i].point), "{i}");
            assert!(!m.interpolated[i]);
        }
        assert!(m.interpolated[16]);
    }

    #[test]
    fn supported_flight_reclaims_a_previous_hotspot_across_a_remote_glitch() {
        let samples = (0..100)
            .map(|frame| ScoredBallSample {
                frame,
                confidence: if (50..54).contains(&frame) {
                    if frame == 53 {
                        0.4
                    } else {
                        0.15
                    }
                } else {
                    0.6
                },
                point: match frame {
                    0..=19 => [0.32, 0.29],
                    20..=39 | 50..=53 => [0.6, 0.35],
                    40..=49 => [0.32, 0.29 - (frame - 40) as f64 * 0.002],
                    _ => [0.33, 0.29 - (frame - 54) as f64 * 0.004],
                },
            })
            .collect::<Vec<_>>();
        let m = stabilize_ball_motion(&samples, samples.len(), Default::default()).unwrap();
        assert_eq!(m.points[49], Some(samples[49].point));
        assert!(m.interpolated[50..54].iter().all(|v| *v));
        assert_eq!(m.points[54], Some(samples[54].point));
        assert!(m.points[40..].iter().flatten().all(|p| p[0] < 0.4));
        let mut with_observation = samples.clone();
        with_observation[51].point = [0.324, 0.28];
        let recovered =
            stabilize_ball_motion(&with_observation, samples.len(), Default::default()).unwrap();
        assert_eq!(recovered.points[51], Some(with_observation[51].point));
        assert!(!recovered.interpolated[51]);
        assert!(!recovered.rejected_frames.contains(&51));
    }
}
