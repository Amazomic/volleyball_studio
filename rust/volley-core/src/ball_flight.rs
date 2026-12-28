use crate::{court_geometry::CourtTransform, motion::BallObservation};
use std::collections::BTreeMap;

pub(crate) const GRAVITY_HALF: f64 = 4.905;

#[derive(Clone, Copy)]
struct SpatialArc {
    fits: [[f64; 6]; 2],
    residual: f64,
}

fn flight_position(fit: [f64; 6], t: f64) -> [f64; 3] {
    [
        fit[0] + fit[3] * t,
        fit[1] + fit[4] * t,
        fit[2] + fit[5] * t - GRAVITY_HALF * t * t,
    ]
}

fn spatial_distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
}

pub fn spatial_link_supported(a: [f64; 3], b: [f64; 3]) -> bool {
    spatial_distance(a, b) <= 35.0 / 30.0 + 0.15
}

struct SpatialEstimator<'a> {
    court: &'a CourtTransform,
    points: &'a [BallObservation],
    projection: [[f64; 4]; 3],
    arcs: BTreeMap<(i64, bool), Option<SpatialArc>>,
}

impl<'a> SpatialEstimator<'a> {
    fn new(court: &'a CourtTransform, points: &'a [BallObservation]) -> Option<Self> {
        Some(Self {
            court,
            points,
            projection: court.spatial_projection()?,
            arcs: BTreeMap::new(),
        })
    }

    fn arc(&mut self, anchor: i64, before: bool) -> Option<SpatialArc> {
        let court = self.court;
        let points = self.points;
        let projection = self.projection;
        *self.arcs.entry((anchor, before)).or_insert_with(|| {
            let fits = crate::motion::ground_detector::consistent_contact_fits(
                points,
                anchor,
                before,
                &projection,
                [1.0, 1.0],
            )?;
            let (start, end) = if before {
                (anchor - 30, anchor)
            } else {
                (anchor, anchor + 30)
            };
            let lo = points.partition_point(|p| p.frame < start);
            let hi = points.partition_point(|p| p.frame <= end);
            let samples = points.get(lo..hi)?;
            let mut error = 0.0;
            for sample in samples {
                let p = flight_position(fits[1], (sample.frame - anchor) as f64 / 30.0);
                if p[2] < -0.5 || p[2] > 10.0 {
                    return None;
                }
                let image = court.project_world(p)?;
                error += (image[0] - sample.x).powi(2) + (image[1] - sample.y).powi(2);
            }
            Some(SpatialArc {
                fits,
                residual: (error / samples.len() as f64).sqrt(),
            })
        })
    }

    fn position(&mut self, frame: i64) -> Option<[f64; 3]> {
        self.candidate(frame).map(|c| c.position)
    }

    fn candidate(&mut self, frame: i64) -> Option<FlightCandidate> {
        let measured = self.points[self.points.binary_search_by_key(&frame, |p| p.frame).ok()?];
        let first = (frame - 24).div_euclid(6) * 6;
        let mut anchors: Vec<_> = (0..=8)
            .map(|i| first + i * 6)
            .filter(|a| (a - frame).abs() <= 24)
            .collect();
        if !anchors.contains(&frame) {
            anchors.push(frame);
        }
        let mut candidates = Vec::new();
        for anchor in anchors {
            for before in [true, false] {
                if (before && anchor < frame) || (!before && anchor > frame) {
                    continue;
                }
                let Some(arc) = self.arc(anchor, before) else {
                    continue;
                };
                let t = (frame - anchor) as f64 / 30.0;
                let a = flight_position(arc.fits[0], t);
                let b = flight_position(arc.fits[1], t);
                let disagreement = spatial_distance(a, b);
                if disagreement > 1.0
                    || b[0].abs() > 20.0
                    || b[1].abs() > 10.0
                    || !(0.0..=10.0).contains(&b[2])
                {
                    continue;
                }
                let Some(image) = self.court.project_world(b) else {
                    continue;
                };
                let residual = (image[0] - measured.x).hypot(image[1] - measured.y);
                if residual > 0.015 {
                    continue;
                }
                let score = arc.residual
                    + 0.0015 * disagreement
                    + 0.2 * residual
                    + 0.0001 * (t.abs() - 0.4).abs();
                candidates.push((score, b, flight_velocity(arc.fits[1], t)));
            }
        }
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        let &(score, best, velocity) = candidates.first()?;
        if candidates
            .iter()
            .skip(1)
            .any(|(s, p, _)| *s - score <= 0.0005 && spatial_distance(best, *p) > 2.0)
        {
            return None;
        }
        Some(FlightCandidate {
            position: best,
            velocity,
            cost: 0.9 + score * 100.0,
        })
    }
}

pub fn estimate_spatial_trajectory(
    court: &CourtTransform,
    points: &[BallObservation],
    frames: impl IntoIterator<Item = i64>,
) -> Vec<Option<[f64; 3]>> {
    let mut estimator = SpatialEstimator::new(court, points);
    frames
        .into_iter()
        .map(|frame| estimator.as_mut().and_then(|e| e.position(frame)))
        .collect()
}

