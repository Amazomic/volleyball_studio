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
    let p = court.spatial_projection()?;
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

fn spatial_bridge_step(
    previous: [f64; 3],
    target: [f64; 3],
    right: [f64; 3],
    remaining: usize,
) -> [f64; 3] {
    let limit = 35.0 / 30.0 + 0.15;
    let safe: [f64; 3] =
        std::array::from_fn(|i| previous[i] + (right[i] - previous[i]) / (remaining + 1) as f64);
    let valid = |p| {
        spatial_distance(previous, p) <= limit
            && spatial_distance(p, right) <= limit * remaining as f64
    };
    if valid(target) {
        return target;
    }
    let mut lo = 0.0;
    let mut hi = 1.0;
    for _ in 0..20 {
        let u = (lo + hi) * 0.5;
        let p = std::array::from_fn(|i| safe[i] + u * (target[i] - safe[i]));
        if valid(p) {
            lo = u;
        } else {
            hi = u;
        }
    }
    std::array::from_fn(|i| safe[i] + lo * (target[i] - safe[i]))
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

pub fn complete_spatial_preview(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    estimates: &mut [Option<SpatialBallSample>],
) -> Vec<usize> {
    if image.len() != estimates.len() || court.spatial_projection().is_none() {
        return Vec::new();
    }
    let anchors: Vec<_> = estimates
        .iter()
        .enumerate()
        .filter_map(|(i, value)| value.map(|sample| (i, sample)))
        .collect();
    let mut accepted = Vec::new();
    if anchors.windows(2).all(|p| {
        spatial_distance(p[0].1.position, p[1].1.position)
            <= (p[1].0 - p[0].0) as f64 * (35.0 / 30.0 + 0.15)
    }) {
        accepted = anchors;
    } else {
        let mut paths = vec![(1usize, None); anchors.len()];
        for i in 0..anchors.len() {
            for j in 0..i {
                let dt = (anchors[i].0 - anchors[j].0) as f64;
                if paths[j].0 + 1 > paths[i].0
                    && spatial_distance(anchors[i].1.position, anchors[j].1.position)
                        <= dt * (35.0 / 30.0 + 0.15)
                {
                    paths[i] = (paths[j].0 + 1, Some(j));
                }
            }
        }
        let mut current = paths
            .iter()
            .enumerate()
            .max_by_key(|(_, p)| p.0)
            .map(|(i, _)| i);
        while let Some(i) = current {
            accepted.push(anchors[i]);
            current = paths[i].1;
        }
        accepted.reverse();
    }
    if accepted.is_empty() {
        let Some((i, position)) = image.iter().enumerate().find_map(|(i, p)| {
            spatial_image_at_height(court, (*p)?, 1.5)
                .filter(|p| spatial_inside(*p))
                .map(|position| (i, position))
        }) else {
            return Vec::new();
        };
        accepted.push((
            i,
            SpatialBallSample {
                position,
                interpolated: true,
            },
        ));
    }
    estimates.fill(None);
    for &(i, sample) in &accepted {
        estimates[i] = Some(sample);
    }
    for pair in accepted.windows(2) {
        let [(a, left), (b, right)] = [pair[0], pair[1]];
        let n = b - a;
        if n <= 1 {
            continue;
        }
        let arc = |i: usize| ballistic_between(left.position, right.position, i as i64, n as i64);
        let supported = (1..=n).all(|i| {
            let p = arc(i);
            (0.0..=10.0).contains(&p[2]) && spatial_link_supported(arc(i - 1), p)
        });
        let mut previous = left.position;
        for i in 1..n {
            let u = i as f64 / n as f64;
            let base = if supported {
                arc(i)
            } else {
                std::array::from_fn(|k| {
                    left.position[k] + (right.position[k] - left.position[k]) * u
                })
            };
            let target = image[a + i]
                .and_then(|p| {
                    if supported {
                        spatial_flight_target(court, p, base)
                    } else {
                        spatial_image_near(court, p, base)
                    }
                })
                .map_or(base, |p| {
                    let weight = (i.min(n - i) as f64 / 3.0).min(1.0);
                    std::array::from_fn(|k| base[k] + weight * (p[k] - base[k]))
                });
            let position = spatial_bridge_step(previous, target, right.position, n - i);
            previous = position;
            estimates[a + i] = Some(SpatialBallSample {
                position,
                interpolated: true,
            });
        }
    }
    let velocity = |a: (usize, SpatialBallSample), b: (usize, SpatialBallSample)| {
        let dt = (b.0 - a.0) as f64 / 30.0;
        if dt > 0.2 {
            return [0.0; 3];
        }
        std::array::from_fn(|k| (b.1.position[k] - a.1.position[k]) / dt)
    };
    let first = accepted[0];
    let last = *accepted.last().unwrap();
    let initial_velocity = accepted.get(1).map_or([0.0; 3], |b| velocity(first, *b));
    let final_velocity = accepted
        .iter()
        .rev()
        .nth(1)
        .map_or([0.0; 3], |a| velocity(*a, last));
    spatial_fill_edge(
        court,
        image,
        estimates,
        first.0,
        (0..first.0).rev(),
        initial_velocity,
        -1.0,
    );
    spatial_fill_edge(
        court,
        image,
        estimates,
        last.0,
        last.0 + 1..image.len(),
        final_velocity,
        1.0,
    );
    refine_spatial_gaps(court, image, estimates);
    refine_preview_arcs(court, image, estimates);
    let supported: Vec<_> = estimates
        .iter()
        .zip(image)
        .map(|(p, obs)| obs.and(p.map(|s| s.position)))
        .collect();
    let contacts = spatial_contact_candidates(&supported);
    let mut fixed = vec![false; estimates.len()];
    for &i in &contacts {
        fixed[i] = true;
        if supported[i].is_none() && estimates[i].is_some_and(|p| p.interpolated) {
            if let (Some(a), Some(b)) = (
                flight_side(&supported, i, -1),
                flight_side(&supported, i, 1),
            ) {
                let joint = std::array::from_fn(|k| (a.origin[k] + b.origin[k]) * 0.5);
                if spatial_inside(joint)
                    && [i - 1, i + 1].iter().all(|&j| {
                        estimates[j].is_some_and(|p| {
                            spatial_link_supported(p.position, joint)
                                && ballistic_net_supported(court, p.position, joint, 1. / 30.)
                        })
                    })
                {
                    estimates[i] = Some(SpatialBallSample {
                        position: joint,
                        interpolated: true,
                    });
                }
            }
        }
    }
    align_preview_depth(court, image, estimates, &fixed);
    for _ in 0..12 {
        for parity in [1, 2] {
            for i in (parity..estimates.len().saturating_sub(1)).step_by(2) {
                if fixed[i] {
                    continue;
                }
                let (Some(a), Some(p), Some(b)) =
                    (estimates[i - 1], estimates[i], estimates[i + 1])
                else {
                    continue;
                };
                if !p.interpolated || a.position == b.position {
                    continue;
                }
                let mid = ballistic_between(a.position, b.position, 1, 2);
                let next = std::array::from_fn(|k| (p.position[k] + mid[k]) * 0.5);
                if !spatial_inside(next)
                    || !spatial_link_supported(a.position, next)
                    || !spatial_link_supported(next, b.position)
                    || !ballistic_net_supported(court, a.position, next, 1. / 30.)
                    || !ballistic_net_supported(court, next, b.position, 1. / 30.)
                {
                    continue;
                }
                if let Some([x, y]) = image[i] {
                    if !court
                        .project_world(next)
                        .is_some_and(|q| (q[0] - x).hypot(q[1] - y) <= 0.012)
                    {
                        continue;
                    }
                }
                estimates[i] = Some(SpatialBallSample {
                    position: next,
                    interpolated: true,
                });
            }
        }
    }
    contacts
}

fn align_preview_depth(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    estimates: &mut [Option<SpatialBallSample>],
    fixed: &[bool],
) {
    let mut previous = None;
    let last = image.iter().rposition(Option::is_some);
    for i in 0..estimates.len() {
        let Some(p) = estimates[i] else {
            previous = None;
            continue;
        };
        if !fixed[i]
            && p.interpolated
            && (previous.is_some() || image[i].is_none())
            && Some(i) != last
        {
            continue;
        }
        let Some((start, a)) = previous.replace((i, p.position)) else {
            continue;
        };
        if !(8..=60).contains(&(i - start)) {
            continue;
        }
        let target =
            |j: usize| ballistic_between(a, p.position, (j - start) as i64, (i - start) as i64);
        if !(start + 1..i).any(|j| {
            estimates[j].is_some_and(|s| {
                let q = target(j);
                (s.position[0] - q[0]).hypot(s.position[1] - q[1]) > 0.15
            })
        }) {
            continue;
        }
        let mut path = vec![a];
        let mut valid = true;
        for (j, obs) in image.iter().enumerate().take(i).skip(start + 1) {
            let Some(pixel) = obs else { continue };
            let Some(q) = point_at_flight_depth(court, *pixel, target(j)) else {
                valid = false;
                break;
            };
            let n = j - start + 1 - path.len();
            if n > 15 {
                valid = false;
                break;
            }
            let from = *path.last().unwrap();
            for step in 1..=n {
                path.push(ballistic_between(from, q, step as i64, n as i64));
            }
        }
        if !valid || path.len() < 3 {
            continue;
        }
        let n = i - start + 1 - path.len();
        if n > 15 {
            continue;
        }
        let from = *path.last().unwrap();
        for step in 1..=n {
            path.push(ballistic_between(from, p.position, step as i64, n as i64));
        }
        if path.windows(2).any(|w| {
            !spatial_inside(w[1])
                || !spatial_link_supported(w[0], w[1])
                || !ballistic_net_supported(court, w[0], w[1], 1. / 30.)
        }) || path
            .iter()
            .zip(&estimates[start..=i])
            .any(|(q, s)| s.is_none_or(|s| spatial_distance(s.position, *q) > 2.0))
        {
            continue;
        }
        for (s, q) in estimates[start + 1..i]
            .iter_mut()
            .zip(path.into_iter().skip(1))
        {
            *s = Some(SpatialBallSample {
                position: q,
                interpolated: true,
            });
        }
    }
}

fn point_at_flight_depth(
    court: &CourtTransform,
    pixel: [f64; 2],
    target: [f64; 3],
) -> Option<[f64; 3]> {
    let a = spatial_image_at_height(court, pixel, 0.)?;
    let b = spatial_image_at_height(court, pixel, 1.)?;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = dx * dx + dy * dy;
    if length < 0.25 {
        return None;
    }
    let z = ((target[0] - a[0]) * dx + (target[1] - a[1]) * dy) / length;
    Some([a[0] + z * dx, a[1] + z * dy, z])
}

fn refine_preview_arcs(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    estimates: &mut [Option<SpatialBallSample>],
) {
    let Some(projection) = court.spatial_projection() else {
        return;
    };
    let samples: Vec<_> = image
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let [x, y] = (*p)?;
            Some(BallObservation {
                frame: i as i64,
                x,
                y,
            })
        })
        .collect();
    let mut lo = 0;
    while lo < samples.len() {
        let start = samples[lo].frame as usize;
        let hi = samples.partition_point(|p| p.frame <= start as i64 + 60);
        let mut next = lo + 1;
        for end in (lo + 11..hi).rev() {
            let last = samples[end].frame as usize;
            if last - start < 18 {
                break;
            }
            if estimates[start + 1..last]
                .iter()
                .any(|v| !v.is_some_and(|p| p.interpolated))
            {
                continue;
            }
            let window = &samples[lo..=end];
            if window.len() * 2 < last - start + 1
                || window.windows(2).any(|p| p[1].frame - p[0].frame > 15)
            {
                continue;
            }
            let Some(arc) = checked_flight_arc(court, &projection, window) else {
                continue;
            };
            let compatible = |i: usize| {
                estimates[i].is_some_and(|p| {
                    spatial_distance(p.position, arc.at(i as i64))
                        < if p.interpolated { 0.35 } else { 0.04 }
                })
            };
            if !compatible(start)
                && (start > 0 || !estimates[start].is_some_and(|p| p.interpolated))
                || !compatible(last)
                    && (last + 1 < estimates.len()
                        || !estimates[last].is_some_and(|p| p.interpolated))
            {
                continue;
            }
            if start > 0
                && estimates[start - 1]
                    .is_some_and(|p| !spatial_link_supported(p.position, arc.at(start as i64)))
                || estimates
                    .get(last + 1)
                    .copied()
                    .flatten()
                    .is_some_and(|p| !spatial_link_supported(arc.at(last as i64), p.position))
            {
                continue;
            }
            for (i, p) in estimates[start..=last].iter_mut().enumerate() {
                if let Some(p) = p.as_mut().filter(|p| p.interpolated) {
                    p.position = arc.at((start + i) as i64);
                }
            }
            next = end;
            break;
        }
        lo = next;
    }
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

fn refine_spatial_gaps(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    estimates: &mut [Option<SpatialBallSample>],
) {
    let mut previous = None;
    for (i, observation) in image.iter().enumerate() {
        let Some(sample) = estimates[i] else {
            previous = None;
            continue;
        };
        if observation.is_none() && sample.interpolated {
            continue;
        }
        let Some((start, left)) = previous.replace((i, sample.position)) else {
            continue;
        };
        let n = (i - start) as i64;
        if !(2..=SPATIAL_MAX_MISSING_FRAMES + 1).contains(&n)
            || !ballistic_net_supported(court, left, sample.position, n as f64 / 30.0)
        {
            continue;
        }
        let arc = |step| ballistic_between(left, sample.position, step, n);
        if (1..=n).all(|step| {
            spatial_inside(arc(step)) && spatial_link_supported(arc(step - 1), arc(step))
        }) {
            for (j, point) in estimates[start + 1..i].iter_mut().enumerate() {
                if let Some(point) = point {
                    point.position = arc(j as i64 + 1);
                }
            }
        }
    }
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
