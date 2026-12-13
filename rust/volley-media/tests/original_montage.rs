//! Actual offline FFmpeg compatibility tests for BOTH source adapters:
//! native CPU preview uses offset=0; legacy CPU preview may use an
//! analysis-relative non-zero offset. All pixels come from original files.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use volley_media::{
    montage::{
        can_stream_copy, compose_args, compose_args_for_layout, compose_follow_args,
        concat_playlist, native_clip_format, output_profile, output_profile_for_layout,
        soundtrack_args, verify_mp4_quality, verify_original_segment, CameraPoint, OriginalClip,
        VideoLayout,
    },
    probe,
};

fn ffmpeg_ready() -> bool {
    ["ffmpeg", "ffprobe"].iter().all(|bin| {
        Command::new(bin)
            .arg("-version")
            .output()
            .is_ok_and(|result| result.status.success())
    })
}
fn command(bin: &str, args: &[String]) -> Output {
    let result = Command::new(bin).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{bin} failed: {}\n{}",
        args.join(" "),
        String::from_utf8_lossy(&result.stderr)
    );
    result
}
fn source(root: &Path, file: &str, width: u32, height: u32, fps: u32) -> PathBuf {
    let output = root.join(file);
    command(
        "ffmpeg",
        &[
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ]
        .into_iter()
        .map(String::from)
        .chain([format!(
            "testsrc2=size={width}x{height}:rate={fps}:duration=2"
        )])
        .chain(
            [
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "10",
                "-pix_fmt",
                "yuv420p",
                "-an",
            ]
            .into_iter()
            .map(String::from),
        )
        .chain([output.to_string_lossy().into_owned()])
        .collect::<Vec<_>>(),
    );
    output
}
fn extract(clip: &OriginalClip, target: &Path) -> (u32, u32, String, f64) {
    command("ffmpeg", &clip.extract_args(target, false));
    let format = native_clip_format(target).unwrap();
    verify_original_segment(clip, &format).unwrap();
    format
}
fn temp_root() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let ticks = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "volley-montage-75-{}-{ticks}-{sequence}",
        std::process::id()
    ));
    fs::create_dir(&root).unwrap();
    root
}

#[test]
fn encoder_profile_never_downscales_mixed_portrait_and_landscape() {
    let formats = [
        (3840, 2160, "h264".into(), 30.0),
        (2160, 3840, "h264".into(), 25.0),
    ];
    let (width, height, fps) = output_profile(&formats).unwrap();
    assert_eq!((width, height, fps), (3840, 3840, 30.0));
    let args = compose_args(
        &[PathBuf::from("a.mp4"), PathBuf::from("b.mp4")],
        &formats,
        Path::new("joined.mp4"),
        None,
        false,
    )
    .unwrap();
    let filter = args
        .iter()
        .skip_while(|x| x.as_str() != "-filter_complex")
        .nth(1)
        .unwrap();
    assert!(filter.contains("pad=3840:3840"));
    assert!(!filter.contains("scale="));
    assert!(!can_stream_copy(&formats));
    assert!(output_profile(&[(8192, 8192, "h264".into(), 30.0)]).is_err());
    assert!(output_profile(&[(640, 360, "h264".into(), f64::INFINITY)]).is_err());
    assert!(output_profile(&[]).is_err());
}