pub fn estimate_spatial_position(
    court: &CourtTransform,
    points: &[BallObservation],
    frame: i64,
) -> Option<[f64; 3]> {
    SpatialEstimator::new(court, points)?.position(frame)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialBallSample {
    pub position: [f64; 3],
    pub interpolated: bool,
}

const SPATIAL_MAX_MISSING_FRAMES: i64 = 6;

#[derive(Clone, Copy)]
struct StabilizedArc {
    start: i64,
    end: i64,
    fit: [f64; 6],
    residual: f64,
}

impl StabilizedArc {
    fn at(self, frame: i64) -> [f64; 3] {
        flight_position(self.fit, (frame - self.start) as f64 / 30.0)
    }
}

fn fit_spatial_arc(
    court: &CourtTransform,
    projection: &[[f64; 4]; 3],
    samples: &[BallObservation],
) -> Option<StabilizedArc> {
    let start = samples.first()?.frame;
    let end = samples.last()?.frame;
    let span = end - start;
    if !(18..=60).contains(&span)
        || samples.len() * 10 < (span as usize + 1) * 7
        || samples
            .windows(2)
            .any(|p| !(1..=SPATIAL_MAX_MISSING_FRAMES + 1).contains(&(p[1].frame - p[0].frame)))
    {
        return None;
    }
    checked_flight_arc(court, projection, samples)
}

fn checked_flight_arc(
    court: &CourtTransform,
    projection: &[[f64; 4]; 3],
    samples: &[BallObservation],
) -> Option<StabilizedArc> {
    let start = samples.first()?.frame;
    let end = samples.last()?.frame;
    let span = end - start;
    let input = |p: &BallObservation| ((p.frame - start) as f64 / 30.0, [p.x, p.y]);
    let fit = fit_projected_ballistic_flight(projection, samples.iter().map(input))?;
    let even = fit_projected_ballistic_flight(projection, samples.iter().step_by(2).map(input))?;
    let odd =
        fit_projected_ballistic_flight(projection, samples.iter().skip(1).step_by(2).map(input))?;
    for frame in [start, start + span / 2, end] {
        let t = (frame - start) as f64 / 30.0;
        if spatial_distance(flight_position(even, t), flight_position(odd, t)) > 0.8 {
            return None;
        }
    }
    let arc = StabilizedArc {
        start,
        end,
        fit,
        residual: 0.0,
    };
    for frame in start..=end {
        let [x, y, z] = arc.at(frame);
        let vz = fit[5] - 2.0 * GRAVITY_HALF * (frame - start) as f64 / 30.0;
        if x.abs() > 20.0
            || y.abs() > 10.0
            || !(0.0..=10.0).contains(&z)
            || fit[3].hypot(fit[4]).hypot(vz) > 35.0
        {
            return None;
        }
    }
    if !ballistic_net_supported(court, arc.at(start), arc.at(end), span as f64 / 30.0) {
        return None;
    }
    let mut error = 0.0;
    for sample in samples {
        let image = court.project_world(arc.at(sample.frame))?;
        let residual = (image[0] - sample.x).hypot(image[1] - sample.y);
        if residual > 0.012 {
            return None;
        }
        error += residual * residual;
    }
    let rms = (error / samples.len() as f64).sqrt();
    (rms <= 0.005).then_some(StabilizedArc {
        residual: rms,
        ..arc
    })
}

#[derive(Clone, Copy)]
struct FlightCandidate {
    position: [f64; 3],
    velocity: [f64; 3],
    cost: f64,
}

fn flight_velocity(fit: [f64; 6], t: f64) -> [f64; 3] {
    [fit[3], fit[4], fit[5] - 2.0 * GRAVITY_HALF * t]
}

fn measured_at(points: &[BallObservation], frame: i64) -> Option<BallObservation> {
    points
        .binary_search_by_key(&frame, |p| p.frame)
        .ok()
        .map(|i| points[i])
}

fn image_supported(
    court: &CourtTransform,
    points: &[BallObservation],
    frame: i64,
    p: [f64; 3],
) -> bool {
    p[0].abs() <= 20.0
        && p[1].abs() <= 10.0
        && (0.0..=10.0).contains(&p[2])
        && court.project_world(p).is_some_and(|image| {
            measured_at(points, frame)
                .is_none_or(|m| (image[0] - m.x).hypot(image[1] - m.y) <= 0.012)
        })
}

fn ballistic_between(a: [f64; 3], b: [f64; 3], step: i64, n: i64) -> [f64; 3] {
    let t = step as f64 / 30.0;
    let duration = n as f64 / 30.0;
    let u = t / duration;
    [
        a[0] + u * (b[0] - a[0]),
        a[1] + u * (b[1] - a[1]),
        a[2] + u * (b[2] - a[2]) + GRAVITY_HALF * t * (duration - t),
    ]
}

fn ballistic_net_supported(
    court: &CourtTransform,
    a: [f64; 3],
    b: [f64; 3],
    duration: f64,
) -> bool {
    let Some(height) = court.estimated_net_height() else {
        return true;
    };
    if a[0] * b[0] >= 0.0 {
        return true;
    }
    let u = -a[0] / (b[0] - a[0]);
    let y = a[1] + u * (b[1] - a[1]);
    let z = a[2] + u * (b[2] - a[2]) + GRAVITY_HALF * duration * duration * u * (1.0 - u);
    clears_net_mesh(y, z, height)
}

fn clears_net_mesh(y: f64, z: f64, height: f64) -> bool {
    y.abs() > crate::court_geometry::COURT_WIDTH_M / 2.0 + 0.105
        || z < height - 1.0 - 0.105
        || z > height + 0.105
}

fn contact_image_supported(points: &[BallObservation], frame: i64) -> bool {
    let Some(p) = measured_at(points, frame) else {
        return false;
    };
    let Some(a) = (2..=4).rev().find_map(|d| measured_at(points, frame - d)) else {
        return false;
    };
    let Some(b) = (2..=4).rev().find_map(|d| measured_at(points, frame + d)) else {
        return false;
    };
    let va = [
        (p.x - a.x) / (frame - a.frame) as f64,
        (p.y - a.y) / (frame - a.frame) as f64,
    ];
    let vb = [
        (b.x - p.x) / (b.frame - frame) as f64,
        (b.y - p.y) / (b.frame - frame) as f64,
    ];
    let na = va[0].hypot(va[1]);
    let nb = vb[0].hypot(vb[1]);
    na.min(nb) > 0.001
        && ((va[0] * vb[0] + va[1] * vb[1]) / (na * nb) < 0.6 || na.min(nb) / na.max(nb) < 0.45)
}

fn flight_transition(
    court: &CourtTransform,
    points: &[BallObservation],
    start: i64,
    end: i64,
    a: FlightCandidate,
    b: FlightCandidate,
) -> Option<f64> {
    let n = end - start;
    let dt = n as f64 / 30.0;
    let d: [f64; 3] = std::array::from_fn(|i| b.position[i] - a.position[i]);
    if spatial_distance(a.position, b.position) > 35.0 * dt + 0.12 {
        return None;
    }
    let v0 = [d[0] / dt, d[1] / dt, d[2] / dt + GRAVITY_HALF * dt];
    let v1 = [v0[0], v0[1], v0[2] - 2.0 * GRAVITY_HALF * dt];
    let mismatch = spatial_distance(v0, a.velocity).max(spatial_distance(v1, b.velocity));
    if mismatch <= 5.0
        && spatial_distance(v0, [0.0; 3]) <= 35.0
        && spatial_distance(v1, [0.0; 3]) <= 35.0
        && ballistic_net_supported(court, a.position, b.position, dt)
        && (1..n).all(|step| {
            image_supported(
                court,
                points,
                start + step,
                ballistic_between(a.position, b.position, step, n),
            )
        })
    {
        return Some(mismatch * 0.25 + 0.2 * (n - 1) as f64);
    }
    if n == 1
        && (contact_image_supported(points, start)
            || contact_image_supported(points, end)
            || (a.position[2].min(b.position[2]) < 0.20
                && a.velocity[2] < 0.0
                && b.velocity[2] > 0.0))
    {
        let v = d.map(|x| x / dt);
        let dv: [f64; 3] = std::array::from_fn(|i| b.velocity[i] - a.velocity[i]);
        let denom = dv.iter().map(|x| x * x).sum::<f64>();
        let mix = if denom > 0.0 {
            v.iter()
                .zip(a.velocity)
                .zip(dv)
                .map(|((v, a), d)| (v - a) * d)
                .sum::<f64>()
                / denom
        } else {
            0.0
        };
        let expected = std::array::from_fn(|i| a.velocity[i] + mix.clamp(0.0, 1.0) * dv[i]);
        let error = spatial_distance(v, expected);
        if error < 5.0 {
            return Some(1.0 + error * 0.3);
        }
    }
    None
}

#[derive(Clone, Copy)]
struct PathNode {
    cost: f64,
    previous: Option<(usize, usize)>,
    connected: bool,
}

fn select_flight_path(
    court: &CourtTransform,
    observations: &[BallObservation],
    first: i64,
    candidates: &[Vec<FlightCandidate>],
) -> Vec<Option<SpatialBallSample>> {
    const MISSING_COST: f64 = 3.0;
    let mut paths: Vec<Vec<PathNode>> = Vec::with_capacity(candidates.len());
    let mut finish: Option<(f64, usize, usize)> = None;
    for (i, choices) in candidates.iter().enumerate() {
        let mut nodes = Vec::with_capacity(choices.len());
        for (index, &choice) in choices.iter().enumerate() {
            let mut node = PathNode {
                cost: MISSING_COST * i as f64 + choice.cost,
                previous: None,
                connected: false,
            };
            for n in 1..=i {
                let j = i - n;
                let gap = (n - 1) as f64;
                let dt = n as f64 / 30.0;
                for (k, &previous) in candidates[j].iter().enumerate() {
                    let prefix = paths[j][k].cost + choice.cost;
                    if prefix + gap * 1.6 >= node.cost
                        || spatial_distance(previous.position, choice.position) > 35.0 * dt + 0.12
                    {
                        continue;
                    }
                    if n <= SPATIAL_MAX_MISSING_FRAMES as usize + 1 {
                        if let Some(transition) = flight_transition(
                            court,
                            observations,
                            first + j as i64,
                            first + i as i64,
                            previous,
                            choice,
                        ) {
                            let cost = prefix + transition + gap * 1.6;
                            if cost < node.cost {
                                node = PathNode {
                                    cost,
                                    previous: Some((j, k)),
                                    connected: true,
                                };
                            }
                        }
                    }
                    if n >= 2 {
                        let cost = prefix + gap * MISSING_COST + 6.0;
                        if cost < node.cost {
                            node = PathNode {
                                cost,
                                previous: Some((j, k)),
                                connected: false,
                            };
                        }
                    }
                }
            }
            let complete_cost = node.cost + (candidates.len() - 1 - i) as f64 * MISSING_COST;
            if finish.is_none_or(|(cost, _, _)| complete_cost < cost) {
                finish = Some((complete_cost, i, index));
            }
            nodes.push(node);
        }
        paths.push(nodes);
    }
    let mut result = vec![None; candidates.len()];
    let mut current = finish.map(|(_, i, k)| (i, k));
    while let Some((i, k)) = current {
        let node = paths[i][k];
        let choice = candidates[i][k];
        result[i] = Some(SpatialBallSample {
            position: choice.position,
            interpolated: measured_at(observations, first + i as i64).is_none(),
        });
        if node.connected {
            if let Some((j, l)) = node.previous {
                let previous = candidates[j][l];
                for (step, sample) in result[j + 1..i].iter_mut().enumerate() {
                    *sample = Some(SpatialBallSample {
                        position: ballistic_between(
                            previous.position,
                            choice.position,
                            step as i64 + 1,
                            (i - j) as i64,
                        ),
                        interpolated: measured_at(observations, first + j as i64 + step as i64 + 1)
                            .is_none(),
                    });
                }
            }
        }
        current = node.previous;
    }
    result
}

fn fit_joint_flight(
    projection: &[[f64; 4]; 3],
    samples: impl IntoIterator<Item = BallObservation>,
    contact: i64,
) -> Option<[f64; 9]> {
    let mut normal = [[0.0; 10]; 9];
    for p in samples {
        let t = (p.frame - contact) as f64 / 30.0;
        for (axis, coordinate) in [p.x, p.y].into_iter().enumerate() {
            let q = std::array::from_fn::<_, 4, _>(|j| {
                projection[axis][j] - coordinate * projection[2][j]
            });
            let mut row = [0.0; 9];
            row[..3].copy_from_slice(&q[..3]);
            let offset = if t < 0.0 { 3 } else { 6 };
            for j in 0..3 {
                row[offset + j] = q[j] * t;
            }
            let rhs = -q[3] + q[2] * GRAVITY_HALF * t * t;
            for (i, &a) in row.iter().enumerate() {
                for (j, &b) in row.iter().enumerate() {
                    normal[i][j] += a * b;
                }
                normal[i][9] += a * rhs;
            }
        }
    }
    solve(normal)
}

fn joint_fit_side(fit: [f64; 9], before: bool) -> [f64; 6] {
    let offset = if before { 3 } else { 6 };
    [
        fit[0],
        fit[1],
        fit[2],
        fit[offset],
        fit[offset + 1],
        fit[offset + 2],
    ]
}

fn fit_contact_arcs(
    court: &CourtTransform,
    projection: &[[f64; 4]; 3],
    samples: &[BallObservation],
    contact: i64,
) -> Option<(StabilizedArc, StabilizedArc)> {
    let start = samples.first()?.frame;
    let end = samples.last()?.frame;
    if !(10..=30).contains(&(contact - start))
        || !(10..=30).contains(&(end - contact))
        || samples
            .windows(2)
            .any(|p| p[1].frame - p[0].frame > SPATIAL_MAX_MISSING_FRAMES + 1)
    {
        return None;
    }
    let left = samples.partition_point(|p| p.frame < contact);
    let right = samples.partition_point(|p| p.frame <= contact);
    if left * 10 < (contact - start) as usize * 7
        || (samples.len() - right) * 10 < (end - contact) as usize * 7
    {
        return None;
    }
    let fit = fit_joint_flight(projection, samples.iter().copied(), contact)?;
    let even = fit_joint_flight(projection, samples.iter().step_by(2).copied(), contact)?;
    let odd = fit_joint_flight(
        projection,
        samples.iter().skip(1).step_by(2).copied(),
        contact,
    )?;
    if spatial_distance([fit[3], fit[4], fit[5]], [fit[6], fit[7], fit[8]]) < 3.0 {
        return None;
    }
    for frame in [start, contact, end] {
        let t = (frame - contact) as f64 / 30.0;
        if spatial_distance(
            flight_position(joint_fit_side(even, t < 0.0), t),
            flight_position(joint_fit_side(odd, t < 0.0), t),
        ) > 1.0
        {
            return None;
        }
    }
    let incoming = joint_fit_side(fit, true);
    let outgoing = joint_fit_side(fit, false);
    for (f, a, b) in [(incoming, start, contact), (outgoing, contact, end)] {
        if !ballistic_net_supported(
            court,
            flight_position(f, (a - contact) as f64 / 30.0),
            flight_position(f, (b - contact) as f64 / 30.0),
            (b - a) as f64 / 30.0,
        ) {
            return None;
        }
    }
    for frame in start..=end {
        let t = (frame - contact) as f64 / 30.0;
        let f = if t < 0.0 { incoming } else { outgoing };
        let p = flight_position(f, t);
        if !image_supported(court, &[], frame, p)
            || spatial_distance(flight_velocity(f, t), [0.0; 3]) > 35.0
        {
            return None;
        }
    }
    let mut error = 0.0;
    for sample in samples {
        let t = (sample.frame - contact) as f64 / 30.0;
        let p = flight_position(if t < 0.0 { incoming } else { outgoing }, t);
        let image = court.project_world(p)?;
        let residual = (image[0] - sample.x).hypot(image[1] - sample.y);
        if residual > 0.015 {
            return None;
        }
        error += residual * residual;
    }
    let rms = (error / samples.len() as f64).sqrt();
    if rms > 0.0065 {
        return None;
    }
    let t = (start - contact) as f64 / 30.0;
    let p = flight_position(incoming, t);
    let v = flight_velocity(incoming, t);
    Some((
        StabilizedArc {
            start,
            end: contact,
            fit: [p[0], p[1], p[2], v[0], v[1], v[2]],
            residual: rms,
        },
        StabilizedArc {
            start: contact,
            end,
            fit: outgoing,
            residual: rms,
        },
    ))
}

fn append_arc_candidates(
    candidates: &mut BTreeMap<i64, Vec<FlightCandidate>>,
    arc: StabilizedArc,
    extra_cost: f64,
) {
    for frame in arc.start..=arc.end {
        let t = (frame - arc.start) as f64 / 30.0;
        candidates.entry(frame).or_default().push(FlightCandidate {
            position: arc.at(frame),
            velocity: flight_velocity(arc.fit, t),
            cost: 0.1 + arc.residual * 100.0 + 2.0 / (arc.end - arc.start) as f64 + extra_cost,
        });
    }
}

fn spatial_image_at_height(court: &CourtTransform, image: [f64; 2], z: f64) -> Option<[f64; 3]> {
    position_at_height(court.spatial_projection()?, image, z)
}

pub(crate) fn position_at_height(p: [[f64; 4]; 3], image: [f64; 2], z: f64) -> Option<[f64; 3]> {
    let a = p[0][0] - image[0] * p[2][0];
    let b = p[0][1] - image[0] * p[2][1];
    let c = p[1][0] - image[1] * p[2][0];
    let d = p[1][1] - image[1] * p[2][1];
    let e = image[0] * (p[2][2] * z + p[2][3]) - p[0][2] * z - p[0][3];
    let f = image[1] * (p[2][2] * z + p[2][3]) - p[1][2] * z - p[1][3];
    let det = a * d - b * c;
    if det.abs() < 1e-10 {
        return None;
    }
    let position = [(e * d - b * f) / det, (a * f - e * c) / det, z];
    position.iter().all(|v| v.is_finite()).then_some(position)
}

fn spatial_inside(position: [f64; 3]) -> bool {
    position.iter().all(|v| v.is_finite())
        && position[0].abs() <= 20.0
        && position[1].abs() <= 10.0
        && (0.0..=10.0).contains(&position[2])
}

fn spatial_image_near(
    court: &CourtTransform,
    image: [f64; 2],
    predicted: [f64; 3],
) -> Option<[f64; 3]> {
    let a = spatial_image_at_height(court, image, 0.0)?;
    let b = spatial_image_at_height(court, image, 1.0)?;
    let d: [f64; 3] = std::array::from_fn(|i| b[i] - a[i]);
    let numerator: f64 = d
        .iter()
        .enumerate()
        .map(|(i, v)| v * (predicted[i] - a[i]))
        .sum();
    let denominator: f64 = d.iter().map(|v| v * v).sum();
    let z = (numerator / denominator).clamp(0.0, 10.0);
    let p = std::array::from_fn(|i| a[i] + d[i] * z);
    spatial_inside(p).then_some(p)
}

fn spatial_flight_target(
    court: &CourtTransform,
    image: [f64; 2],
    predicted: [f64; 3],
) -> Option<[f64; 3]> {
    let Some(projected) = court
        .project_world(predicted)
        .filter(|_| spatial_inside(predicted))
    else {
        return spatial_image_near(court, image, predicted);
    };
    let error = (image[0] - projected[0]).hypot(image[1] - projected[1]);
    let tolerance = 0.003;
    if error <= tolerance {
        return Some(predicted);
    }
    let observed = spatial_image_near(court, image, predicted)?;
    let weight = ((error - tolerance) / tolerance).min(1.0);
    Some(std::array::from_fn(|k| {
        predicted[k] + weight * (observed[k] - predicted[k])
    }))
}

fn spatial_limited_step(from: [f64; 3], to: [f64; 3]) -> [f64; 3] {
    let distance = spatial_distance(from, to);
    let scale = if distance > 35.0 / 30.0 {
        (35.0 / 30.0) / distance
    } else {
        1.0
    };
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * scale)
}

fn spatial_fill_edge(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    result: &mut [Option<SpatialBallSample>],
    anchor: usize,
    indices: impl Iterator<Item = usize>,
    velocity: [f64; 3],
    direction: f64,
) {
    let origin = result[anchor].unwrap().position;
    let mut previous = origin;
    for i in indices {
        let dt = i.abs_diff(anchor) as f64 / 30.0 * direction;
        let t = dt.clamp(-0.4, 0.4);
        let predicted = [
            origin[0] + velocity[0] * t,
            origin[1] + velocity[1] * t,
            (origin[2] + velocity[2] * t - GRAVITY_HALF * t * t).clamp(0.0, 10.0),
        ];
        let target = image[i]
            .and_then(|p| {
                if dt.abs() <= 0.4 {
                    spatial_flight_target(court, p, predicted)
                } else {
                    spatial_image_near(court, p, previous)
                }
            })
            .unwrap_or(if dt.abs() <= 0.4 {
                [
                    predicted[0].clamp(-20.0, 20.0),
                    predicted[1].clamp(-10.0, 10.0),
                    predicted[2],
                ]
            } else {
                previous
            });
        previous = spatial_limited_step(previous, target);
        result[i] = Some(SpatialBallSample {
            position: previous,
            interpolated: true,
        });
    }
}

