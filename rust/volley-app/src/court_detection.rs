//! Single source-video frame; pure Rust CPU geometry detection.
//! Detection is advisory: a user confirms/adjusts it in the editor.
use crate::{
    storage::{self, ApiResult},
    AppState,
};
use axum::{extract::State, http::HeaderMap, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{process::Stdio, sync::Arc, time::Duration};
use volley_core::court_detection::detect_frame;
use volley_core::court_geometry::CourtTransform;

fn zone_response(corners: [[f64; 2]; 4], net: Option<[[f64; 2]; 2]>) -> Value {
    CourtTransform::new(corners)
        .and_then(|t| t.with_net(net))
        .ok()
        .and_then(|t| t.zones())
        .map_or(Value::Null, |zones| json!(zones))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DetectionRequest {
    project_id: String,
    video: String,
    #[serde(default)]
    start_sec: f64,
}

fn frame_output_args() -> [&'static str; 10] {
    [
        "-frames:v",
        "1",
        "-vf",
        "scale=1280:1280:force_original_aspect_ratio=decrease:force_divisible_by=2,format=rgb24",
        "-f",
        "image2pipe",
        "-vcodec",
        "ppm",
        "-pix_fmt",
        "rgb24",
    ]
}

fn decode_ppm(bytes: &[u8]) -> Option<(&[u8], usize, usize)> {
    let mut parts = bytes.splitn(4, |&b| b == b'\n');
    if parts.next()? != b"P6" {
        return None;
    }
    let mut dims = std::str::from_utf8(parts.next()?)
        .ok()?
        .split_ascii_whitespace();
    let w: usize = dims.next()?.parse().ok()?;
    let h: usize = dims.next()?.parse().ok()?;
    if dims.next().is_some()
        || !(1..=1280).contains(&w)
        || !(1..=1280).contains(&h)
        || parts.next()? != b"255"
    {
        return None;
    }
    let pixels = parts.next()?;
    (pixels.len() == w * h * 3).then_some((pixels, w, h))
}

fn signature_pixels(rgb: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut resized = Vec::with_capacity(640 * 360 * 3);
    for y in 0..360 {
        for x in 0..640 {
            let i = (y * height / 360 * width + x * width / 640) * 3;
            resized.extend_from_slice(&rgb[i..i + 3]);
        }
    }
    resized
}

pub(crate) async fn detect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DetectionRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !req.start_sec.is_finite() || !(0.0..=172800.0).contains(&req.start_sec) {
        return Err(storage::bad_request("Invalid calibration sample time"));
    }
    let source = crate::video_edits::calibration_source(&state, &req.project_id, &req.video)?;
    let dimensions = volley_media::probe(&source).map_err(storage::bad_request)?;
    let aspect_ratio = dimensions.width as f64 / dimensions.height as f64;
    let mut command = tokio::process::Command::new("ffmpeg");
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-threads",
            "2",
        ])
        .args(["-ss", &format!("{:.6}", req.start_sec)])
        .arg("-i")
        .arg(source)
        .args(frame_output_args())
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(
        Duration::from_secs(35),
        volley_media::ffmpeg_gpu::preferred_video_output(&mut command),
    )
    .await
    .map_err(|_| storage::bad_request("Court frame extraction timed out"))?
    .map_err(|e| storage::bad_request(format!("FFmpeg unavailable: {e}")))?;
    if !output.status.success() {
        return Err(storage::bad_request("Unable to decode calibration frame"));
    }
    let Some((pixels, width, height)) = decode_ppm(&output.stdout) else {
        return Err(storage::bad_request(
            "Invalid decoded court frame dimensions",
        ));
    };
    let result = detect_frame(pixels, width, height);
    if result.is_none() {
        if let Some(mut learned) = crate::training_samples::match_court(
            &state,
            &signature_pixels(pixels, width, height),
            aspect_ratio,
        ) {
            if let Ok(corners) = serde_json::from_value::<[[f64; 2]; 4]>(learned["court"].clone()) {
                let net = serde_json::from_value::<Option<[[f64; 2]; 2]>>(learned["net"].clone())
                    .unwrap_or(None);
                learned["zones"] = zone_response(corners, net);
            }
            learned["sampled_frames"] = json!(1);
            learned["supporting_frames"] = json!(0);
            learned["sample_time_sec"] = json!(req.start_sec);
            learned["review_required"] = json!(true);
            learned["message"]=json!("Найден похожий ранее размеченный ракурс. Проверьте углы и сетку перед сохранением.");
            return Ok(Json(learned));
        }
    }
    Ok(Json(match result {
        Some(c) => json!({"detected":true,"court":c.court,"net":c.net,
            "zones":zone_response(c.court,c.net),"confidence":c.confidence,
            "sampled_frames":1,"supporting_frames":1,"sample_time_sec":req.start_sec,
            "weak_consensus":false,"temporal_composite":false,"inferred":c.inferred,"review_required":true}),
        None => json!({"detected":false,"court":[],"net":null,"zones":null,
            "sampled_frames":1,"supporting_frames":0,"sample_time_sec":req.start_sec,
            "message":"Не удалось уверенно выделить границы площадки на выбранном кадре. Выберите более четкий момент видео или отметьте углы вручную"}),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_are_derived_without_fabricating_unobserved_net() {
        let corners = [[0.1, 0.8], [0.35, 0.2], [0.7, 0.2], [0.95, 0.8]];
        let without = zone_response(corners, None);
        assert!(without["near_half"].is_array());
        assert!(without["far_half"].is_array());
        assert!(without.get("net_surface").is_none());
        let with = zone_response(corners, Some([[0.2, 0.4], [0.8, 0.4]]));
        assert!(with["net_surface"].is_array());
    }

    #[test]
    fn single_frame_preserves_portrait_dimensions_and_rejects_multiple_frames() {
        let args = frame_output_args();
        assert_eq!(args[0..2], ["-frames:v", "1"]);
        assert!(args[3].contains("force_original_aspect_ratio=decrease"));
        let ppm = b"P6\n1 2\n255\n\x00\x0a\xff\x01\x02\x03";
        let (pixels, w, h) = decode_ppm(ppm).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(pixels, &ppm[11..]);
        assert!(decode_ppm(&[ppm.as_slice(), ppm.as_slice()].concat()).is_none());
    }
}
