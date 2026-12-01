use super::{Aggregate, PhotoSample, REID_PHOTOS_PER_TRACK};
use std::collections::BTreeSet;

pub(super) fn crop_box(
    norm: [f64; 4],
    video_width: u32,
    video_height: u32,
) -> Result<[u32; 4], String> {
    if video_width < 64
        || video_height < 64
        || video_width > 16384
        || video_height > 16384
        || !norm.iter().all(|v| v.is_finite())
        || norm[0] < 0.0
        || norm[1] < 0.0
        || norm[2] > 1.0
        || norm[3] > 1.0
        || norm[2] <= norm[0]
        || norm[3] <= norm[1]
    {
        return Err("Invalid native player bounding box".into());
    }
    let pad_x = (norm[2] - norm[0]) * 0.12;
    let pad_y = (norm[3] - norm[1]) * 0.12;
    let left = ((norm[0] - pad_x).max(0.0) * video_width as f64).floor() as u32;
    let top = ((norm[1] - pad_y).max(0.0) * video_height as f64).floor() as u32;
    let right = ((norm[2] + pad_x).min(1.0) * video_width as f64).ceil() as u32;
    let bottom = ((norm[3] + pad_y).min(1.0) * video_height as f64).ceil() as u32;
    let width = right.min(video_width).saturating_sub(left);
    let height = bottom.min(video_height).saturating_sub(top);
    if width < 12 || height < 12 {
        return Err("Player detection is too small for photo preview".into());
    }
    Ok([left, top, width, height])
}

pub(super) fn independent_photo_samples(track: &Aggregate) -> Vec<PhotoSample> {
    let mut candidates = track.photo_samples.clone();
    candidates.sort_by_key(|sample| sample.frame);
    candidates.dedup_by_key(|sample| sample.frame);
    let mut used = BTreeSet::from([track.best_frame]);
    let mut selected = Vec::with_capacity(REID_PHOTOS_PER_TRACK - 1);
    while selected.len() < REID_PHOTOS_PER_TRACK - 1 {
        let Some(sample) = candidates
            .iter()
            .filter(|sample| {
                sample.frame >= track.first
                    && sample.frame <= track.last
                    && !used.contains(&sample.frame)
            })
            .max_by_key(|sample| {
                used.iter()
                    .map(|frame| sample.frame.abs_diff(*frame))
                    .min()
                    .unwrap_or(0)
            })
        else {
            break;
        };
        selected.push(sample.clone());
        used.insert(sample.frame);
    }
    selected.sort_by_key(|sample| sample.frame);
    selected
}