fn bend_score(image: &[Option<[f64; 2]>], center: usize) -> Option<f64> {
    let mut normal = [[0.; 6]; 4];
    let mut counts = [0usize; 2];
    let lo = center.saturating_sub(15);
    let hi = (center + 16).min(image.len());
    let samples = image[lo..hi].iter().enumerate().filter_map(|(i, p)| {
        let t = (i + lo) as f64 - center as f64;
        Some(([1., t, t * t, t.abs()], (*p)?))
    });
    for (row, p) in samples.clone() {
        if row[1] != 0. {
            counts[usize::from(row[1] > 0.)] += 1;
        }
        for (i, &a) in row.iter().enumerate() {
            for (j, &b) in row.iter().enumerate() {
                normal[i][j] += a * b;
            }
            normal[i][4] += a * p[0];
            normal[i][5] += a * p[1];
        }
    }
    if counts.into_iter().min()? < 4 {
        return None;
    }
    let mut impulse = 0.;
    let mut straight = 0.;
    let mut split = 0.;
    for axis in 0..2 {
        let full = solve::<4, 5>(std::array::from_fn(|i| {
            [
                normal[i][0],
                normal[i][1],
                normal[i][2],
                normal[i][3],
                normal[i][4 + axis],
            ]
        }))?;
        let base = solve::<3, 4>(std::array::from_fn(|i| {
            [
                normal[i][0],
                normal[i][1],
                normal[i][2],
                normal[i][4 + axis],
            ]
        }))?;
        impulse += (2. * full[3]).powi(2);
        for (row, p) in samples.clone() {
            let error = |fit: &[f64]| {
                (row.iter().zip(fit).map(|(x, y)| x * y).sum::<f64>() - p[axis]).powi(2)
            };
            straight += error(&base);
            split += error(&full);
        }
    }
    let gain = straight - split;

    (impulse > 0.006_f64.powi(2) && gain > 0.00012 && gain > split * 0.45)
        .then_some(gain / (split + 0.0004))
}

fn flight_knots(image: &[Option<[f64; 2]>]) -> Vec<usize> {
    let mut candidates: Vec<_> = (0..image.len())
        .filter_map(|i| Some((i, bend_score(image, i)?)))
        .collect();
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut knots = std::collections::BTreeSet::from([0, image.len() - 1]);
    for (i, _) in candidates {
        if knots.range(i.saturating_sub(9)..=i + 9).next().is_none() {
            let a = *knots.range(..i).next_back().unwrap();
            let b = *knots.range(i..).next().unwrap();
            if image[a..=i].iter().flatten().count() >= 4
                && image[i..=b].iter().flatten().count() >= 4
            {
                knots.insert(i);
            }
        }
    }
    knots.into_iter().collect()
}

#[derive(Default, Clone)]
struct FlightEquation {
    upper: [f64; 6],
    rhs: f64,
}

fn solve_flight_chain(mut equations: Vec<FlightEquation>) -> Option<Vec<[f64; 3]>> {
    let n = equations.len();
    for i in 0..n {
        let pivot = equations[i].upper[0];
        if pivot <= 1e-12 {
            return None;
        }
        equations[i].rhs /= pivot;
        for value in &mut equations[i].upper[1..] {
            *value /= pivot;
        }
        let (left, right) = equations.split_at_mut(i + 1);
        let row = &left[i];
        for (offset, other) in right.iter_mut().take(5).enumerate() {
            let scale = row.upper[offset + 1] * pivot;
            for (v, &coefficient) in other.upper.iter_mut().zip(&row.upper[offset + 1..]) {
                *v -= scale * coefficient;
            }
            other.rhs -= scale * row.rhs;
        }
    }
    let mut x = vec![0.; n];
    for i in (0..n).rev() {
        x[i] = equations[i].rhs
            - equations[i].upper[1..]
                .iter()
                .zip(&x[i + 1..])
                .map(|(a, b)| a * b)
                .sum::<f64>();
        if !x[i].is_finite() {
            return None;
        }
        if i + 1 == n && (-1.0..0.105).contains(&x[i]) {
            x[i] = 0.105;
        }
    }
    Some(x.as_chunks::<3>().0.to_vec())
}

#[derive(Clone, Copy)]
struct PreviewArc {
    a: [f64; 3],
    b: [f64; 3],
    n: i64,
    slowdown: f64,
}

fn horizontal_fraction(u: f64, slowdown: f64) -> f64 {
    if slowdown <= 0.4 {
        u + slowdown * u * (1. - u)
    } else {
        u + (2. / 3.) * slowdown * u * (1. - u * u)
    }
}

