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
                spatial_image_near(court, p, if dt.abs() <= 0.4 { predicted } else { previous })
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
) {
    if image.len() != estimates.len() || court.spatial_projection().is_none() {
        return;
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
            return;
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
                .and_then(|p| spatial_image_near(court, p, base))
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
}

#[derive(Clone, Copy, Debug)]
pub enum SpatialContactConstraint {
    Player {
        floor: [f64; 2],
        landmark: Option<[f64; 2]>,
    },
    Serve {
        floor: [f64; 2],
        landmark: Option<[f64; 2]>,
    },
    HiddenServe {
        next_floor: [f64; 2],
        frames_to_observation: usize,
    },
    Floor,
    Net {
        height: f64,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct SpatialContact {
    pub frame: usize,
    pub image: [f64; 2],
    pub constraint: SpatialContactConstraint,
}

#[derive(Default, Debug)]
pub struct SpatialContactFit {
    pub matched_frames: Vec<usize>,
    pub unsupported_segments: usize,
}

#[derive(Clone, Copy)]
struct ContactFitPoint {
    position: [f64; 3],
    cost: f64,
    matched: bool,
}

struct ContactFitNode {
    frame: usize,
    points: Vec<ContactFitPoint>,
}

fn contact_candidates(court: &CourtTransform, contact: SpatialContact) -> Vec<ContactFitPoint> {
    let candidate = |z: f64| {
        let p = spatial_image_at_height(court, contact.image, z)?;
        if !spatial_inside(p) {
            return None;
        }
        let cost = match contact.constraint {
            SpatialContactConstraint::Player { floor, landmark }
            | SpatialContactConstraint::Serve { floor, landmark } => {
                let reach = (p[0] - floor[0]).hypot(p[1] - floor[1]);
                if reach > 1.5 {
                    return None;
                }
                let landmark_cost = landmark
                    .and_then(|image| spatial_image_at_height(court, image, z))
                    .map_or(0.0, |hand| {
                        (spatial_distance(p, hand) - 0.25).max(0.0).powi(2)
                    });
                0.4 * reach * reach + 0.1 * landmark_cost
            }
            SpatialContactConstraint::HiddenServe {
                next_floor,
                frames_to_observation,
            } => {
                use crate::court_geometry::{
                    COURT_LENGTH_M, COURT_WIDTH_M, ON_COURT_LENGTH_MARGIN_M,
                    ON_COURT_WIDTH_MARGIN_M,
                };
                let distance = (p[0] - next_floor[0]).hypot(p[1] - next_floor[1]);
                if p[0] * next_floor[0].signum() < COURT_LENGTH_M / 2.0
                    || p[0].abs() > COURT_LENGTH_M / 2.0 + ON_COURT_LENGTH_MARGIN_M
                    || p[1].abs() > COURT_WIDTH_M / 2.0 + ON_COURT_WIDTH_MARGIN_M
                    || p[2] < 0.3
                    || distance > 8.0 * frames_to_observation as f64 / 30.0
                {
                    return None;
                }
                0.0025 * distance * distance
            }
            SpatialContactConstraint::Floor => 0.0,
            SpatialContactConstraint::Net { height } => {
                if p[0].abs() > 0.35 || p[1].abs() > 4.7 || p[2] > height + 0.15 {
                    return None;
                }
                p[0] * p[0]
            }
        };
        Some(ContactFitPoint {
            position: p,
            cost,
            matched: true,
        })
    };
    match contact.constraint {
        SpatialContactConstraint::Floor => candidate(0.105).into_iter().collect(),
        SpatialContactConstraint::Player { .. }
        | SpatialContactConstraint::Serve { .. }
        | SpatialContactConstraint::HiddenServe { .. } => (1..=42)
            .filter_map(|i| candidate(i as f64 / 10.0))
            .collect(),
        SpatialContactConstraint::Net { height } => {
            if !height.is_finite() || !(1.0..=4.0).contains(&height) {
                return vec![];
            }
            (0..=42)
                .filter_map(|i| candidate(i as f64 / 10.0))
                .collect()
        }
    }
}

fn edge_fit_candidates(
    court: &CourtTransform,
    image: Option<[f64; 2]>,
    prior: Option<SpatialBallSample>,
) -> Vec<ContactFitPoint> {
    let mut points: Vec<_> = (0..=40)
        .filter_map(|i| {
            let p = spatial_image_at_height(court, image?, i as f64 * 0.25)?;
            spatial_inside(p).then_some(ContactFitPoint {
                position: p,
                cost: prior.map_or(0.0, |s| 0.025 * spatial_distance(s.position, p).powi(2)),
                matched: false,
            })
        })
        .collect();
    if let Some(sample) = prior.filter(|s| spatial_inside(s.position)) {
        points.push(ContactFitPoint {
            position: sample.position,
            cost: 0.0,
            matched: false,
        });
    }
    points
}

fn contact_arc_score(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    a: [f64; 3],
    b: [f64; 3],
    start: usize,
    end: usize,
) -> Option<(f64, bool)> {
    let n = end - start;
    let dt = n as f64 / 30.0;
    let v: [f64; 3] = std::array::from_fn(|i| (b[i] - a[i]) / dt);
    if spatial_distance(v, [0.0; 3]) > 35.0 {
        return None;
    }
    let v0 = [v[0], v[1], v[2] + GRAVITY_HALF * dt];
    let v1 = [v[0], v[1], v[2] - GRAVITY_HALF * dt];
    let apex = (v0[2] / (2.0 * GRAVITY_HALF)).clamp(0.0, dt);
    let ballistic = spatial_distance(v0, [0.0; 3]) <= 35.0
        && spatial_distance(v1, [0.0; 3]) <= 35.0
        && a[2] + v0[2] * apex - GRAVITY_HALF * apex * apex <= 10.0;
    let ballistic = ballistic && ballistic_net_supported(court, a, b, dt);
    if !ballistic {
        return Some((1000.0, false));
    }
    let mut residual = 0.0;
    let mut maximum = 0.0_f64;
    let mut count = 0;
    let step = (n / 40).max(1);
    let mut sampled = 0;
    for i in (0..n).step_by(step).chain(std::iter::once(n)) {
        sampled += 1;
        let Some(p) = image[start + i] else { continue };
        let projected = court.project_world(ballistic_between(a, b, i as i64, n as i64))?;
        let e = (p[0] - projected[0]).hypot(p[1] - projected[1]);
        maximum = maximum.max(e);
        residual += if e <= 0.03 {
            e * e
        } else {
            0.0009 + 0.06 * (e - 0.03)
        };
        count += 1;
    }
    let mean = residual / count.max(1) as f64;
    let supported =
        mean <= 0.0009 && maximum <= 0.05 && count >= sampled.min(3) && count * 4 >= sampled;
    let cost = mean * 20000.0 + if supported { 0.0 } else { 1000.0 };
    Some((cost, supported))
}

fn serve_preparation_ray(
    court: &CourtTransform,
    image: [f64; 2],
    strike: [f64; 3],
) -> Option<[f64; 3]> {
    let a = spatial_image_at_height(court, image, 0.0)?;
    let b = spatial_image_at_height(court, image, 1.0)?;
    let d = [b[0] - a[0], b[1] - a[1]];
    let norm = d[0] * d[0] + d[1] * d[1];
    if norm < 1e-10 {
        return None;
    }
    let z = ((strike[0] - a[0]) * d[0] + (strike[1] - a[1]) * d[1]) / norm;
    let position = [a[0] + z * d[0], a[1] + z * d[1], z];
    (spatial_inside(position)
        && z >= 0.105
        && (position[0] - strike[0]).hypot(position[1] - strike[1]) <= 2.5
        && court.project_world(position).is_some())
    .then_some(position)
}

fn supported_serve_toss(
    samples: &[Option<[f64; 3]>],
    strike: [f64; 3],
) -> Option<(usize, [f64; 3])> {
    let end = samples.len().checked_sub(1)?;
    for start in end.saturating_sub(45)..end.saturating_sub(5) {
        if samples[start].is_none() {
            continue;
        }
        let mut numerator = [0.0; 3];
        let mut denominator = 0.0;
        let mut min_height = strike[2];
        let mut max_height = strike[2];
        let mut count = 0;
        for (i, sample) in samples.iter().enumerate().take(end).skip(start) {
            let Some(p) = sample else { continue };
            let t = -((end - i) as f64) / 30.0;
            let adjusted = [
                p[0] - strike[0],
                p[1] - strike[1],
                p[2] - strike[2] + GRAVITY_HALF * t * t,
            ];
            for k in 0..3 {
                numerator[k] += t * adjusted[k];
            }
            denominator += t * t;
            min_height = min_height.min(p[2]);
            max_height = max_height.max(p[2]);
            count += 1;
        }
        if count < 6 || count * 2 < end - start || max_height - min_height < 0.30 {
            continue;
        }
        let velocity = numerator.map(|n| n / denominator);
        let duration = (end - start) as f64 / 30.0;
        if velocity[0].hypot(velocity[1]) > 4.0
            || spatial_distance(velocity, [0.0; 3]) > 12.0
            || spatial_distance(
                [
                    velocity[0],
                    velocity[1],
                    velocity[2] + 2.0 * GRAVITY_HALF * duration,
                ],
                [0.0; 3],
            ) > 12.0
        {
            continue;
        }
        let mut error = 0.0;
        let mut valid = true;
        for (i, sample) in samples.iter().enumerate().take(end).skip(start) {
            let t = -((end - i) as f64) / 30.0;
            let predicted = [
                strike[0] + velocity[0] * t,
                strike[1] + velocity[1] * t,
                strike[2] + velocity[2] * t - GRAVITY_HALF * t * t,
            ];
            if !spatial_inside(predicted) || predicted[2] < 0.105 {
                valid = false;
                break;
            }
            if let Some(p) = sample {
                let residual = spatial_distance(*p, predicted);
                if residual > 0.35 {
                    valid = false;
                    break;
                }
                error += residual * residual;
            }
        }
        if valid && error / count as f64 <= 0.15_f64.powi(2) {
            return Some((start, velocity));
        }
    }
    None
}

fn reconstruct_serve_preparation(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    estimates: &mut [Option<SpatialBallSample>],
    launch: usize,
) {
    let Some(strike) = estimates.get(launch).copied().flatten().map(|s| s.position) else {
        return;
    };
    if launch == 0 || !spatial_inside(strike) {
        return;
    }
    let mut samples: Vec<_> = image[..launch]
        .iter()
        .map(|p| p.and_then(|p| serve_preparation_ray(court, p, strike)))
        .collect();
    samples.push(Some(strike));
    let toss = supported_serve_toss(&samples, strike);
    let mut anchors = Vec::new();
    for (i, sample) in samples.iter().enumerate().take(launch) {
        let Some(p) = sample else {
            continue;
        };
        let mut smoothed = *p;
        for (k, value) in smoothed.iter_mut().enumerate() {
            let mut neighborhood: Vec<_> = samples[i.saturating_sub(2)..(i + 3).min(launch)]
                .iter()
                .flatten()
                .map(|p| p[k])
                .collect();
            neighborhood.sort_by(f64::total_cmp);
            *value = neighborhood[neighborhood.len() / 2];
        }
        anchors.push((i, smoothed));
    }
    if let Some((start, velocity)) = toss {
        anchors.retain(|(i, _)| *i < start);
        for i in start..launch {
            let t = -((launch - i) as f64) / 30.0;
            anchors.push((
                i,
                [
                    strike[0] + velocity[0] * t,
                    strike[1] + velocity[1] * t,
                    strike[2] + velocity[2] * t - GRAVITY_HALF * t * t,
                ],
            ));
        }
    }
    anchors.push((launch, strike));
    let mut next = 0;
    for (i, sample) in estimates.iter_mut().enumerate().take(launch) {
        while anchors[next].0 < i {
            next += 1;
        }
        let (b, p) = anchors[next];
        let position = if next == 0 || b == i {
            p
        } else {
            let (a, q) = anchors[next - 1];
            let u = (i - a) as f64 / (b - a) as f64;
            std::array::from_fn(|k| q[k] + u * (p[k] - q[k]))
        };
        *sample = Some(SpatialBallSample {
            position,
            interpolated: true,
        });
    }
    let mut previous = strike;
    for sample in estimates[..launch].iter_mut().rev() {
        let Some(s) = sample else {
            continue;
        };
        let distance = spatial_distance(previous, s.position);
        if distance > 12.0 / 30.0 {
            let u = (12.0 / 30.0) / distance;
            s.position = std::array::from_fn(|k| previous[k] + u * (s.position[k] - previous[k]));
        }
        previous = s.position;
    }
}

fn motion_turn_frames(image: &[Option<[f64; 2]>]) -> Vec<usize> {
    let mut scores = Vec::new();
    for i in 6..image.len().saturating_sub(6) {
        let Some(p) = image[i] else { continue };
        let Some((a, x)) = (4..=6).rev().find_map(|d| image[i - d].map(|p| (d, p))) else {
            continue;
        };
        let Some((b, y)) = (4..=6).rev().find_map(|d| image[i + d].map(|p| (d, p))) else {
            continue;
        };
        let before = [(p[0] - x[0]) / a as f64, (p[1] - x[1]) / a as f64];
        let after = [(y[0] - p[0]) / b as f64, (y[1] - p[1]) / b as f64];
        let na = before[0].hypot(before[1]);
        let nb = after[0].hypot(after[1]);
        if na.min(nb) < 0.0015 {
            continue;
        }
        let cosine = (before[0] * after[0] + before[1] * after[1]) / (na * nb);
        if cosine < 0.35 {
            scores.push((i, (1.0 - cosine) * na.min(nb)));
        }
    }
    scores.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut turns = Vec::new();
    for (frame, _) in scores {
        if turns
            .iter()
            .all(|other: &usize| other.abs_diff(frame) >= 12)
        {
            turns.push(frame);
        }
    }
    turns.sort_unstable();
    turns
}

#[derive(Clone, Copy)]
struct ContactPath {
    cost: f64,
    previous: (usize, usize),
}

fn selected_contact_path(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    nodes: &[ContactFitNode],
    optional: &[bool],
    prior: &[Option<SpatialBallSample>],
) -> Vec<(usize, ContactFitPoint)> {
    let mut costs: Vec<Vec<ContactPath>> = vec![nodes[0]
        .points
        .iter()
        .map(|p| ContactPath {
            cost: p.cost,
            previous: (0, 0),
        })
        .collect()];
    for i in 1..nodes.len() {
        let b = &nodes[i];
        let mut next = vec![
            ContactPath {
                cost: f64::INFINITY,
                previous: (0, 0)
            };
            b.points.len()
        ];
        for h in (0..i).rev() {
            let a = &nodes[h];
            for (j, p) in b.points.iter().enumerate() {
                for (k, q) in a.points.iter().enumerate() {
                    let prefix = costs[h][k].cost;
                    if !prefix.is_finite() {
                        continue;
                    }
                    let Some((cost, supported)) =
                        contact_arc_score(court, image, q.position, p.position, a.frame, b.frame)
                    else {
                        continue;
                    };
                    if !supported && (optional[h] || optional[i]) {
                        continue;
                    }
                    let boundary_cost = if supported {
                        0.0
                    } else {
                        [(a.frame + 1, q.position), (b.frame - 1, p.position)]
                            .into_iter()
                            .filter(|(frame, position)| {
                                prior[*frame].is_some_and(|sample| {
                                    !spatial_link_supported(sample.position, *position)
                                })
                            })
                            .count() as f64
                            * 1000.0
                    };
                    let total = prefix
                        + cost
                        + p.cost
                        + boundary_cost
                        + if optional[i] { 8.0 } else { 0.0 };
                    if total < next[j].cost {
                        next[j] = ContactPath {
                            cost: total,
                            previous: (h, k),
                        };
                    }
                }
            }
            if !optional[h] {
                break;
            }
        }
        costs.push(next);
    }
    let Some((mut index, _)) = costs
        .last()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, p)| p.cost.is_finite())
        .min_by(|(_, a), (_, b)| a.cost.total_cmp(&b.cost))
    else {
        return Vec::new();
    };
    let mut i = nodes.len() - 1;
    let mut chosen = Vec::new();
    loop {
        chosen.push((nodes[i].frame, nodes[i].points[index]));
        if i == 0 {
            break;
        }
        (i, index) = costs[i][index].previous;
    }
    chosen.reverse();
    chosen
}

pub fn apply_spatial_contacts(
    court: &CourtTransform,
    image: &[Option<[f64; 2]>],
    contacts: &[SpatialContact],
    estimates: &mut [Option<SpatialBallSample>],
) -> SpatialContactFit {
    if contacts.is_empty() || image.len() != estimates.len() || court.spatial_projection().is_none()
    {
        return SpatialContactFit::default();
    }
    let mut nodes: Vec<_> = contacts
        .iter()
        .copied()
        .filter(|c| c.frame < image.len())
        .filter_map(|c| {
            let mut points = contact_candidates(court, c);
            if points.is_empty() {
                points = edge_fit_candidates(court, Some(c.image), estimates[c.frame]);
            }
            (!points.is_empty()).then_some(ContactFitNode {
                frame: c.frame,
                points,
            })
        })
        .collect();
    nodes.sort_by_key(|n| n.frame);
    nodes.dedup_by_key(|n| n.frame);
    if nodes.is_empty() || !nodes.iter().any(|n| n.points.iter().any(|p| p.matched)) {
        return SpatialContactFit::default();
    }
    let first = nodes[0].frame;
    let last = nodes[nodes.len() - 1].frame;
    let serve = contacts.iter().any(|c| {
        c.frame == first
            && matches!(
                c.constraint,
                SpatialContactConstraint::Serve { .. }
                    | SpatialContactConstraint::HiddenServe { .. }
            )
    });
    if !serve {
        if let Some(frame) = image[..first].iter().position(Option::is_some) {
            let points = edge_fit_candidates(court, image[frame], estimates[frame]);
            if !points.is_empty() {
                nodes.insert(0, ContactFitNode { frame, points });
            }
        }
    }
    if let Some(frame) = image[last + 1..]
        .iter()
        .rposition(Option::is_some)
        .map(|i| i + last + 1)
    {
        let points = edge_fit_candidates(court, image[frame], estimates[frame]);
        if !points.is_empty() {
            nodes.push(ContactFitNode { frame, points });
        }
    }
    let mut optional_frames = Vec::new();
    let last_node = nodes.last().unwrap().frame;
    for frame in motion_turn_frames(image) {
        if frame <= nodes[0].frame
            || frame >= last_node
            || nodes.iter().any(|n| n.frame.abs_diff(frame) < 8)
        {
            continue;
        }
        let points = edge_fit_candidates(court, image[frame], estimates[frame]);
        if !points.is_empty() {
            nodes.push(ContactFitNode { frame, points });
            optional_frames.push(frame);
        }
    }
    nodes.sort_by_key(|n| n.frame);
    let optional: Vec<_> = nodes
        .iter()
        .map(|n| optional_frames.contains(&n.frame))
        .collect();
    let chosen = selected_contact_path(court, image, &nodes, &optional, estimates);
    if chosen.is_empty() {
        return SpatialContactFit {
            matched_frames: Vec::new(),
            unsupported_segments: nodes.len().saturating_sub(1),
        };
    }
    let mut fit = SpatialContactFit::default();
    let mut supported: Vec<_> = chosen
        .windows(2)
        .map(|p| {
            contact_arc_score(
                court,
                image,
                p[0].1.position,
                p[1].1.position,
                p[0].0,
                p[1].0,
            )
            .is_some_and(|(_, supported)| supported)
        })
        .collect();
    for (i, p) in chosen.windows(3).enumerate() {
        if !optional_frames.contains(&p[1].0) {
            continue;
        }
        let dt_a = (p[1].0 - p[0].0) as f64 / 30.0;
        let dt_b = (p[2].0 - p[1].0) as f64 / 30.0;
        let mut incoming =
            std::array::from_fn(|k| (p[1].1.position[k] - p[0].1.position[k]) / dt_a);
        let mut outgoing =
            std::array::from_fn(|k| (p[2].1.position[k] - p[1].1.position[k]) / dt_b);
        incoming[2] -= GRAVITY_HALF * dt_a;
        outgoing[2] += GRAVITY_HALF * dt_b;
        if spatial_distance(incoming, outgoing) < 3.0 {
            supported[i] = false;
            supported[i + 1] = false;
        }
    }
    loop {
        let mut changed = false;
        for i in 0..supported.len() {
            if !supported[i] {
                continue;
            }
            let [(a, p), (b, q)] = [chosen[i], chosen[i + 1]];
            let left = if i > 0 && supported[i - 1] || i == 0 && serve {
                None
            } else if i > 1 && supported[i - 2] && chosen[i - 1].0 + 1 == a {
                Some(chosen[i - 1].1.position)
            } else {
                a.checked_sub(1)
                    .and_then(|frame| estimates[frame].map(|s| s.position))
            };
            let right = if i + 1 < supported.len() && supported[i + 1] {
                None
            } else if i + 2 < supported.len() && supported[i + 2] && chosen[i + 2].0 == b + 1 {
                Some(chosen[i + 2].1.position)
            } else {
                estimates.get(b + 1).and_then(|s| s.map(|s| s.position))
            };
            if left.is_some_and(|v| !spatial_link_supported(v, p.position))
                || right.is_some_and(|v| !spatial_link_supported(q.position, v))
            {
                supported[i] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (i, pair) in chosen.windows(2).enumerate() {
        if !supported[i] {
            fit.unsupported_segments += 1;
            continue;
        }
        let [(a, p), (b, q)] = [pair[0], pair[1]];
        let n = b - a;
        for (offset, sample) in estimates[a..=b].iter_mut().enumerate() {
            let position = ballistic_between(p.position, q.position, offset as i64, n as i64);
            *sample = Some(SpatialBallSample {
                position,
                interpolated: true,
            });
        }
        for (frame, point) in [(a, p), (b, q)] {
            if point.matched {
                fit.matched_frames.push(frame);
            }
        }
    }
    fit.matched_frames.sort_unstable();
    fit.matched_frames.dedup();
    if serve && fit.matched_frames.contains(&first) {
        reconstruct_serve_preparation(court, image, estimates, first);
    }
    fit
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
        let contacts = [
            SpatialContact {
                frame: 0,
                image: project(a),
                constraint: SpatialContactConstraint::Player {
                    floor: [a[0], a[1]],
                    landmark: None,
                },
            },
            SpatialContact {
                frame: 90,
                image: project(c),
                constraint: SpatialContactConstraint::Player {
                    floor: [c[0], c[1]],
                    landmark: None,
                },
            },
        ];
        let mut estimates: Vec<_> = (0..=90)
            .map(|i| {
                Some(SpatialBallSample {
                    position: expected(i),
                    interpolated: false,
                })
            })
            .collect();
        let fit = apply_spatial_contacts(&court, &image, &contacts, &mut estimates);
        assert_eq!(fit.unsupported_segments, 0);
        assert_eq!(fit.matched_frames, vec![0, 90]);
        for (i, sample) in estimates.iter().enumerate() {
            assert!(
                spatial_distance(sample.unwrap().position, expected(i)) < 0.35,
                "frame {i}: {sample:?}"
            );
        }
        let mut without_prior = vec![None; image.len()];
        let fit = apply_spatial_contacts(&court, &image, &contacts, &mut without_prior);
        assert_eq!(fit.unsupported_segments, 0);
        assert_eq!(fit.matched_frames, vec![0, 90]);
        for (i, sample) in without_prior.iter().enumerate() {
            assert!(
                spatial_distance(sample.unwrap().position, expected(i)) < 0.6,
                "frame {i}: {sample:?}"
            );
        }
    }

    #[test]
    fn spatial_unsupported_tail_does_not_break_the_previous_flight() {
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
        let mut estimates: Vec<_> = image
            .iter()
            .map(|p| {
                Some(SpatialBallSample {
                    position: spatial_image_at_height(&court, p.unwrap(), 4.5).unwrap(),
                    interpolated: false,
                })
            })
            .collect();
        let end = estimates[30];
        estimates.extend(std::iter::repeat_n(end, 30));
        image.extend(std::iter::repeat_n(None, 29));
        image.push(Some(project(end.unwrap().position)));
        let original = estimates.clone();
        let contacts = [
            SpatialContact {
                frame: 0,
                image: project(a),
                constraint: SpatialContactConstraint::Player {
                    floor: [a[0], a[1]],
                    landmark: None,
                },
            },
            SpatialContact {
                frame: 30,
                image: project(b),
                constraint: SpatialContactConstraint::Player {
                    floor: [b[0], b[1]],
                    landmark: None,
                },
            },
        ];
        let fit = apply_spatial_contacts(&court, &image, &contacts, &mut estimates);
        assert!(fit.unsupported_segments > 0);
        assert!(estimates
            .windows(2)
            .all(|p| spatial_link_supported(p[0].unwrap().position, p[1].unwrap().position)));
        for i in 31..estimates.len() {
            assert_eq!(
                estimates[i].unwrap().position,
                original[i].unwrap().position
            );
        }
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
    fn spatial_serve_preparation_keeps_a_supported_toss_continuous_into_the_strike() {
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
        let release = 12;
        let launch = 36;
        let hold = [9.3, -1.0, 1.3];
        let strike = [9.3, -1.0, 2.1];
        let expected = |i: usize| {
            if i < release {
                hold
            } else {
                ballistic_between(
                    hold,
                    strike,
                    (i - release) as i64,
                    (launch - release) as i64,
                )
            }
        };
        let image: Vec<_> = (0..=launch)
            .map(|i| (i >= 4 && !(23..26).contains(&i)).then(|| project(expected(i))))
            .collect();
        let mut estimates = vec![None; image.len()];
        estimates[launch] = Some(SpatialBallSample {
            position: strike,
            interpolated: true,
        });
        reconstruct_serve_preparation(&court, &image, &mut estimates, launch);
        assert!(estimates.iter().all(Option::is_some));
        assert_eq!(estimates[launch].unwrap().position, strike);
        for (i, sample) in estimates.iter().enumerate() {
            assert!(
                spatial_distance(sample.unwrap().position, expected(i)) < 0.38,
                "frame {i}: {:?}",
                sample
            );
        }
        let samples: Vec<_> = image
            .iter()
            .map(|p| p.and_then(|p| serve_preparation_ray(&court, p, strike)))
            .collect();
        assert!(supported_serve_toss(&samples, strike).is_some());
        assert!(estimates
            .windows(2)
            .all(|p| spatial_link_supported(p[0].unwrap().position, p[1].unwrap().position)));
    }

    #[test]
    fn spatial_hidden_server_uses_service_zone_not_later_in_court_position() {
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
        for side in [-1.0, 1.0] {
            let strike = [side * 10.0, -3.0, 1.1];
            let receive = [-side * 6.0, -1.0, 1.5];
            let image: Vec<_> = (0..=60)
                .map(|i| Some(project(ballistic_between(strike, receive, i, 60))))
                .collect();
            let contacts = [
                SpatialContact {
                    frame: 0,
                    image: project(strike),
                    constraint: SpatialContactConstraint::HiddenServe {
                        next_floor: [side * 5.0, -2.0],
                        frames_to_observation: 60,
                    },
                },
                SpatialContact {
                    frame: 60,
                    image: project(receive),
                    constraint: SpatialContactConstraint::Player {
                        floor: [receive[0], receive[1]],
                        landmark: None,
                    },
                },
            ];
            let mut estimates = vec![
                Some(SpatialBallSample {
                    position: [side * 5., -2., 2.],
                    interpolated: true
                });
                61
            ];
            let fit = apply_spatial_contacts(&court, &image, &contacts, &mut estimates);
            let p = estimates[0].unwrap().position;
            assert!(p[0] * side >= 9.0 && p[1] < -2.0, "wrong origin: {p:?}");
            assert!(spatial_distance(p, strike) < 0.6, "wrong depth: {p:?}");
            assert_eq!(fit.matched_frames, vec![0, 60]);
            assert_eq!(fit.unsupported_segments, 0);
        }
    }

    #[test]
    fn spatial_serve_preparation_does_not_invent_a_free_flight_before_the_strike() {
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
        let launch = 36;
        let receive = 81;
        let strike = [9.3, -1.0, 2.0];
        let target = [-6.0, 1.0, 1.5];
        let image: Vec<_> = (0..=receive)
            .map(|i| {
                if i < 6 || (14..18).contains(&i) {
                    None
                } else if i <= launch {
                    Some(project(strike))
                } else {
                    Some(project(ballistic_between(
                        strike,
                        target,
                        (i - launch) as i64,
                        (receive - launch) as i64,
                    )))
                }
            })
            .collect();
        let contacts = [
            SpatialContact {
                frame: launch,
                image: project(strike),
                constraint: SpatialContactConstraint::Serve {
                    floor: [strike[0], strike[1]],
                    landmark: None,
                },
            },
            SpatialContact {
                frame: receive,
                image: project(target),
                constraint: SpatialContactConstraint::Player {
                    floor: [target[0], target[1]],
                    landmark: None,
                },
            },
        ];
        let mut estimates = vec![
            Some(SpatialBallSample {
                position: [13.0, -2.0, 3.8],
                interpolated: true,
            });
            image.len()
        ];
        let fit = apply_spatial_contacts(&court, &image, &contacts, &mut estimates);
        assert_eq!(fit.matched_frames, vec![launch, receive]);
        let strike_est = estimates[launch].unwrap().position;
        for (i, sample) in estimates[..launch].iter().enumerate() {
            assert!(
                spatial_distance(sample.unwrap().position, strike_est) < 0.20,
                "invented preparation movement at {i}: {:?}",
                sample
            );
        }
        for i in launch + 1..receive {
            let a = estimates[i - 1].unwrap().position;
            let b = estimates[i].unwrap().position;
            let c = estimates[i + 1].unwrap().position;
            assert!(
                spatial_distance(
                    std::array::from_fn(|k| a[k] + c[k] - 2.0 * b[k]),
                    [0.0, 0.0, -9.81 / 900.0]
                ) < 1e-8
            );
        }
    }

    #[test]
    fn spatial_contacts_constrain_shared_ballistic_arcs_to_player_positions() {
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
        let anchors = [[-3.0, 0.0, 1.5], [1.0, 1.0, 1.8], [-1.0, 0.0, 2.0]];
        let expected = |i: usize| {
            if i <= 30 {
                ballistic_between(anchors[0], anchors[1], i as i64, 30)
            } else {
                ballistic_between(anchors[1], anchors[2], i as i64 - 30, 30)
            }
        };
        let image: Vec<_> = (0..61)
            .map(|i| (i != 21 && i != 22).then(|| project(expected(i))))
            .collect();
        let contacts: Vec<_> = anchors
            .iter()
            .enumerate()
            .map(|(i, &p)| SpatialContact {
                frame: i * 30,
                image: project(p),
                constraint: SpatialContactConstraint::Player {
                    floor: [p[0], p[1]],
                    landmark: Some(project(p)),
                },
            })
            .collect();
        let mut estimates = vec![
            Some(SpatialBallSample {
                position: [8.0, 0.0, 3.0],
                interpolated: true
            });
            61
        ];
        let fit = apply_spatial_contacts(&court, &image, &contacts, &mut estimates);
        assert_eq!(fit.matched_frames, vec![0, 30, 60]);
        assert_eq!(fit.unsupported_segments, 0);
        for (i, sample) in estimates.iter().enumerate() {
            assert!(
                spatial_distance(sample.unwrap().position, expected(i)) < 0.25,
                "frame {i}: {:?}",
                sample
            );
        }
        for i in 1..60 {
            if i == 30 {
                continue;
            }
            let a = estimates[i - 1].unwrap().position;
            let b = estimates[i].unwrap().position;
            let c = estimates[i + 1].unwrap().position;
            assert!(
                spatial_distance(
                    std::array::from_fn(|k| a[k] + c[k] - 2.0 * b[k]),
                    [0.0, 0.0, -9.81 / 900.0]
                ) < 1e-8
            );
        }
        assert!(estimates
            .windows(2)
            .all(|p| spatial_link_supported(p[0].unwrap().position, p[1].unwrap().position)));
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