#[test]
fn original_source_clips_and_mixed_orientation_export_preserve_dimensions_and_quality() {
    assert!(ffmpeg_ready(), "FFmpeg fixture requires codec tools");
    let root = temp_root();
    let original_native = source(&root, "original_native.mp4", 640, 360, 30);
    let original_legacy = source(&root, "original_legacy.mp4", 360, 640, 25);

    // Native CPU boundaries are zero-offset 30fps analysis frames.
    let native = OriginalClip::from_analysis(&original_native, 0, 29, 0.0).unwrap();
    // Legacy CPU boundaries can carry an offset into the original recording.
    let legacy = OriginalClip::from_analysis(&original_legacy, 0, 29, 0.4).unwrap();
    assert_eq!((native.native_width, native.native_height), (640, 360));
    assert_eq!((legacy.native_width, legacy.native_height), (360, 640));
    assert_eq!(native.receipt().start_sec, 0.0);
    assert_eq!(legacy.receipt().start_sec, 0.4);
    assert_eq!(native.receipt().frames, 30);
    assert_eq!(legacy.receipt().frames, 25);
    assert!(native.receipt().original_resolution);
    assert_eq!(
        (
            native.receipt().native_width,
            native.receipt().native_height
        ),
        (640, 360)
    );
    assert!(OriginalClip::from_analysis(&original_native, 55, 100, 0.0).is_err());

    let first = root.join("native_segment.mp4");
    let second = root.join("legacy_segment.mp4");
    let first_fmt = extract(&native, &first);
    let second_fmt = extract(&legacy, &second);
    assert!(!can_stream_copy(&[first_fmt.clone(), second_fmt.clone()]));
    let formats = vec![first_fmt, second_fmt];
    let profile = output_profile(&formats).unwrap();
    assert_eq!(profile, (640, 640, 30.0));

    let assembled = root.join("joined.mp4");
    let args = compose_args(
        &[first.clone(), second.clone()],
        &formats,
        &assembled,
        None,
        false,
    )
    .unwrap();
    command("ffmpeg", &args);
    let (w, h, codec, fps) = native_clip_format(&assembled).unwrap();
    assert_eq!((w, h), (640, 640));
    assert_eq!(codec, "h264");
    assert!((fps - 30.0).abs() < 0.05);
    let duration = probe(&assembled).unwrap().duration_sec;
    assert!(
        (duration - 2.0).abs() < 0.15,
        "Output truncated: duration={duration}"
    );

    // Original-to-extracted quality using the native source's actual pixels.
    // PSNR catches accidental proxy/720p source usage or a poor re-encode.
    let compared = command(
        "ffmpeg",
        &[
            "-nostdin",
            "-hide_banner",
            "-i",
            &original_native.to_string_lossy(),
            "-i",
            &first.to_string_lossy(),
            "-filter_complex",
            "[0:v:0][1:v:0]psnr",
            "-frames:v",
            "30",
            "-f",
            "null",
            "-",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>(),
    );
    let logs = String::from_utf8_lossy(&compared.stderr);
    let average = logs
        .rsplit("average:")
        .next()
        .and_then(|part| part.split_whitespace().next())
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    assert!(
        average > 30.0,
        "Native source quality degraded: PSNR={average:.2} dB"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn identical_native_fps_and_size_uses_lossless_stream_copy_for_concat_stage() {
    assert!(ffmpeg_ready(), "FFmpeg fixture requires codec tools");
    let root = temp_root();
    let original = source(&root, "same_source.mp4", 320, 240, 30);
    let a = OriginalClip::from_analysis(&original, 0, 29, 0.0).unwrap();
    let b = OriginalClip::from_analysis(&original, 30, 59, 0.0).unwrap();
    let first = root.join("a.mp4");
    let second = root.join("b.mp4");
    let formats = vec![extract(&a, &first), extract(&b, &second)];
    assert!(can_stream_copy(&formats));
    let playlist = root.join("parts.txt");
    fs::write(
        &playlist,
        concat_playlist(&[first.clone(), second.clone()]).unwrap(),
    )
    .unwrap();
    let joined = root.join("copy_joined.mp4");
    let args = compose_args(&[first, second], &formats, &joined, Some(&playlist), false).unwrap();
    assert!(args.windows(2).any(|v| v == ["-c:v", "copy"]));
    command("ffmpeg", &args);
    let info = probe(&joined).unwrap();
    assert_eq!((info.width, info.height), (320, 240));
    assert!((info.duration_sec - 2.0).abs() < 0.15);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn blurred_portrait_preserves_full_width_and_uses_video_instead_of_black_borders() {
    for layout in [VideoLayout::Vertical, VideoLayout::VerticalBlur] {
        assert_portrait_background(layout);
    }
}

fn assert_portrait_background(layout: VideoLayout) {
    assert!(ffmpeg_ready(), "FFmpeg fixture requires codec tools");
    let root = temp_root();
    let wide = root.join("wide.mp4");
    command(
        "ffmpeg",
        &[
            "-v", "error", "-y", "-f", "lavfi", "-i",
            "color=c=red:s=640x360:r=30:d=1[r];color=c=blue:s=640x360:r=30:d=1[b];[r][b]concat=n=2:v=1:a=0",
            "-c:v", "libx264", "-pix_fmt", "yuv420p",
            wide.to_str().unwrap(),
        ].map(str::to_owned),
    );
    let format = native_clip_format(&wide).unwrap();
    let profile = output_profile_for_layout(std::slice::from_ref(&format), layout).unwrap();
    let output = root.join("blur.mp4");
    let args = compose_args_for_layout(&[wide], &[format], &output, None, false, layout).unwrap();
    command("ffmpeg", &args);
    let quality = verify_mp4_quality(&output, profile, 2.0, false).unwrap();
    assert_eq!((quality.width, quality.height), (202, 360));
    let frame = command(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-i",
            output.to_str().unwrap(),
            "-vf",
            "fps=1",
            "-frames:v",
            "2",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "-",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>(),
    )
    .stdout;
    let stride = 202 * 3;
    assert_eq!(frame.len(), stride * 360 * 2);
    for (index, image) in frame.chunks_exact(stride * 360).enumerate() {
        for y in [20, 180, 340] {
            let pixel = &image[y * stride + 100 * 3..][..3];
            let channel = if index == 0 { 0 } else { 2 };
            assert!(pixel[channel] > 170, "{layout:?}: {pixel:?}");
            assert!(pixel[2 - channel] < 60, "{layout:?}: {pixel:?}");
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn vertical_rally_export_and_looped_music_preserve_original_full_frame_and_audio_sync() {
    assert!(ffmpeg_ready(), "FFmpeg fixture requires codec tools");
    let root = temp_root();
    let wide = source(&root, "original_wide.mp4", 640, 360, 30);
    let tall = source(&root, "original_tall.mp4", 360, 640, 25);
    let wide_clip = OriginalClip::from_analysis(&wide, 0, 29, 0.0).unwrap();
    let tall_clip = OriginalClip::from_analysis(&tall, 0, 29, 0.3).unwrap();
    let first = root.join("full_wide.mp4");
    let second = root.join("full_tall.mp4");
    let formats = vec![extract(&wide_clip, &first), extract(&tall_clip, &second)];
    let profile = output_profile_for_layout(&formats, VideoLayout::Vertical).unwrap();
    assert_eq!(
        profile,
        (360, 640, 30.0),
        "Native height determines 9:16 output"
    );
    let joined = root.join("portrait_9x16.mp4");
    let args = compose_args_for_layout(
        &[first.clone(), second.clone()],
        &formats,
        &joined,
        None,
        false,
        VideoLayout::Vertical,
    )
    .unwrap();
    let filter = args
        .iter()
        .skip_while(|s| s.as_str() != "-filter_complex")
        .nth(1)
        .unwrap();
    assert!(filter.contains("force_original_aspect_ratio=decrease"));
    assert!(
        filter.contains("[fg0]scale=360:640:force_original_aspect_ratio=decrease"),
        "Never crop the source volley-ball court"
    );
    assert!(filter.contains("[b0][f0]overlay="));
    assert!(!args.windows(2).any(|w| w == ["-c:v", "copy"]));
    command("ffmpeg", &args);
    let visual = verify_mp4_quality(&joined, profile, 2.0, false).unwrap();
    assert_eq!((visual.width, visual.height), (360, 640));
    assert_eq!(visual.video_frames, Some(60));
    assert!(!visual.has_audio);

    // Exercise actual soundtrack loop and fade using sub-second PCM source.
    let tone = root.join("music.wav");
    let mut tone_args = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        "sine=frequency=440:sample_rate=48000:duration=0.47".into(),
        "-c:a".into(),
        "pcm_s16le".into(),
    ];
    tone_args.push(tone.to_string_lossy().into_owned());
    command("ffmpeg", &tone_args);
    let with_sound = root.join("portrait_music.mp4");
    let args = soundtrack_args(&joined, &tone, &with_sound, 2.0, 40.0).unwrap();
    assert!(args.windows(2).any(|w| w == ["-c:v", "copy"]));
    command("ffmpeg", &args);
    let qc = verify_mp4_quality(&with_sound, profile, 2.0, true).unwrap();
    assert!(qc.has_audio);
    assert_eq!(qc.audio_codec.as_deref(), Some("aac"));
    assert_eq!(qc.video_frames, Some(60));
    assert!(
        qc.audio_duration_sec.unwrap() > 1.88,
        "Short soundtrack must loop"
    );
    assert!(
        qc.audio_video_skew_sec.unwrap() < 0.12,
        "AAC must align to H.264 video"
    );
    assert!((qc.video_duration_sec - 2.0).abs() < 0.07);

    // A completed MP4 must decode without FFmpeg errors, not just probe.
    command(
        "ffmpeg",
        &[
            "-nostdin",
            "-hide_banner",
            "-v",
            "error",
            "-xerror",
            "-i",
            &with_sound.to_string_lossy(),
            "-f",
            "null",
            "-",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>(),
    );
    assert!(verify_mp4_quality(&with_sound, (640, 360, 30.0), 2.0, true).is_err());
    assert!(verify_mp4_quality(&with_sound, profile, 2.0, false).is_err());
    assert!(verify_mp4_quality(&joined, profile, 2.0, true).is_err());
    assert!(verify_mp4_quality(&with_sound, profile, 7.0, true).is_err());
    assert!(soundtrack_args(&joined, &tone, &with_sound, 2.0, 101.0).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn portrait_native_source_needs_no_scaling_and_layout_is_explicit() {
    let formats = [(360, 640, "h264".into(), 30.0)];
    assert_eq!(
        output_profile_for_layout(&formats, VideoLayout::VerticalBlur).unwrap(),
        (360, 640, 30.0)
    );
    let blur = compose_args_for_layout(
        &[PathBuf::from("portrait.mp4")],
        &formats,
        Path::new("output.mp4"),
        Some(Path::new("same.concat")),
        false,
        VideoLayout::VerticalBlur,
    )
    .unwrap();
    assert!(blur.windows(2).any(|w| w == ["-c:v", "copy"]));
    let mixed = [
        (640, 360, "h264".into(), 30.0),
        (360, 640, "h264".into(), 30.0),
    ];
    let args = compose_args_for_layout(
        &[PathBuf::from("wide.mp4"), PathBuf::from("tall.mp4")],
        &mixed,
        Path::new("output.mp4"),
        None,
        false,
        VideoLayout::VerticalBlur,
    )
    .unwrap();
    let filter = args.windows(2).find(|w| w[0] == "-filter_complex").unwrap()[1].as_str();
    assert!(filter.contains("[fg0]scale=360:640:force_original_aspect_ratio=decrease"));
    assert!(filter.contains("[b0][f0]overlay="));
    assert!(!filter.contains("[bg1]"));
    assert!(filter.contains("[1:v:0]setpts=PTS-STARTPTS,fps=30.00000000,setsar=1,scale=360:640"));
    assert_eq!(
        output_profile_for_layout(&formats, VideoLayout::Original).unwrap(),
        (360, 640, 30.0)
    );
    assert_eq!(
        output_profile_for_layout(&formats, VideoLayout::Vertical).unwrap(),
        (360, 640, 30.0)
    );
    assert!(serde_json::from_str::<VideoLayout>(r#""diagonal""#).is_err());
    assert_eq!(
        serde_json::from_str::<VideoLayout>(r#""vertical""#).unwrap(),
        VideoLayout::Vertical
    );
    let args = compose_args_for_layout(
        &[PathBuf::from("portrait.mp4")],
        &formats,
        Path::new("output.mp4"),
        Some(Path::new("same.concat")),
        false,
        VideoLayout::Vertical,
    )
    .unwrap();
    assert!(args.windows(2).any(|w| w == ["-c:v", "copy"]));
}

#[test]
fn follow_camera_keeps_chroma_subsampling_aligned_for_both_encoders() {
    let formats = [(640, 360, "h264".to_owned(), 30.0)];
    let points = [vec![
        CameraPoint {
            time_sec: 0.0,
            x: 0.501,
            y: 0.5,
        },
        CameraPoint {
            time_sec: 0.5,
            x: 0.503,
            y: 0.5,
        },
    ]];
    for hardware in [false, true] {
        let args = compose_follow_args(
            &[PathBuf::from("input.mp4")],
            &formats,
            &points,
            1.0,
            Path::new("portrait.mp4"),
            hardware,
        )
        .unwrap();
        let filter = args
            .windows(2)
            .find(|pair| pair[0] == "-filter_complex")
            .unwrap()[1]
            .as_str();
        assert!(filter.contains("crop=202:360:"));
        assert!(filter.contains("format=yuv420p"));
        assert!(filter.contains(":exact=0"));
    }
}

#[test]
fn verified_moving_ball_camera_crops_landscape_to_portrait() {
    assert!(ffmpeg_ready(), "FFmpeg fixture requires codec tools");
    let root = temp_root();
    let original = source(&root, "follow-original.mp4", 640, 360, 30);
    let clip = OriginalClip::from_analysis(&original, 0, 44, 0.0).unwrap();
    let segment = root.join("follow-segment.mp4");
    let fmt = extract(&clip, &segment);
    let track = vec![
        CameraPoint {
            time_sec: 0.0,
            x: 0.22,
            y: 0.43,
        },
        CameraPoint {
            time_sec: 0.45,
            x: 0.38,
            y: 0.41,
        },
        CameraPoint {
            time_sec: 1.0,
            x: 0.65,
            y: 0.50,
        },
        CameraPoint {
            time_sec: 1.4,
            x: 0.72,
            y: 0.58,
        },
    ];
    let output = root.join("follow-9x16.mp4");
    let args = compose_follow_args(
        &[segment],
        std::slice::from_ref(&fmt),
        &[track],
        1.5,
        &output,
        false,
    )
    .unwrap();
    command("ffmpeg", &args);
    let dims = probe(&output).unwrap();
    assert_eq!((dims.width, dims.height), (202, 360));
    assert!((dims.duration_sec - 1.5).abs() < 0.2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn camera_filter_rejects_untrusted_or_out_of_order_ball_points() {
    let format = vec![(640, 360, "h264".into(), 30.0)];
    let paths = vec![PathBuf::from("original.mp4")];
    let output = PathBuf::from("portrait.mp4");
    let invalid = vec![vec![
        CameraPoint {
            time_sec: 0.5,
            x: 0.3,
            y: 0.5,
        },
        CameraPoint {
            time_sec: 0.3,
            x: 0.7,
            y: 0.5,
        },
    ]];
    assert!(compose_follow_args(&paths, &format, &invalid, 1.5, &output, false).is_err());
    let out_of_bounds = vec![vec![CameraPoint {
        time_sec: 0.0,
        x: 1.5,
        y: 0.5,
    }]];
    assert!(compose_follow_args(&paths, &format, &out_of_bounds, 1.5, &output, false).is_err());
    assert!(compose_follow_args(&paths, &format, &out_of_bounds, 3.0, &output, false).is_err());
}

#[test]
#[ignore = "requires NVIDIA NVENC"]
fn gpu_export_preserves_dimensions_fps_and_originals() {
    let root = temp_root();
    let original = source(&root, "gpu-source.mp4", 640, 360, 30);
    let original_bytes = fs::read(&original).unwrap();
    let clip = OriginalClip::from_analysis(&original, 0, 11, 0.0).unwrap();
    let target = root.join("clip.mp4");
    command("ffmpeg", &clip.extract_args(&target, true));
    let format = native_clip_format(&target).unwrap();
    verify_original_segment(&clip, &format).unwrap();
    let vertical = root.join("vertical.mp4");
    command(
        "ffmpeg",
        &compose_args_for_layout(
            std::slice::from_ref(&target),
            std::slice::from_ref(&format),
            &vertical,
            None,
            true,
            VideoLayout::Vertical,
        )
        .unwrap(),
    );
    let profile = output_profile_for_layout(&[format], VideoLayout::Vertical).unwrap();
    verify_mp4_quality(&vertical, profile, 0.4, false).unwrap();
    assert_eq!(fs::read(&original).unwrap(), original_bytes);
    fs::remove_dir_all(root).unwrap();
}