impl PreviewArc {
    fn at(self, step: i64) -> [f64; 3] {
        if step == self.n {
            return self.b;
        }
        let mut p = ballistic_between(self.a, self.b, step, self.n);
        let u = step as f64 / self.n as f64;
        let fraction = horizontal_fraction(u, self.slowdown);
        for (k, v) in p.iter_mut().enumerate().take(2) {
            *v = self.a[k] + (self.b[k] - self.a[k]) * fraction;
        }
        p
    }
    fn clears_net(self, court: &CourtTransform) -> bool {
        if self.slowdown == 0. || self.a[0] * self.b[0] >= 0. {
            return ballistic_net_supported(court, self.a, self.b, self.n as f64 / 30.);
        }
        let Some(height) = court.estimated_net_height() else {
            return true;
        };
        let fraction = -self.a[0] / (self.b[0] - self.a[0]);
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..30 {
            let mid = (lo + hi) / 2.;
            if horizontal_fraction(mid, self.slowdown) < fraction {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let u = (lo + hi) / 2.;
        let t = self.n as f64 / 30.;
        let y = self.a[1] + fraction * (self.b[1] - self.a[1]);
        let z = self.a[2] + u * (self.b[2] - self.a[2]) + GRAVITY_HALF * t * t * u * (1. - u);
        clears_net_mesh(y, z, height)
    }
}

struct FlightChain {
    points: Vec<[f64; 3]>,
    slowdowns: Vec<f64>,
}

impl FlightChain {
    fn arc(&self, i: usize, knots: &[usize]) -> PreviewArc {
        PreviewArc {
            a: self.points[i],
            b: self.points[i + 1],
            n: (knots[i + 1] - knots[i]) as i64,
            slowdown: self.slowdowns[i],
        }
    }
}

fn fitted_flight(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    knots: &[usize],
    slowdowns: &[f64],
) -> Option<FlightChain> {
    fit_flight_observations(court, image, knots, slowdowns, &[])
}

fn fit_flight_observations(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    knots: &[usize],
    slowdowns: &[f64],
    widths: &[Option<f64>],
) -> Option<FlightChain> {
    let projection = court.spatial_projection()?;
    let mut vertices: Vec<[f64; 3]> = Vec::new();
    for _ in 0..5 {
        let mut rows = vec![FlightEquation::default(); knots.len() * 3];
        for (index, span) in knots.windows(2).enumerate() {
            let duration = span[1] - span[0];
            let end = if index + 2 == knots.len() {
                span[1] + 1
            } else {
                span[1]
            };
            for (step, point) in image[span[0]..end].iter().enumerate() {
                let Some(pixel) = point else { continue };
                let u = step as f64 / duration as f64;
                let rise = GRAVITY_HALF * (step as f64 / 30.) * ((duration - step) as f64 / 30.);
                let mut weight = 1.;
                if !vertices.is_empty() {
                    let p = PreviewArc {
                        a: vertices[index],
                        b: vertices[index + 1],
                        n: duration as i64,
                        slowdown: slowdowns[index],
                    }
                    .at(step as i64);
                    let depth = projection[2][3]
                        + p.iter().zip(projection[2]).map(|(a, b)| a * b).sum::<f64>();
                    if let Some(q) = court.project_world(p) {
                        let error = (pixel[0] - q[0]).hypot(pixel[1] - q[1]);
                        weight = (0.007 / error.max(0.007)) / depth.clamp(0.35, 2.5).powi(2);
                    }
                }
                let mut constraint = |q: [f64; 4], weight: f64| {
                    let coefficients = std::array::from_fn::<_, 6, _>(|k| {
                        let fraction = if k % 3 == 2 {
                            u
                        } else {
                            horizontal_fraction(u, slowdowns[index])
                        };
                        q[k % 3] * if k < 3 { 1. - fraction } else { fraction }
                    });
                    let rhs = -q[3] - rise * q[2];
                    for (k, &a) in coefficients.iter().enumerate() {
                        let row = &mut rows[index * 3 + k];
                        for (v, &b) in row.upper.iter_mut().zip(&coefficients[k..]) {
                            *v += weight * a * b;
                        }
                        row.rhs += weight * a * rhs;
                    }
                };
                for (axis, &value) in pixel.iter().enumerate() {
                    constraint(
                        std::array::from_fn(|k| projection[axis][k] - value * projection[2][k]),
                        weight,
                    );
                }
                if let Some(&Some(width)) = widths.get(span[0] + step) {
                    let depth = width_scale(&projection, pixel[0]) / width;
                    let mut q = projection[2];
                    q[3] -= depth;
                    constraint(q, weight * (0.02 / depth.clamp(0.35, 2.5)).powi(2));
                }
            }
        }
        vertices = solve_flight_chain(rows)?;
    }
    Some(FlightChain {
        points: vertices,
        slowdowns: slowdowns.to_vec(),
    })
}

fn point_at_net_side(court: &CourtTransform, original: [f64; 3], target: f64) -> Option<[f64; 3]> {
    let pixel = court.project_world(original)?;
    let a = spatial_image_at_height(court, pixel, 0.)?;
    let b = spatial_image_at_height(court, pixel, 1.)?;
    if (b[0] - a[0]).abs() < 0.1 {
        return None;
    }
    spatial_image_at_height(court, pixel, (target - a[0]) / (b[0] - a[0]))
}

fn correct_net_depth(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    knots: &[usize],
    chain: &mut FlightChain,
) {
    for i in 0..knots.len() - 1 {
        if chain.arc(i, knots).clears_net(court) {
            continue;
        }
        let mut best = None;
        for j in i..=i + 1 {
            let original = chain.points[j];
            if original[0].abs() > 0.85 {
                continue;
            }
            let other = if j == i { i + 1 } else { i };
            let target = chain.points[other][0].signum() * 0.105;
            let Some(q) = point_at_net_side(court, original, target) else {
                continue;
            };
            if !spatial_inside(q) || spatial_distance(q, original) > 1.0 {
                continue;
            }
            chain.points[j] = q;
            if (j.saturating_sub(1)..=(j.min(knots.len() - 2))).all(|k| {
                valid_preview_arc(court, &image[knots[k]..=knots[k + 1]], chain.arc(k, knots))
            }) {
                let score = spatial_distance(q, original);
                if best.is_none_or(|(loss, _, _)| score < loss) {
                    best = Some((score, j, q));
                }
            }
            chain.points[j] = original;
        }
        if let Some((_, j, q)) = best {
            chain.points[j] = q;
        }
    }
}

fn chain_fit(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    knots: &[usize],
) -> Option<FlightChain> {
    let mut slowdowns = vec![0.; knots.len() - 1];
    let mut fit = fitted_flight(court, image, knots, &slowdowns)?;
    for (i, pair) in knots.windows(2).enumerate() {
        if pair[1] - pair[0] < 20 {
            continue;
        }
        let local = &image[pair[0]..=pair[1]];
        let span = [0, local.len() - 1];
        let loss = |c: &FlightChain| flight_loss(court, local, &span, c);
        let Some(base) = fitted_flight(court, local, &span, &[0.]) else {
            continue;
        };
        let baseline = loss(&base);
        if baseline < 0.00005 {
            continue;
        }
        let mut score = baseline * 0.8;
        for d in [0.1, 0.2, 0.3, 0.4, 0.5, 0.6] {
            let Some(candidate) = fitted_flight(court, local, &span, &[d]) else {
                continue;
            };
            let cost = loss(&candidate) + 0.0002 * d * d;
            if cost < score && valid_preview_arc(court, local, candidate.arc(0, &span)) {
                score = cost;
                slowdowns[i] = d;
            }
        }
    }
    correct_net_depth(court, image, knots, &mut fit);
    if slowdowns.iter().any(|d| *d > 0.) {
        if let Some(mut alt) = fitted_flight(court, image, knots, &slowdowns) {
            correct_net_depth(court, image, knots, &mut alt);
            if flight_loss(court, image, knots, &alt) < flight_loss(court, image, knots, &fit)
                && knots.windows(2).enumerate().all(|(i, span)| {
                    let local = &image[span[0]..=span[1]];
                    valid_preview_arc(court, local, alt.arc(i, knots))
                        || !valid_preview_arc(court, local, fit.arc(i, knots))
                })
            {
                fit = alt;
            }
        }
    }
    Some(fit)
}

fn flight_loss(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    knots: &[usize],
    chain: &FlightChain,
) -> f64 {
    let mut cost = 0.;
    for (i, span) in knots.windows(2).enumerate() {
        let arc = chain.arc(i, knots);
        let end = span[1] + usize::from(i + 2 == knots.len());
        for (step, obs) in image[span[0]..end].iter().enumerate() {
            let Some(pixel) = obs else { continue };
            let p = arc.at(step as i64);
            let Some(q) = court.project_world(p) else {
                cost += 0.0009;
                continue;
            };
            let error = (pixel[0] - q[0]).hypot(pixel[1] - q[1]);
            cost += error.min(0.03).powi(2);
        }
        if !arc.clears_net(court) {
            cost += 0.002;
        }
    }
    for p in &chain.points {
        if !spatial_inside(*p) {
            cost += 0.005;
        }
    }
    cost
}

fn prune_flight_knots(
    context: usize,
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    knots: &mut Vec<usize>,
) {
    let mut i = 1;
    while i + 1 < knots.len() {
        let a = i.saturating_sub(context);
        let span = &knots[a..(i + context + 1).min(knots.len())];
        let local_index = i - a - 1;
        let mut joined = span.to_vec();
        joined.remove(i - a);
        let (Some(simple), Some(split)) = (
            chain_fit(court, image, &joined),
            chain_fit(court, image, span),
        ) else {
            i += 1;
            continue;
        };
        let gain =
            flight_loss(court, image, &joined, &simple) - flight_loss(court, image, span, &split);
        let supported = valid_preview_arc(
            court,
            &image[joined[local_index]..=joined[local_index + 1]],
            simple.arc(local_index, &joined),
        );
        if supported && gain < 0.002 {
            knots.remove(i);
            i = (i - 1).max(1);
        } else {
            i += 1;
        }
    }
}

fn refine_knot_times(court: &CourtTransform, image: &[Option<[f64; 2]>], knots: &mut [usize]) {
    for i in 1..knots.len() - 1 {
        let lo = i.saturating_sub(2);
        let hi = (i + 3).min(knots.len());
        let Some(points) = fitted_flight(court, image, &knots[lo..hi], &[0.; 4]) else {
            continue;
        };
        let start = knots[i];
        let mut best = start;
        let radius = if image[start.saturating_sub(12)..(start + 13).min(image.len())]
            .iter()
            .filter(|p| p.is_none())
            .count()
            >= 5
        {
            13
        } else {
            4
        };
        let from = start.saturating_sub(radius).max(knots[i - 1] + 7);
        let to = (start + radius).min(knots[i + 1] - 7);
        let mut score = flight_loss(court, image, &knots[lo..hi], &points);
        for trial in from..=to {
            if trial == start
                || image[knots[i - 1]..=trial].iter().flatten().take(4).count() < 4
                || image[trial..=knots[i + 1]].iter().flatten().take(4).count() < 4
            {
                continue;
            }
            knots[i] = trial;
            if let Some(solution) = fitted_flight(court, image, &knots[lo..hi], &[0.; 4]) {
                let loss = flight_loss(court, image, &knots[lo..hi], &solution);
                if loss < score {
                    score = loss;
                    best = trial;
                }
            }
        }
        knots[i] = best;
    }
}
fn fitted_chain(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
) -> Option<(Vec<usize>, FlightChain)> {
    let mut knots = flight_knots(image);
    refine_knot_times(court, image, &mut knots);
    let count = knots.len();
    prune_flight_knots(1, court, image, &mut knots);
    if knots.len() != count {
        refine_knot_times(court, image, &mut knots);
    }
    let n = knots.len();
    prune_flight_knots(2, court, image, &mut knots);
    if n != knots.len() {
        refine_knot_times(court, image, &mut knots);
    }
    let points = chain_fit(court, image, &knots)?;
    Some((knots, points))
}

fn valid_preview_arc(court: &CourtTransform, image: &[Option<[f64; 2]>], arc: PreviewArc) -> bool {
    if !arc.clears_net(court) {
        return false;
    }
    let mut support = 0;
    let mut count = 0;
    let mut previous = arc.a;
    for (i, pixel) in image.iter().enumerate() {
        let p = arc.at(i as i64);
        if !spatial_inside(p) || !spatial_link_supported(previous, p) {
            return false;
        }
        previous = p;
        if let Some(obs) = pixel {
            count += 1;
            if court
                .project_world(p)
                .is_some_and(|q| (obs[0] - q[0]).hypot(obs[1] - q[1]) <= 0.018)
            {
                support += 1;
            }
        }
    }
    support >= 4 && support * 4 >= count * 3
}

fn spatial_observations(raw: &[Option<[f64; 2]>]) -> Vec<Option<[f64; 2]>> {
    let mut out = vec![None; raw.len()];
    let dist = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let entries: Vec<_> = raw
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.map(|v| (i, v)))
        .collect();
    for group in entries.chunk_by(|(i, a), (j, b)| j - i <= 4 && dist(*a, *b) < 0.085) {
        let (lo, first) = group[0];
        let (hi, last) = *group.last().unwrap();
        let bridge = (lo.saturating_sub(5)..lo)
            .any(|k| raw[k].is_some_and(|p| dist(p, first) < 0.04))
            || (hi + 1..(hi + 6).min(raw.len()))
                .any(|k| raw[k].is_some_and(|p| dist(p, last) < 0.04));
        let isolated =
            (lo > 0 && raw[lo - 1].is_some()) || (hi + 1 < raw.len() && raw[hi + 1].is_some());
        if !isolated || group.len() >= 8 || bridge {
            out[lo..=hi].copy_from_slice(&raw[lo..=hi]);
        }
    }
    for group in entries.chunk_by(|(i, a), (j, b)| j - i <= 2 && dist(*a, *b) < 0.035) {
        let (lo, first) = group[0];
        let (hi, _) = *group.last().unwrap();
        if (lo > 0 && raw[lo - 1].is_some() || hi + 1 < raw.len() && raw[hi + 1].is_some())
            && (6..=18).contains(&group.len())
            && group
                .windows(2)
                .filter(|w| dist(w[0].1, w[1].1) < 0.001)
                .count()
                >= 2
            && group.iter().all(|(_, p)| dist(*p, first) < 0.025)
        {
            out[lo..=hi].fill(None);
        }
    }
    let initial = out.clone();
    for (i, p) in initial.iter().enumerate() {
        let Some(q) = p else { continue };
        let a = (i.saturating_sub(3)..i)
            .rev()
            .find_map(|k| initial[k].map(|p| (k, p)));
        let b = (i + 1..(i + 4).min(raw.len())).find_map(|k| initial[k].map(|p| (k, p)));
        if let (Some((l, u)), Some((r, v))) = (a, b) {
            let t = (i - l) as f64 / (r - l) as f64;
            let pred = [u[0] + t * (v[0] - u[0]), u[1] + t * (v[1] - u[1])];
            if dist(pred, *q) > 0.023 && dist(u, v) > 0.040 && dist(*q, u).min(dist(*q, v)) < 0.015
            {
                out[i] = None;
            }
        }
    }
    out
}

fn smooth_flight_join(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    path: &mut [Option<SpatialBallSample>],
    frame: usize,
) -> bool {
    let radius = 6;
    if frame < radius || frame + radius >= path.len() {
        return false;
    }
    let (Some(a), Some(p), Some(b)) = (path[frame - 1], path[frame], path[frame + 1]) else {
        return false;
    };
    let inbound: [f64; 3] = std::array::from_fn(|k| p.position[k] - a.position[k]);
    let outbound: [f64; 3] = std::array::from_fn(|k| b.position[k] - p.position[k]);
    let change: [f64; 3] = std::array::from_fn(|k| {
        outbound[k] - inbound[k] + if k == 2 { 2. * GRAVITY_HALF / 900. } else { 0. }
    });
    let alignment = inbound[0] * outbound[0] + inbound[1] * outbound[1];
    let lengths = inbound[0].hypot(inbound[1]) * outbound[0].hypot(outbound[1]);
    if inbound[0] * outbound[0] < 0.
        || inbound[1] * outbound[1] < 0.
        || lengths < 1e-6
        || alignment < 0.8 * lengths
        || change[2].abs() > 1. / 30.
        || spatial_distance(change, [0.; 3]) > 4. / 30.
    {
        return false;
    }
    let lo = frame - radius;
    let hi = frame + radius;
    let mut trial = path[lo..=hi].to_vec();
    let mut before = 0;
    let mut after = 0;
    for (i, s) in trial.iter_mut().enumerate() {
        let Some(sample) = s else {
            return false;
        };
        let weight = (radius - i.abs_diff(radius)).pow(2) as f64 / (4. * radius as f64);
        let q = std::array::from_fn(|k| sample.position[k] + change[k] * weight);
        if !spatial_inside(q) {
            return false;
        }
        if let Some(obs) = image[lo + i] {
            let error = |xyz| {
                court
                    .project_world(xyz)
                    .map_or(f64::INFINITY, |px| (px[0] - obs[0]).hypot(px[1] - obs[1]))
            };
            before += usize::from(error(sample.position) <= 0.018);
            let residual = error(q);
            after += usize::from(residual <= 0.018);
            sample.interpolated |= residual > 0.012;
        }
        sample.position = q;
    }
    if after < before
        || after < 4
        || !trial.windows(2).all(|pair| {
            let a = pair[0].unwrap().position;
            let b = pair[1].unwrap().position;
            spatial_link_supported(a, b) && ballistic_net_supported(court, a, b, 1. / 30.)
        })
    {
        return false;
    }
    path[lo..=hi].copy_from_slice(&trial);
    true
}

fn projected_width(court: &CourtTransform, point: [f64; 3]) -> Option<f64> {
    let p = court.spatial_projection()?;
    let x = court.project_world(point)?[0];
    let depth = p[2][3] + (0..3).map(|i| p[2][i] * point[i]).sum::<f64>();
    let width = width_scale(&p, x) / depth;
    (width.is_finite() && width > 0.).then_some(width)
}

fn width_scale(p: &[[f64; 4]; 3], x: f64) -> f64 {
    const BALL_DIAMETER_M: f64 = 0.21;
    BALL_DIAMETER_M
        * (0..3)
            .map(|i| (p[0][i] - x * p[2][i]).powi(2))
            .sum::<f64>()
            .sqrt()
}

fn median_width(values: &[Option<f64>]) -> Option<f64> {
    consistent_width(values, 5)
}

fn consistent_width(values: &[Option<f64>], minimum: usize) -> Option<f64> {
    let mut buffer = [0.; 7];
    let mut len = 0;
    for &value in values
        .iter()
        .flatten()
        .filter(|v| v.is_finite() && **v > 0.)
    {
        *buffer.get_mut(len)? = value;
        len += 1;
    }
    if len < minimum {
        return None;
    }
    let samples = &mut buffer[..len];
    samples.sort_by(f64::total_cmp);
    let mid = samples[samples.len() / 2];
    (samples
        .iter()
        .filter(|&&w| (w / mid - 1.).abs() < 0.25)
        .count()
        >= minimum)
        .then_some(mid)
}

fn flight_widths(
    image: &[Option<[f64; 2]>],
    widths: &[Option<f64>],
    knots: &[usize],
) -> Vec<Option<f64>> {
    let reliable: Vec<_> = image
        .iter()
        .zip(widths)
        .map(|(pixel, width)| pixel.and(*width).filter(|w| *w > 0. && *w < 1.))
        .collect();
    let mut result = vec![None; image.len()];
    for span in knots.windows(2) {
        for i in span[0]..=span[1] {
            if reliable[i].is_none() {
                continue;
            }
            let mut left = i;
            let mut right = i;
            while left > span[0] && i - left < 3 && reliable[left - 1].is_some() {
                left -= 1;
            }
            while right < span[1] && right - i < 3 && reliable[right + 1].is_some() {
                right += 1;
            }
            let local = &reliable[left..=right];
            if let Some(mid) = consistent_width(local, 3.max(local.len().saturating_sub(2))) {
                result[i] = Some(mid);
            }
        }
    }
    result
}

fn refine_flight_sizes(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    widths: &[Option<f64>],
    knots: &[usize],
    chain: &mut FlightChain,
) {
    let mut smoothed = flight_widths(image, widths, knots);
    for (i, span) in knots.windows(2).enumerate() {
        let arc = chain.arc(i, knots);
        for (step, sample) in smoothed[span[0]..=span[1]].iter_mut().enumerate() {
            if let Some(width) = *sample {
                if !projected_width(court, arc.at(step as i64))
                    .is_some_and(|expected| (0.5..=2.).contains(&(width / expected)))
                {
                    *sample = None;
                }
            }
        }
    }
    if !smoothed.iter().any(Option::is_some) {
        return;
    }
    let Some(mut sized) = fit_flight_observations(court, image, knots, &chain.slowdowns, &smoothed)
    else {
        return;
    };
    for (p, base) in sized.points.iter_mut().zip(&chain.points) {
        let distance = spatial_distance(*p, *base);
        if distance > 0.6 {
            *p = std::array::from_fn(|i| base[i] + (p[i] - base[i]) * 0.6 / distance);
        }
    }
    for (i, span) in knots.windows(2).enumerate() {
        let local = &image[span[0]..=span[1]];
        let before = chain.arc(i, knots);
        let after = sized.arc(i, knots);
        if valid_preview_arc(court, local, before) && !valid_preview_arc(court, local, after) {
            sized.points[i..=i + 1].copy_from_slice(&chain.points[i..=i + 1]);
        }
    }
    if knots.windows(2).enumerate().all(|(i, span)| {
        let local = &image[span[0]..=span[1]];
        valid_preview_arc(court, local, sized.arc(i, knots))
            || !valid_preview_arc(court, local, chain.arc(i, knots))
    }) {
        *chain = sized;
    }
}

fn refine_net_turns(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    widths: &[Option<f64>],
    knots: &[usize],
    chain: &mut FlightChain,
) {
    for j in 1..knots.len() - 1 {
        let p = chain.points[j];
        let side = chain.points[j - 1][0].signum();
        if p[0].abs() > 0.85 || p[0] * side >= 0. || chain.points[j + 1][0] * side <= 0. {
            continue;
        }
        let k = knots[j];
        let Some(w) = median_width(&widths[k.saturating_sub(3)..(k + 4).min(widths.len())]) else {
            continue;
        };
        let Some(base) = projected_width(court, p) else {
            continue;
        };
        if (w - base).abs() < 1. / 512. {
            continue;
        }
        let Some(q) = point_at_net_side(court, p, side * 0.105) else {
            continue;
        };
        if !spatial_inside(q)
            || spatial_distance(q, p) > 1.
            || !projected_width(court, q).is_some_and(|new| (new - w).abs() < (base - w).abs())
        {
            continue;
        }
        let original = [chain.arc(j - 1, knots), chain.arc(j, knots)];
        chain.points[j] = q;
        for (i, before) in [j - 1, j].into_iter().zip(original) {
            let local = &image[knots[i]..=knots[i + 1]];
            let after = chain.arc(i, knots);
            let mut delta = 0.;
            let mut count = 0;
            for (step, obs) in local.iter().enumerate() {
                let Some(obs) = obs else { continue };
                let error = |arc: PreviewArc| {
                    court
                        .project_world(arc.at(step as i64))
                        .map_or(f64::INFINITY, |q| {
                            ((q[0] - obs[0]) * 512.).hypot((q[1] - obs[1]) * 288.)
                        })
                };
                delta += error(after) - error(before);
                count += 1;
            }
            if delta > count as f64
                || !valid_preview_arc(court, local, before)
                || !valid_preview_arc(court, local, after)
            {
                chain.points[j] = p;
                break;
            }
        }
    }
}

fn size_departure(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    widths: &[Option<f64>],
    lo: usize,
    original: PreviewArc,
) -> Option<(usize, PreviewArc)> {
    if original.n < 20 {
        return None;
    }
    let end = lo + original.n as usize;
    let start_window = lo.saturating_sub(3);
    let first = median_width(&widths[start_window..start_window + 7])?;
    let tail: Vec<_> = (end - 9..=end)
        .rev()
        .filter(|&i| widths[i].is_some())
        .take(7)
        .collect();
    let last = median_width(&tail.iter().map(|&i| widths[i]).collect::<Vec<_>>())?;
    let ratio = last / first;
    if ratio.ln().abs() < 0.5 {
        return None;
    }
    let residual = |arc: PreviewArc| -> Option<f64> {
        let start = end - arc.n as usize;
        let relative = |i: usize| {
            let p = arc.at(i.saturating_sub(start) as i64);
            Some(widths[i]? / projected_width(court, p)?)
        };
        let head = std::array::from_fn::<_, 7, _>(|i| relative(start_window + i));
        let tail = std::array::from_fn::<_, 7, _>(|i| relative(*tail.get(i)?));
        Some((median_width(&head)? / median_width(&tail)?).ln().abs())
    };
    if residual(original)? < 0.2 {
        return None;
    }
    let mut best = None;
    let mut cost = f64::INFINITY;
    for start in lo.saturating_sub(2)..=lo {
        let Some(pixel) = image[start] else { continue };
        let local = &image[start..=end];
        let n = end - start;
        for dx in -4..=4 {
            for dy in -4..=4 {
                if dx * dx + dy * dy > 20 {
                    continue;
                }
                let pixel = [pixel[0] + dx as f64 * 0.004, pixel[1] + dy as f64 * 0.004];
                for h in 5..=45 {
                    let Some(a) = spatial_image_at_height(court, pixel, h as f64 * 0.1) else {
                        continue;
                    };
                    if !spatial_inside(a) || a[0] * original.a[0] < 0. {
                        continue;
                    }
                    let arc = PreviewArc {
                        a,
                        n: n as i64,
                        ..original
                    };
                    let Some(mismatch) = residual(arc) else {
                        continue;
                    };
                    if mismatch > 0.12 || !valid_preview_arc(court, local, arc) {
                        continue;
                    }
                    let chain = FlightChain {
                        points: vec![a, arc.b],
                        slowdowns: vec![arc.slowdown],
                    };
                    let score = flight_loss(court, local, &[0, n], &chain) / n as f64
                        + 0.01 * mismatch.powi(2);
                    if score < cost {
                        best = Some((start, arc));
                        cost = score;
                    }
                }
            }
        }
    }
    best
}

pub fn complete_spatial_preview(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    estimates: &mut [Option<SpatialBallSample>],
) -> Vec<usize> {
    spatial_preview_with_sizes(court, image, estimates, &[])
}

pub fn spatial_preview_with_sizes(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    estimates: &mut [Option<SpatialBallSample>],
    widths: &[Option<f64>],
) -> Vec<usize> {
    if image.len() != estimates.len() || court.spatial_projection().is_none() {
        return vec![];
    }
    let filtered = spatial_observations(image);
    let image = filtered.as_slice();
    let indices: Vec<_> = image
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.map(|_| i))
        .collect();
    if indices.len() < 4 {
        return vec![];
    }
    let initial = estimates.to_vec();
    estimates.fill(None);
    let mut contacts = Vec::new();
    let mut opening = widths.len() == image.len();
    for group in indices.chunk_by(|a, b| b - a <= 15) {
        let start = group[0];
        let last = group[group.len() - 1];
        if group.len() < 8 || last - start < 14 {
            continue;
        }
        let Some((knots, mut points)) = fitted_chain(court, &image[start..=last]) else {
            continue;
        };
        if widths.len() == image.len() {
            refine_flight_sizes(
                court,
                &image[start..=last],
                &widths[start..=last],
                &knots,
                &mut points,
            );
        }
        let initial_points = points.points.clone();
        if widths.len() == image.len() {
            refine_net_turns(
                court,
                &image[start..=last],
                &widths[start..=last],
                &knots,
                &mut points,
            );
        }
        let mut previous_valid = false;
        for (i, span) in knots.windows(2).enumerate() {
            let lo = start + span[0];
            let hi = start + span[1];
            let arc = points.arc(i, &knots);
            if !valid_preview_arc(court, &image[lo..=hi], arc) {
                previous_valid = false;
                continue;
            }
            let departure = if opening && lo - indices[0] <= 45 {
                size_departure(court, image, widths, lo, arc)
            } else {
                None
            };
            opening = false;
            let (lo, arc) = departure.unwrap_or((lo, arc));
            if previous_valid {
                contacts.push(lo);
            }
            previous_valid = true;
            for j in lo..=hi {
                let position = arc.at((j - lo) as i64);
                estimates[j] = Some(match initial[j] {
                    Some(original) if spatial_distance(original.position, position) < 1e-7 => {
                        original
                    }
                    original => SpatialBallSample {
                        position,
                        interpolated: departure.is_some()
                            || initial_points[i] != arc.a
                            || initial_points[i + 1] != arc.b
                            || image[j]
                                .zip(court.project_world(position))
                                .is_none_or(|(p, q)| (p[0] - q[0]).hypot(p[1] - q[1]) > 0.012)
                            || original.is_some_and(|s| {
                                s.interpolated || spatial_distance(s.position, position) > 0.25
                            }),
                    },
                });
            }
        }
    }
    contacts.retain(|i| !smooth_flight_join(court, image, estimates, *i));
    let positions: Vec<_> = estimates.iter().map(|p| p.map(|s| s.position)).collect();
    let changes = spatial_contact_candidates(&positions);
    contacts.retain(|i| changes.binary_search(i).is_ok());
    let first = indices[0];
    let last = indices[indices.len() - 1];
    for (anchor, adjacent, step) in [(first, first + 1, -1.), (last, last - 1, 1.)] {
        let (Some(a), Some(b)) = (estimates[anchor], estimates[adjacent]) else {
            continue;
        };
        let velocity = std::array::from_fn(|k| {
            step * (a.position[k] - b.position[k]) * 30.
                - if k == 2 {
                    step * GRAVITY_HALF / 30.
                } else {
                    0.
                }
        });
        if step < 0. {
            spatial_fill_edge(
                court,
                image,
                estimates,
                anchor,
                (0..anchor).rev(),
                velocity,
                step,
            );
        } else {
            spatial_fill_edge(
                court,
                image,
                estimates,
                anchor,
                anchor + 1..image.len(),
                velocity,
                step,
            );
        }
    }
    contacts
}

