use crate::{
    ball_flight::{fit_projected_ballistic_flight, GRAVITY_HALF},
    ball_interpolation::StabilizedBallMotion,
};

pub const BALL_HOLD_VERSION: &str = "observed_airborne_ball_hold_v1";
const INCOMING_FRAMES: usize = 15;
pub const HOLD_FRAMES: usize = 12;

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

pub(super) fn first_hold(
    projection: &[[f64; 4]; 3],
    trajectory: &StabilizedBallMotion,
    start: u64,
    end: u64,
) -> Option<u64> {
    let start = usize::try_from(start).ok()?;
    let end = usize::try_from(end).ok()?;
    if end >= trajectory.points.len()
        || start > end
        || trajectory.interpolated.len() != trajectory.points.len()
    {
        return None;
    }
    let observed = |i: usize| {
        trajectory.points[i]
            .filter(|p| !trajectory.interpolated[i] && p.iter().all(|v| v.is_finite()))
    };
    let last = end.min(trajectory.points.len().saturating_sub(HOLD_FRAMES + 1));
    for catch in start.saturating_add(INCOMING_FRAMES)..=last {
        let (Some(center), Some(tail), Some(before), Some(previous)) = (
            observed(catch),
            observed(catch + HOLD_FRAMES),
            observed(catch - 5),
            observed(catch - 1),
        ) else {
            continue;
        };
        if center[1] < 0.06
            || distance(center, tail) > 0.025
            || distance(before, previous) < 0.024
            || distance(previous, center) > 0.025
        {
            continue;
        }
        let held = catch..=catch + HOLD_FRAMES;
        if held.clone().filter(|&i| observed(i).is_some()).count() < 11
            || held
                .clone()
                .any(|i| observed(i).is_some_and(|p| distance(p, center) > 0.027))
            || (catch..catch + HOLD_FRAMES)
                .any(|i| observed(i).is_none() && observed(i + 1).is_none())
        {
            continue;
        }
        let mut previous_held = (catch, center);
        if held
            .filter_map(|i| observed(i).map(|p| (i, p)))
            .skip(1)
            .any(|(i, point)| {
                let speed = distance(previous_held.1, point) / (i - previous_held.0) as f64;
                previous_held = (i, point);
                speed > 0.005
            })
        {
            continue;
        }
        let first = catch - INCOMING_FRAMES;
        if observed(first).is_none()
            || (first..catch).filter(|&i| observed(i).is_some()).count() < 12
            || (first..catch - 2).any(|i| (i..i + 3).all(|j| observed(j).is_none()))
        {
            continue;
        }
        let Some([x, y, z, vx, vy, vz]) = fit_projected_ballistic_flight(
            projection,
            (first..catch).filter_map(|i| Some(((i - first) as f64 / 30.0, observed(i)?))),
        ) else {
            continue;
        };
        let t = INCOMING_FRAMES as f64 / 30.0;
        let height = |t: f64| z + vz * t - GRAVITY_HALF * t * t;
        if !(0.45..=3.5).contains(&height(t))
            || !(0.0..=7.0).contains(&z)
            || (x + vx * t).abs() > 10.0
            || (y + vy * t).abs() > 5.5
            || vx.hypot(vy) > 25.0
            || vz.abs() > 20.0
        {
            continue;
        }
        let project = |t: f64| {
            let position = [x + vx * t, y + vy * t, height(t), 1.0];
            let p = projection.map(|row| row.iter().zip(position).map(|(a, b)| a * b).sum::<f64>());
            (p[2] > 0.0 && p.iter().all(|v| v.is_finite())).then_some([p[0] / p[2], p[1] / p[2]])
        };
        let (Some(expected), Some(future)) = (project(t), project(t + HOLD_FRAMES as f64 / 30.0))
        else {
            continue;
        };
        if distance(expected, center) > 0.014 || distance(future, tail) < 0.035 {
            continue;
        }
        if (first..catch).any(|i| {
            observed(i).is_some_and(|point| {
                project((i - first) as f64 / 30.0)
                    .is_none_or(|predicted| distance(predicted, point) > 0.009)
            })
        }) {
            continue;
        }
        return Some(catch as u64);
    }
    None
}