#[derive(Clone, Copy)]
struct FlightSide {
    origin: [f64; 3],
    velocity: [f64; 3],
    error: f64,
}

fn flight_side(points: &[Option<[f64; 3]>], frame: usize, direction: isize) -> Option<FlightSide> {
    let samples = (0..=15)
        .filter_map(|step| {
            let offset = step * direction;
            let mut p = (*points.get(frame.checked_add_signed(offset)?)?)?;
            let t = offset as f64 / 30.;
            p[2] += GRAVITY_HALF * t * t;
            Some((t, p))
        })
        .take(6);
    let mut count = 0.;
    let mut time = 0.;
    let mut squared = 0.;
    let mut sum = [0.; 3];
    let mut moment = [0.; 3];
    for (t, p) in samples.clone() {
        count += 1.;
        time += t;
        squared += t * t;
        for k in 0..3 {
            sum[k] += p[k];
            moment[k] += t * p[k];
        }
    }
    let det = count * squared - time * time;
    if count < 2. || det <= 1e-10 {
        return None;
    }
    let velocity = std::array::from_fn(|k| (count * moment[k] - time * sum[k]) / det);
    let origin = std::array::from_fn(|k| (sum[k] - velocity[k] * time) / count);
    let error = samples
        .map(|(t, p)| {
            spatial_distance(p, std::array::from_fn(|k| origin[k] + t * velocity[k])).powi(2)
        })
        .sum::<f64>()
        / count;
    (error < 0.12_f64.powi(2) && spatial_distance(velocity, [0.; 3]) <= 35.).then_some(FlightSide {
        origin,
        velocity,
        error,
    })
}

fn spatial_contact_candidates(positions: &[Option<[f64; 3]>]) -> Vec<usize> {
    let mut changes = Vec::new();
    for frame in 0..positions.len() {
        let (Some(a), Some(b)) = (
            flight_side(positions, frame, -1),
            flight_side(positions, frame, 1),
        ) else {
            continue;
        };
        let impulse = spatial_distance(a.velocity, b.velocity);
        let separation = spatial_distance(a.origin, b.origin);
        if impulse >= 3.0 && separation <= 0.12 + impulse / 60.0 {
            changes.push((
                frame,
                impulse / (0.002 + a.error + b.error + separation * separation),
            ));
        }
    }
    changes.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut selected = std::collections::BTreeSet::new();
    for (frame, _) in changes {
        if selected
            .range(frame.saturating_sub(7)..=frame + 7)
            .next()
            .is_none()
        {
            selected.insert(frame);
        }
    }
    selected.into_iter().collect()
}

pub fn stabilize_spatial_trajectory(
    court: &CourtTransform,
    observations: &[BallObservation],
    frames: impl IntoIterator<Item = i64>,
) -> Vec<Option<SpatialBallSample>> {
    let frames: Vec<_> = frames.into_iter().collect();
    let empty = || vec![None; frames.len()];
    let Some(projection) = court.spatial_projection() else {
        return empty();
    };
    if observations
        .iter()
        .any(|p| !(0..=i32::MAX as i64).contains(&p.frame) || !p.x.is_finite() || !p.y.is_finite())
        || observations.windows(2).any(|p| p[0].frame >= p[1].frame)
    {
        return empty();
    }
    let (Some(first), Some(last)) = (
        observations.first().map(|p| p.frame),
        observations.last().map(|p| p.frame),
    ) else {
        return empty();
    };
    let mut candidates: BTreeMap<i64, Vec<FlightCandidate>> = BTreeMap::new();
    for (i, sample) in observations.iter().enumerate() {
        if i > 0
            && sample.frame % 3 != 0
            && sample.frame - observations[i - 1].frame <= SPATIAL_MAX_MISSING_FRAMES + 1
        {
            continue;
        }
        for span in [60, 48, 36, 30, 24, 18] {
            let end = observations.partition_point(|p| p.frame <= sample.frame + span);
            let Some(arc) = fit_spatial_arc(court, &projection, &observations[i..end]) else {
                continue;
            };
            append_arc_candidates(&mut candidates, arc, 0.0);
        }
    }
    for p in observations {
        if !contact_image_supported(observations, p.frame) {
            continue;
        }
        for (left, right) in [
            (30, 30),
            (24, 24),
            (18, 18),
            (15, 15),
            (12, 12),
            (30, 18),
            (18, 30),
            (24, 12),
            (12, 24),
        ] {
            let lo = observations.partition_point(|v| v.frame < p.frame - left);
            let hi = observations.partition_point(|v| v.frame <= p.frame + right);
            if let Some((before, after)) =
                fit_contact_arcs(court, &projection, &observations[lo..hi], p.frame)
            {
                append_arc_candidates(&mut candidates, before, 0.08);
                append_arc_candidates(&mut candidates, after, 0.08);
            }
        }
    }
    let mut estimator = SpatialEstimator::new(court, observations);
    for p in observations {
        let choices = candidates.entry(p.frame).or_default();
        if choices.is_empty() {
            if let Some(candidate) = estimator.as_mut().and_then(|e| e.candidate(p.frame)) {
                if image_supported(court, observations, p.frame, candidate.position) {
                    choices.push(candidate);
                }
            }
        }
    }
    for choices in candidates.values_mut() {
        choices.sort_by(|a, b| a.cost.total_cmp(&b.cost));
        let mut distinct: Vec<FlightCandidate> = Vec::new();
        for candidate in choices.drain(..) {
            if distinct.iter().any(|p| {
                spatial_distance(p.position, candidate.position) < 0.08
                    && spatial_distance(p.velocity, candidate.velocity) < 0.6
            }) {
                continue;
            }
            distinct.push(candidate);
            if distinct.len() == 12 {
                break;
            }
        }
        *choices = distinct;
    }
    let mut result = BTreeMap::new();
    let mut chunk_start = first;
    for pair in observations.windows(2) {
        if pair[1].frame - pair[0].frame > SPATIAL_MAX_MISSING_FRAMES + 1 {
            let rows: Vec<_> = (chunk_start..=pair[0].frame)
                .map(|frame| candidates.remove(&frame).unwrap_or_default())
                .collect();
            result.extend(
                select_flight_path(court, observations, chunk_start, &rows)
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, p)| p.map(|p| (chunk_start + i as i64, p))),
            );
            chunk_start = pair[1].frame;
        }
    }
    let rows: Vec<_> = (chunk_start..=last)
        .map(|frame| candidates.remove(&frame).unwrap_or_default())
        .collect();
    result.extend(
        select_flight_path(court, observations, chunk_start, &rows)
            .into_iter()
            .enumerate()
            .filter_map(|(i, p)| p.map(|p| (chunk_start + i as i64, p))),
    );
    frames
        .into_iter()
        .map(|frame| result.get(&frame).copied())
        .collect()
}

pub(crate) fn fit_projected_ballistic_flight(
    projection: &[[f64; 4]; 3],
    observations: impl IntoIterator<Item = (f64, [f64; 2])>,
) -> Option<[f64; 6]> {
    let mut normal = [[0.0; 7]; 6];
    for (t, point) in observations {
        if !t.is_finite() || !point.iter().all(|coordinate| coordinate.is_finite()) {
            return None;
        }
        for (axis, coordinate) in point.iter().copied().enumerate() {
            let q = std::array::from_fn::<_, 4, _>(|j| {
                projection[axis][j] - coordinate * projection[2][j]
            });
            let row = [q[0], q[1], q[2], q[0] * t, q[1] * t, q[2] * t];
            let rhs = -q[3] + q[2] * GRAVITY_HALF * t * t;
            for (i, &a) in row.iter().enumerate() {
                for (j, &b) in row.iter().enumerate() {
                    normal[i][j] += a * b;
                }
                normal[i][6] += a * rhs;
            }
        }
    }
    solve(normal)
}

pub(crate) fn fit_projected_ballistic_departure(
    projection: &[[f64; 4]; 3],
    origin: [f64; 3],
    observations: impl IntoIterator<Item = (f64, [f64; 2])>,
) -> Option<[f64; 3]> {
    let mut normal = [[0.0; 4]; 3];
    for (t, point) in observations {
        if !t.is_finite() || !point.iter().all(|coordinate| coordinate.is_finite()) {
            return None;
        }
        for (axis, coordinate) in point.iter().copied().enumerate() {
            let q = std::array::from_fn::<_, 4, _>(|j| {
                projection[axis][j] - coordinate * projection[2][j]
            });
            let row = [q[0] * t, q[1] * t, q[2] * t];
            let rhs = -q[3] - q[..3].iter().zip(origin).map(|(a, b)| a * b).sum::<f64>()
                + q[2] * GRAVITY_HALF * t * t;
            for (i, &a) in row.iter().enumerate() {
                for (j, &b) in row.iter().enumerate() {
                    normal[i][j] += a * b;
                }
                normal[i][3] += a * rhs;
            }
        }
    }
    solve(normal)
}
fn solve<const N: usize, const M: usize>(mut rows: [[f64; M]; N]) -> Option<[f64; N]> {
    for pivot in 0..N {
        let best =
            (pivot..N).max_by(|&a, &b| rows[a][pivot].abs().total_cmp(&rows[b][pivot].abs()))?;
        if rows[best][pivot].abs() < 1e-10 {
            return None;
        }
        rows.swap(pivot, best);
        let divisor = rows[pivot][pivot];
        for value in &mut rows[pivot][pivot..] {
            *value /= divisor;
        }
        let normalized = rows[pivot];
        for (i, row) in rows.iter_mut().enumerate() {
            if i == pivot {
                continue;
            }
            let factor = row[pivot];
            for j in pivot..M {
                row[j] -= factor * normalized[j];
            }
        }
    }
    let result = rows.map(|row| row[N]);
    result.iter().all(|v| v.is_finite()).then_some(result)
}

#[cfg(test)]
mod spatial_tests {
    use super::*;
    use crate::{court_geometry::CourtTransform, motion::BallObservation};

    fn baseline_camera() -> (CourtTransform, impl Fn([f64; 3]) -> [f64; 2] + Copy) {
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 18. + 0.84_f64.sqrt() * x - 0.4 * z;
            [
                0.5 + 1.1 * y / depth,
                0.5 + 0.62 * (-0.4 * x - 0.84_f64.sqrt() * z) / depth,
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
        .with_camera_dimensions([1116, 1980])
        .with_net(Some([[0., -4.5, 2.4], [0., 4.5, 2.4]].map(project)))
        .unwrap();
        (court, project)
    }

    #[test]
    fn spatial_width_filter_is_local_and_rejects_spikes() {
        let mut widths = vec![Some(0.012); 21];
        widths[5] = Some(0.12);
        widths[10] = None;
        widths[11..].fill(Some(0.018));
        let image = vec![Some([0.3, 0.5]); 21];
        let filtered = flight_widths(&image, &widths, &[0, 10, 20]);
        assert_eq!(filtered[5], Some(0.012));
        assert_eq!(filtered[10], None);
        assert_eq!(filtered[11], Some(0.018));
        widths.fill(None);
        widths[5] = Some(0.012);
        assert!(flight_widths(&image, &widths, &[0, 10, 20])
            .iter()
            .all(Option::is_none));
    }

    #[test]
    fn spatial_sizes_refine_middle_arc_with_no_net_or_opening_correction() {
        let (court, project) = baseline_camera();
        let knots = [0, 24, 48, 72];
        let true_chain = FlightChain {
            points: vec![[2., -2., 1.4], [4., -1., 2.], [5., 1., 1.9], [3., 2., 1.5]],
            slowdowns: vec![0.; 3],
        };
        let mut image = Vec::new();
        let mut widths = Vec::new();
        for j in 0..=72 {
            let i = (j / 24).min(2);
            let p = true_chain.arc(i, &knots).at((j - knots[i]) as i64);
            let pixel = project(p);
            let u = (j - knots[i]) as f64 / 24.;
            image.push(Some([pixel[0], pixel[1] + 0.001 * u * (1. - u) * 4.]));
            widths.push(if (25..48).contains(&j) {
                projected_width(&court, p)
            } else {
                None
            });
        }
        let mut fit = fitted_flight(&court, &image, &knots, &[0.; 3]).unwrap();
        let error = |chain: &FlightChain| {
            spatial_distance(
                chain.arc(1, &knots).at(12),
                true_chain.arc(1, &knots).at(12),
            )
        };
        let before = error(&fit);
        let original = fit.points.clone();
        refine_flight_sizes(
            &court,
            &image,
            &vec![Some(0.9); image.len()],
            &knots,
            &mut fit,
        );
        assert_eq!(fit.points, original);
        refine_flight_sizes(&court, &image, &widths, &knots, &mut fit);
        println!(
            "Middle arc position error: {before:.4} m -> {:.4} m",
            error(&fit)
        );
        assert!(error(&fit) < before, "{} vs {before}", error(&fit));
        for (i, pair) in knots.windows(2).enumerate() {
            assert!(valid_preview_arc(
                &court,
                &image[pair[0]..=pair[1]],
                fit.arc(i, &knots)
            ));
        }
    }

    #[test]
    fn spatial_size_evidence_supports_depth_without_players() {
        let (court, project) = baseline_camera();
        let a = [9.4, 1., 2.2];
        let b = [-5., 0., 1.4];
        let wrong = PreviewArc {
            a: [3., 1., 2.2],
            b,
            n: 48,
            slowdown: 0.,
        };
        let points: Vec<_> = (0..=48).map(|i| ballistic_between(a, b, i, 48)).collect();
        let image: Vec<_> = points.iter().map(|&p| Some(project(p))).collect();
        let mut widths: Vec<_> = points.iter().map(|&p| projected_width(&court, p)).collect();
        widths[2] = Some(0.5);
        let (_, fit) = size_departure(&court, &image, &widths, 0, wrong).unwrap();
        assert!(spatial_distance(fit.a, a) < 0.2, "{:?}", fit.a);
        assert_eq!(fit.b, b);
        widths.fill(None);
        assert!(size_departure(&court, &image, &widths, 0, wrong).is_none());
    }

    #[test]
    fn spatial_size_corrects_only_unsupported_shallow_net_excursions() {
        let (court, project) = baseline_camera();
        let knots = [0, 42, 87];
        let mut chain = FlightChain {
            points: vec![[2., 1., 1.8], [-0.32, 0.6, 1.8], [1., 3., 2.]],
            slowdowns: vec![0., 0.],
        };
        let image: Vec<_> = (0..=87)
            .map(|j| {
                let i = usize::from(j > 42);
                Some(project(chain.arc(i, &knots).at((j - knots[i]) as i64)))
            })
            .collect();
        let w = projected_width(&court, chain.points[1]).unwrap();
        let mut widths = vec![Some(w); 88];
        refine_net_turns(&court, &image, &widths, &knots, &mut chain);
        assert_eq!(chain.points[1][0], -0.32);
        widths.fill(Some(w * 0.8));
        refine_net_turns(&court, &image, &widths, &knots, &mut chain);
        assert!(chain.points[1][0] > 0.);
        chain.points[1][0] = -1.5;
        refine_net_turns(&court, &image, &widths, &knots, &mut chain);
        assert_eq!(chain.points[1][0], -1.5);
    }

    #[test]
    fn spatial_preview_resolves_net_side_without_dropping_an_arc() {
        let (court, project) = baseline_camera();
        let image: Vec<_> = (0..=45)
            .map(|i| {
                Some(project(ballistic_between(
                    [4., 1., 1.4],
                    [-0.18, 0.4, 1.9],
                    i,
                    45,
                )))
            })
            .collect();
        let mut path = vec![None; image.len()];
        assert!(complete_spatial_preview(&court, &image, &mut path).is_empty());
        assert!(path.iter().all(Option::is_some));
        for (pair, pixels) in path.windows(2).zip(image.windows(2)) {
            let p = pair[0].unwrap().position;
            assert!(ballistic_net_supported(
                &court,
                p,
                pair[1].unwrap().position,
                1. / 30.
            ));
            let q = court.project_world(p).unwrap();
            let obs = pixels[0].unwrap();
            assert!((obs[0] - q[0]).hypot(obs[1] - q[1]) < 0.01);
        }
    }

    #[test]
    fn spatial_flight_scores_each_measurement_once() {
        let court = spatial_slowing_camera();
        let p = [-3., 1., 2.];
        let mut image = vec![None; 21];
        let mut q = court.project_world(p).unwrap();
        q[0] += 0.01;
        image[10] = Some(q);
        let chain = FlightChain {
            points: vec![p; 3],
            slowdowns: vec![0.; 2],
        };
        let loss = flight_loss(&court, &image, &[0, 10, 20], &chain);
        assert!((loss - 0.0001).abs() < 1e-10, "{loss}");
    }

    #[test]
    fn spatial_sparse_descent_stays_above_the_floor_without_a_bounce() {
        let court = spatial_slowing_camera();
        let image: Vec<_> = (0..=43)
            .map(|i| {
                let u = i as f64 / 43.;
                let mut p = ballistic_between([-5., -2., 2.5], [-1., 2.3, -0.07], i, 43);
                p[0] += 4. * 0.4 * u * (1. - u * u);
                p[1] += 4.3 * 0.4 * u * (1. - u * u);
                if (9..=14).contains(&i) || (20..=24).contains(&i) {
                    None
                } else {
                    court.project_world(p)
                }
            })
            .collect();
        let mut path = vec![None; image.len()];
        let marks = complete_spatial_preview(&court, &image, &mut path);
        assert!(marks.is_empty(), "{marks:?}");
        assert!(path.iter().all(Option::is_some));
        assert!(path.last().unwrap().unwrap().position[2] >= 0.105);
        for pair in path.windows(2) {
            assert!(pair[0].unwrap().position[0] < pair[1].unwrap().position[0]);
        }
    }

    #[test]
    fn spatial_motion_with_small_speed_correction_has_no_hard_corner() {
        let court = spatial_slowing_camera();
        let image: Vec<_> = (0..51)
            .map(|i| {
                let t = (i as f64 - 25.) / 30.;
                let y = 2. * t + 3.3 * t.max(0.);
                court.project_world([-3. + t, y, 4.4 - GRAVITY_HALF * t * t])
            })
            .collect();
        let mut path = vec![None; image.len()];
        let hits = complete_spatial_preview(&court, &image, &mut path);
        assert!(hits.is_empty(), "{hits:?}");
        for w in path.windows(3) {
            let v = w[0].unwrap().position[1] - 2. * w[1].unwrap().position[1]
                + w[2].unwrap().position[1];
            assert!(v.abs() < 0.03, "{v}");
        }
    }

    #[test]
    fn spatial_replay_keeps_impacts_despite_short_false_tracks() {
        let court = spatial_slowing_camera();
        let knots = [0usize, 44, 72, 107, 151];
        let vertices = [
            [1., 2., 2.],
            [-5., 1., 2.1],
            [-2., 0.1, 2.5],
            [-6., 0.4, 2.6],
            [1., 3., 1.4],
        ];
        let expected = |i: usize| {
            let k = knots.partition_point(|j| *j < i).saturating_sub(1);
            ballistic_between(
                vertices[k],
                vertices[k + 1],
                (i - knots[k]) as i64,
                (knots[k + 1] - knots[k]) as i64,
            )
        };
        let mut raw: Vec<_> = (0..=151)
            .map(|i| court.project_world(expected(i)))
            .collect();
        raw[54] = Some([0.24, 0.84]);
        raw[62..64].fill(Some([0.12, 0.66]));
        raw[64..74].fill(Some([0.57, 0.32]));
        raw[84..86].fill(Some([0.29, 0.77]));
        raw[89..91].fill(Some([0.67, 0.84]));
        let mut path = vec![None; raw.len()];
        let contacts = complete_spatial_preview(&court, &raw, &mut path);
        assert!(path.iter().all(Option::is_some), "{contacts:?}");
        assert_eq!(contacts.len(), 3, "{contacts:?}");
        for (frame, ideal) in contacts.into_iter().zip([44, 72, 107]) {
            assert!(frame.abs_diff(ideal) <= 2, "{frame} vs {ideal}");
        }
        for (i, p) in path.into_iter().enumerate() {
            let p = p.unwrap();
            assert!(
                spatial_distance(p.position, expected(i)) < 0.45,
                "{i}: {:?}",
                p.position
            );
            if [54, 63, 70, 85, 90].contains(&i) {
                assert!(p.interpolated);
            }
        }
    }

    #[test]
    fn spatial_replay_does_not_connect_unobserved_flights() {
        let court = spatial_slowing_camera();
        let mut raw = vec![None; 106];
        for i in 0..=31 {
            raw[i] = court.project_world(ballistic_between(
                [-4., 1., 2.],
                [-1., 0., 1.],
                i as i64,
                31,
            ));
            raw[74 + i] =
                court.project_world(ballistic_between([3., 1., 2.], [-2., 0., 2.], i as i64, 31));
        }
        let mut path = vec![None; raw.len()];
        assert!(complete_spatial_preview(&court, &raw, &mut path).is_empty());
        assert!(path[..32].iter().chain(&path[74..]).all(Option::is_some));
        assert!(path[32..74].iter().all(Option::is_none));
    }

    fn spatial_slowing_camera() -> CourtTransform {
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 18. + 0.84_f64.sqrt() * x - 0.4 * z;
            [
                0.5 + 1.1 * y / depth,
                0.5 + 0.62 * (-0.4 * x - 0.84_f64.sqrt() * z) / depth,
            ]
        };
        CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_camera_dimensions([1116, 1980])
    }

    #[test]
    fn spatial_slowing_flight_has_no_midair_bend() {
        let court = spatial_slowing_camera();
        let image: Vec<_> = (0..=47)
            .map(|i| {
                let u = i as f64 / 47.;
                let mut p = ballistic_between([-6., -3., 2.2], [0., 3., 0.6], i, 47);
                p[0] += 6. * 0.3 * u * (1. - u);
                p[1] += 6. * 0.3 * u * (1. - u);
                (!(11..=18).contains(&i)).then(|| court.project_world(p).unwrap())
            })
            .collect();
        let mut path = vec![None; image.len()];
        let marks = complete_spatial_preview(&court, &image, &mut path);
        assert!(marks.is_empty(), "{marks:?}");
        for (i, (s, pixel)) in path.iter().zip(&image).enumerate() {
            let p = s.unwrap().position;
            let u = i as f64 / 47.;
            assert!(
                (p[0] - (-6. + 6. * u + 1.8 * u * (1. - u))).abs() < 0.3,
                "depth {i}: {p:?}"
            );
            if let Some(obs) = pixel {
                let q = court.project_world(p).unwrap();
                assert!((obs[0] - q[0]).hypot(obs[1] - q[1]) < 0.01);
            }
        }
    }

    #[test]
    fn spatial_noisy_apex_is_not_a_second_impact() {
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 18. + 0.84_f64.sqrt() * x - 0.4 * z;
            [
                0.5 + 1.1 * y / depth,
                0.5 + 0.62 * (-0.4 * x - 0.84_f64.sqrt() * z) / depth,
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
        .with_camera_dimensions([1116, 1980]);
        for offset in [0.012, 0.018] {
            let mut image = Vec::new();
            for frame in 0..=48 {
                let [x, y] = project(ballistic_between([5., 1., 1.4], [1., 0.4, 2.1], frame, 48));
                image.push(Some([
                    x,
                    y - if (20..=25).contains(&frame) {
                        offset
                    } else {
                        0.
                    },
                ]));
            }
            let mut path = vec![None; image.len()];
            let contacts = complete_spatial_preview(&court, &image, &mut path);
            assert!(contacts.is_empty(), "{contacts:?}");
            assert!(path.iter().all(Option::is_some));
            assert!(path
                .windows(2)
                .all(|p| p[1].unwrap().position[0] < p[0].unwrap().position[0]));
        }
    }

    #[test]
    fn spatial_preview_resolves_depth_switches_across_a_hidden_turn() {
        let project = |[x, y, z]: [f64; 3]| {
            let depth = 18. + 0.84_f64.sqrt() * x - 0.4 * z;
            [
                0.5 + 1.1 * y / depth,
                0.5 + 0.62 * (-0.4 * x - 0.84_f64.sqrt() * z) / depth,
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
        .with_camera_dimensions([1116, 1980]);
        let at = |i: i64| {
            if i <= 39 {
                ballistic_between([-7., -1., 2.8], [5., 1., 1.3], i, 39)
            } else {
                ballistic_between([5., 1., 1.3], [0.8, 0.2, 2.1], i - 39, 44)
            }
        };
        let mut image = Vec::new();
        let mut path = Vec::new();
        for i in 0..=83 {
            let p = at(i);
            let [u, v] = project(p);
            let observed = (!(36..=43).contains(&i))
                .then_some([(u * 512.).round() / 512., (v * 288.).round() / 288.]);
            image.push(observed);
            let height = p[2] + if (47..=62).contains(&i) { 1.6 } else { 0. };
            path.push(observed.map(|q| SpatialBallSample {
                position: spatial_image_at_height(&court, q, height).unwrap(),
                interpolated: false,
            }));
        }

        let contacts = complete_spatial_preview(&court, &image, &mut path);
        assert_eq!(contacts.len(), 1, "{contacts:?}");
        let k = contacts[0];
        assert!(k.abs_diff(39) <= 1, "{k}");
        for (i, p) in path.iter().enumerate() {
            let p = p.unwrap().position;
            let xyz = at(i as i64);
            assert!(spatial_distance(p, xyz) < 0.6, "{i}: {p:?} vs {xyz:?}");
            if let Some(q) = image[i] {
                let r = court.project_world(p).unwrap();
                assert!((r[0] - q[0]).hypot(r[1] - q[1]) < 0.008);
            }
        }
        for pair in path[k..].windows(2) {
            let horizontal = |s: Option<SpatialBallSample>| {
                let p = s.unwrap().position;
                p[0] + 0.55 * p[1]
            };
            assert!(horizontal(pair[1]) < horizontal(pair[0]));
        }
    }

    #[test]
    fn spatial_preview_does_not_invent_depth_from_one_pixel() {
        let court = CourtTransform::new([[0.1, 0.9], [0.3, 0.35], [0.7, 0.35], [0.9, 0.9]])
            .unwrap()
            .with_camera_dimensions([1280, 720]);
        assert!(court.spatial_projection().is_some());
        let mut image = vec![None; 65];
        image[25] = Some([0.6, 0.45]);
        let mut estimates = vec![None; 65];
        assert!(complete_spatial_preview(&court, &image, &mut estimates).is_empty());
        assert!(estimates.iter().all(Option::is_none));
    }

    #[test]
    fn spatial_unregistered_turn_preserves_observed_flight() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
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
        .with_camera_dimensions([1920, 1080]);
        let a = [-5., 0., 1.2];
        let b = [2., 1., 3.4];
        let c = [-4., 0., 2.0];
        let expected = |i: usize| {
            if i <= 45 {
                ballistic_between(a, b, i as i64, 45)
            } else {
                ballistic_between(b, c, i as i64 - 45, 45)
            }
        };
        let image: Vec<_> = (0..=90).map(|i| Some(project(expected(i)))).collect();
        let observations: Vec<_> = image
            .iter()
            .enumerate()
            .map(|(i, point)| {
                let [x, y] = point.unwrap();
                BallObservation {
                    frame: i as i64,
                    x,
                    y,
                }
            })
            .collect();
        let mut xyz: Vec<_> = (0..=90).map(|i| Some(expected(i))).collect();
        assert_eq!(spatial_contact_candidates(&xyz), [45]);
        xyz[43..=48].fill(None);
        assert_eq!(spatial_contact_candidates(&xyz), [45]);
        let mut preview: Vec<_> = (0..=90)
            .map(|i| {
                Some(SpatialBallSample {
                    position: expected(i),
                    interpolated: true,
                })
            })
            .collect();
        for (i, s) in preview.iter_mut().enumerate() {
            if xyz[i].is_none() {
                s.as_mut().unwrap().position[2] -= 0.25;
            }
        }
        let masked: Vec<_> = xyz.iter().map(|p| p.map(project)).collect();
        assert_eq!(
            complete_spatial_preview(&court, &masked, &mut preview),
            [45]
        );
        assert!(spatial_distance(preview[45].unwrap().position, b) < 0.02);
        for (i, p) in xyz.iter_mut().enumerate() {
            if ![35, 40, 50, 55].contains(&i) {
                *p = None;
            }
        }
        assert_eq!(spatial_contact_candidates(&xyz), [45]);
        for i in [35, 40, 50, 55] {
            xyz[i] = Some(ballistic_between(a, b, i as i64, 90));
        }
        assert!(spatial_contact_candidates(&xyz).is_empty());
        let mut bowed: Vec<_> = (0..=45)
            .map(|i| {
                let p = expected(i);
                let z = p[2] + 0.43 * (std::f64::consts::PI * i as f64 / 45.).sin();
                Some(SpatialBallSample {
                    position: spatial_image_at_height(&court, project(p), z).unwrap(),
                    interpolated: true,
                })
            })
            .collect();
        let mut sparse_image = image[..=45].to_vec();
        sparse_image[15..=27].fill(None);
        let detected = complete_spatial_preview(&court, &sparse_image, &mut bowed);
        assert!(detected.is_empty(), "{detected:?}");
        assert!(
            bowed
                .iter()
                .enumerate()
                .all(|(i, p)| (p.unwrap().position[0] - expected(i)[0]).abs() < 0.1),
            "unsupported depth drift"
        );
        let mut sparse = image.clone();
        sparse[54..63].fill(None);
        sparse[67..75].fill(None);
        let mut tail: Vec<_> = (0..=90)
            .map(|i| {
                (i <= 45).then(|| SpatialBallSample {
                    position: expected(i),
                    interpolated: false,
                })
            })
            .collect();
        complete_spatial_preview(&court, &sparse, &mut tail);
        assert!(tail[46..]
            .iter()
            .enumerate()
            .all(|(i, s)| spatial_distance(s.unwrap().position, expected(i + 46)) < 0.02));
        let mut estimates = stabilize_spatial_trajectory(&court, &observations, 0..=90);
        complete_spatial_preview(&court, &image, &mut estimates);
        for (i, sample) in estimates.iter().enumerate() {
            assert!(
                spatial_distance(sample.unwrap().position, expected(i)) < 0.6,
                "frame {i}: {sample:?}"
            );
        }
    }

    #[test]
    fn spatial_unsupported_tail_does_not_break_the_previous_independent_flight() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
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
        .with_camera_dimensions([1920, 1080]);
        let a = [-3., 0., 1.5];
        let b = [1., 1., 1.8];
        let mut image: Vec<_> = (0..=30)
            .map(|i| Some(project(ballistic_between(a, b, i, 30))))
            .collect();
        let observations: Vec<_> = image
            .iter()
            .enumerate()
            .map(|(i, point)| {
                let [x, y] = point.unwrap();
                BallObservation {
                    frame: i as i64,
                    x,
                    y,
                }
            })
            .collect();
        image.extend(std::iter::repeat_n(None, 30));
        let mut estimates = stabilize_spatial_trajectory(&court, &observations, 0..=60);
        let original = estimates.clone();
        complete_spatial_preview(&court, &image, &mut estimates);
        for i in 0..=30 {
            if let Some(sample) = original[i] {
                assert_eq!(estimates[i].unwrap().position, sample.position);
            }
            assert!(
                spatial_distance(
                    estimates[i].unwrap().position,
                    ballistic_between(a, b, i as i64, 30)
                ) < 0.6
            );
        }
        assert!(estimates
            .windows(2)
            .all(|p| spatial_link_supported(p[0].unwrap().position, p[1].unwrap().position)));
        assert!(estimates[31..].iter().all(|p| p.unwrap().interpolated));
    }

    #[test]
    fn spatial_flight_respects_calibrated_net_mesh() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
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
        .with_camera_dimensions([1920, 1080])
        .with_net(Some([[0., -4.5, 2.5], [0., 4.5, 2.5]].map(project)))
        .unwrap();
        assert!((court.estimated_net_height().unwrap() - 2.5).abs() < 0.001);
        let slowing = PreviewArc {
            a: [-2.25, 0., 1.7],
            b: [1.75, 0., 1.7],
            n: 18,
            slowdown: 0.25,
        };
        assert_eq!(slowing.at(9)[0], 0.);
        assert!(!slowing.clears_net(&court));
        assert!(PreviewArc {
            a: [-2.25, 0., 2.8],
            b: [1.75, 0., 2.8],
            ..slowing
        }
        .clears_net(&court));
        assert!(!ballistic_net_supported(
            &court,
            [-2., 0., 1.7],
            [2., 0., 1.7],
            0.6
        ));
        assert!(ballistic_net_supported(
            &court,
            [-2., 0., 2.8],
            [2., 0., 2.8],
            0.6
        ));
        assert!(ballistic_net_supported(
            &court,
            [-2., 0., 0.4],
            [2., 0., 0.4],
            0.6
        ));
    }

    #[test]
    fn spatial_preview_replaces_unreachable_anchor_and_keeps_rally_continuous() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9.0, -4.5, 0.0],
                [9.0, -4.5, 0.0],
                [9.0, 4.5, 0.0],
                [-9.0, 4.5, 0.0],
            ]
            .map(project),
        )
        .unwrap()
        .with_camera_dimensions([1920, 1080]);
        let position = |i: usize| {
            let t = (i as f64 - 15.0) / 30.0;
            [t * 2.0, 0.3 + t, 3.0 - GRAVITY_HALF * t * t]
        };
        let image: Vec<_> = (0..31).map(|i| Some(project(position(i)))).collect();
        let mut estimates: Vec<_> = (0..31)
            .map(|i| {
                if (5..=25).contains(&i) && !(13..=17).contains(&i) {
                    Some(SpatialBallSample {
                        position: position(i),
                        interpolated: false,
                    })
                } else {
                    None
                }
            })
            .collect();
        estimates[15] = Some(SpatialBallSample {
            position: [18.0, 0.0, 5.0],
            interpolated: false,
        });
        complete_spatial_preview(&court, &image, &mut estimates);
        assert!(estimates.iter().all(Option::is_some));
        assert!(estimates
            .windows(2)
            .all(|p| spatial_link_supported(p[0].unwrap().position, p[1].unwrap().position)));
        assert!(estimates[15].unwrap().interpolated);
        assert!(spatial_distance(estimates[15].unwrap().position, position(15)) < 0.1);
        assert_eq!(estimates[12].unwrap().position, position(12));
        let turn = project([0.0, 0.3, 2.5]);
        let corrected = spatial_flight_target(&court, turn, position(15)).unwrap();
        let reprojection = court.project_world(corrected).unwrap();
        assert!((turn[0] - reprojection[0]).hypot(turn[1] - reprojection[1]) < 1e-6);
        let mut sparse = vec![None; 31];
        for i in [0, 30] {
            let mut p = position(i);
            p[2] -= 0.6;
            sparse[i] = Some(SpatialBallSample {
                position: p,
                interpolated: false,
            });
        }
        let mut partial = image.clone();
        partial[14..=16].fill(None);
        complete_spatial_preview(&court, &partial, &mut sparse);
        for i in 14..=16 {
            let expected = ballistic_between(
                sparse[13].unwrap().position,
                sparse[17].unwrap().position,
                i - 13,
                4,
            );
            let restored = sparse[i as usize].unwrap();
            assert!(restored.interpolated);
            assert!(
                spatial_distance(restored.position, expected) < 1e-6,
                "missing frame jumps back to the distant arc"
            );
        }
        let mut unknown = vec![None; 31];
        complete_spatial_preview(&court, &[None; 31], &mut unknown);
        assert!(unknown.iter().all(Option::is_none));
    }
    #[test]
    fn spatial_stabilizer_reconstructs_bounded_occlusion_without_changing_observations() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let court = CourtTransform::new(corners)
            .unwrap()
            .with_camera_dimensions([1920, 1080]);
        let expected = |frame: i64| {
            let t = (frame - 30) as f64 / 30.0;
            [1.0 + 2.0 * t, 0.3 + t, 6.0 - GRAVITY_HALF * t * t]
        };
        let points: Vec<_> = (0..=60)
            .filter(|frame| !(28..=32).contains(frame))
            .map(|frame| {
                let [x, y] = project(expected(frame));
                BallObservation { frame, x, y }
            })
            .collect();
        let recovered = stabilize_spatial_trajectory(&court, &points, 0..=60);
        for (frame, sample) in recovered.iter().enumerate().take(33).skip(28) {
            let value = sample.expect("bounded gap must be reconstructed");
            assert!(value.interpolated);
            assert!(spatial_distance(value.position, expected(frame as i64)) < 1e-5);
        }
        assert!(!recovered[27].unwrap().interpolated);
        assert!(recovered[27..=33]
            .windows(2)
            .all(|p| spatial_link_supported(p[0].unwrap().position, p[1].unwrap().position)));
        let long: Vec<_> = points
            .iter()
            .copied()
            .filter(|p| !(24..=37).contains(&p.frame))
            .collect();
        let uncertain = stabilize_spatial_trajectory(&court, &long, 0..=60);
        assert!(uncertain[24..=37].iter().all(Option::is_none));
        assert!(stabilize_spatial_trajectory(&court, &points, 61..=65)
            .iter()
            .all(Option::is_none));
        assert!(estimate_spatial_position(&court, &points, 30).is_none());
    }

    #[test]
    fn spatial_stabilizer_keeps_quantized_flight_continuous_across_windows() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let court = CourtTransform::new(corners)
            .unwrap()
            .with_camera_dimensions([1920, 1080]);
        let points: Vec<_> = (0..=48)
            .filter(|frame| !(22..=25).contains(frame))
            .map(|frame| {
                let t = (frame - 24) as f64 / 30.0;
                let [x, y] = project([1.0 + 3.0 * t, 0.3 + t, 5.0 - 4.905 * t * t]);
                BallObservation {
                    frame,
                    x: (x * 512.0).round() / 512.0,
                    y: (y * 288.0).round() / 288.0,
                }
            })
            .collect();
        let recovered = stabilize_spatial_trajectory(&court, &points, 0..=48);
        assert!(
            recovered[6..43].iter().all(Option::is_some),
            "quantized flight must remain continuous: {:?}",
            recovered
                .iter()
                .enumerate()
                .filter(|(_, p)| p.is_none())
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        );
        for triple in recovered[6..43].windows(3) {
            let [a, b, c] = [
                triple[0].unwrap().position,
                triple[1].unwrap().position,
                triple[2].unwrap().position,
            ];
            let error = spatial_distance(
                std::array::from_fn(|i| a[i] + c[i]),
                [2.0 * b[0], 2.0 * b[1], 2.0 * b[2] - 9.81 / 900.0],
            );
            assert!(error < 0.12, "unphysical kink: {error}");
        }
        assert!(recovered[22..=25].iter().all(|p| p.unwrap().interpolated));
        let image: Vec<_> = (0..=48)
            .map(|i| measured_at(&points, i).map(|p| [p.x, p.y]))
            .collect();
        let mut preview = recovered;
        preview[10..38].fill(None);
        complete_spatial_preview(&court, &image, &mut preview);
        let peak = preview
            .windows(3)
            .map(|w| {
                let mid = ballistic_between(w[0].unwrap().position, w[2].unwrap().position, 1, 2);
                let p = w[1].unwrap().position;
                (mid[0] - p[0]).hypot(mid[2] - p[2])
            })
            .fold(0.0_f64, f64::max);
        assert!(peak < 0.005, "side view deviation {peak} m");
    }
    #[test]
    fn spatial_path_does_not_restart_at_unreachable_depth_after_one_missing_frame() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9.0, -4.5, 0.0],
                [9.0, -4.5, 0.0],
                [9.0, 4.5, 0.0],
                [-9.0, 4.5, 0.0],
            ]
            .map(project),
        )
        .unwrap()
        .with_camera_dimensions([1920, 1080]);
        let candidates: Vec<_> = (0..=20)
            .map(|frame| {
                if frame == 10 {
                    return vec![];
                }
                let t = frame as f64 / 30.0;
                let fit = [if frame > 10 { 12.0 } else { 0.0 }, 0.0, 3.0, 2.0, 0.0, 0.0];
                vec![FlightCandidate {
                    position: flight_position(fit, t),
                    velocity: flight_velocity(fit, t),
                    cost: 0.1,
                }]
            })
            .collect();
        let recovered = select_flight_path(&court, &[], 0, &candidates);
        assert!(recovered.iter().filter(|p| p.is_some()).count() >= 10);
        let mut previous: Option<(usize, [f64; 3])> = None;
        for (frame, sample) in recovered.iter().enumerate() {
            if let Some(sample) = sample {
                if let Some((before, p)) = previous {
                    assert!(
                        spatial_distance(p, sample.position)
                            <= 35.0 * (frame - before) as f64 / 30.0 + 0.12,
                        "unreachable restart at {frame}"
                    );
                }
                previous = Some((frame, sample.position));
            }
        }
    }
    #[test]
    fn spatial_stabilizer_connects_short_flights_at_observed_impact() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let court = CourtTransform::new(corners)
            .unwrap()
            .with_camera_dimensions([1920, 1080]);
        let expected = |frame: i64| {
            let t = (frame - 15) as f64 / 30.0;
            let v = if t < 0.0 {
                [1.0, 0.0, -4.0]
            } else {
                [9.0, -2.0, 3.0]
            };
            [v[0] * t, v[1] * t, 2.4 + v[2] * t - GRAVITY_HALF * t * t]
        };
        let points: Vec<_> = (0..=30)
            .filter(|frame| *frame != 16)
            .map(|frame| {
                let [x, y] = project(expected(frame));
                BallObservation { frame, x, y }
            })
            .collect();
        let recovered = stabilize_spatial_trajectory(&court, &points, 0..=30);
        assert!(
            recovered.iter().all(Option::is_some),
            "observed contact with short flights must be continuous"
        );
        for (frame, sample) in recovered.iter().enumerate() {
            assert!(spatial_distance(sample.unwrap().position, expected(frame as i64)) < 1e-4);
        }
        assert!(recovered[16].unwrap().interpolated);
    }
    #[test]
    fn spatial_position_uses_court_camera_and_rejects_missing_frame() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let court = CourtTransform::new(corners)
            .unwrap()
            .with_camera_dimensions([1920, 1080]);
        let points: Vec<_> = (0..=60)
            .map(|frame| {
                let t = (frame - 30) as f64 / 30.0;
                let [x, y] = project([1.0 + 2.0 * t, 0.3 + t, 6.0 - GRAVITY_HALF * t * t]);
                BallObservation { frame, x, y }
            })
            .collect();
        let short = &points[15..46];
        for frame in 21..=39 {
            let t = (frame - 30) as f64 / 30.0;
            let expected = [1.0 + 2.0 * t, 0.3 + t, 6.0 - GRAVITY_HALF * t * t];
            let recovered = estimate_spatial_position(&court, short, frame)
                .unwrap_or_else(|| panic!("Valid flight arc missing at {frame}"));
            assert!(recovered
                .iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() < 1e-6));
        }
        let estimates = estimate_spatial_trajectory(&court, short, 15..=45);
        assert!(estimates.iter().filter(|p| p.is_some()).count() >= 25);
        assert!(estimates.windows(2).all(|pair| match pair {
            [Some(a), Some(b)] => spatial_link_supported(*a, *b),
            _ => true,
        }));
        let missing: Vec<_> = points.iter().copied().filter(|p| p.frame != 30).collect();
        assert_eq!(estimate_spatial_position(&court, &missing, 30), None);
        assert!(!spatial_link_supported([0.0, 0.0, 1.0], [5.0, 0.0, 1.0]));
        assert!(spatial_link_supported([0.0, 0.0, 1.0], [0.2, 0.1, 1.1]));
        let p = estimate_spatial_position(&court, &points, 30).unwrap();
        assert!(
            (p[0] - 1.0).abs() < 1e-6 && (p[1] - 0.3).abs() < 1e-6 && (p[2] - 6.0).abs() < 1e-6
        );
        assert!(estimate_spatial_position(&court, &points, 61).is_none());
        assert!(
            estimate_spatial_position(&CourtTransform::new(corners).unwrap(), &points, 30)
                .is_none()
        );
    }
}
