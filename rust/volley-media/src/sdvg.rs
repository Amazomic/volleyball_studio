use crate::montage::encode_flags;
use std::{
    fs,
    path::{Path, PathBuf},
};

const ASSETS: [(&str, &[u8]); 5] = [
    ("sand.png", include_bytes!("../assets/sdvg/panel-sand.png")),
    ("dusk.png", include_bytes!("../assets/sdvg/panel-dusk.png")),
    ("clip.png", include_bytes!("../assets/sdvg/clip-mask.png")),
    (
        "shadow.png",
        include_bytes!("../assets/sdvg/clip-shadow.png"),
    ),
    (
        "attack.png",
        include_bytes!("../assets/sdvg/attack-card-mask.png"),
    ),
];

#[derive(Debug, Clone)]
pub struct AttackCard {
    pub source: PathBuf,
    pub start_sec: f64,
    pub duration_sec: f64,
    pub contact_offset_sec: f64,
    pub width: u32,
    pub height: u32,
    pub focus: Option<(f64, f64)>,
}

pub struct Edit {
    pub clip: PathBuf,
    pub clip_offset_sec: f64,
    pub song: Option<PathBuf>,
    pub volume: f64,
    pub date: String,
    pub duration_sec: f64,
    pub cards: Vec<AttackCard>,
}

pub const PROFILE: (u32, u32, f64) = (1080, 1920, 30.0);

const CARD_START_FRAME: u64 = 188;
const LAYOUTS: [(i32, i32, f64); 8] = [
    (435, 340, -6.5),
    (645, 290, 5.5),
    (595, 375, -3.8),
    (410, 280, 5.0),
    (540, 318, -7.2),
    (640, 363, 4.2),
    (455, 378, -4.8),
    (607, 270, 6.8),
];

fn intro_frames(seconds: f64) -> u64 {
    CARD_START_FRAME.min(((seconds - 4.65).max(0.0) * 30.0).floor() as u64)
}

fn intro_seconds(seconds: f64) -> f64 {
    intro_frames(seconds) as f64 / 30.0
}

pub fn card_count(seconds: f64) -> usize {
    (((seconds - intro_seconds(seconds) - 3.0) / 4.7).ceil() as usize).clamp(1, 80)
}

pub fn card_frames(edit: &Edit, index: usize) -> u64 {
    let end = (edit.duration_sec * 30.0).round() as u64;
    let available = end
        .saturating_sub(90 + intro_frames(edit.duration_sec))
        .max(1);
    let count = edit.cards.len() as u64;
    available * (index as u64 + 1) / count - available * index as u64 / count
}

fn subtitle_time(sec: f64) -> String {
    let cs = (sec.max(0.0) * 100.0).round() as u64;
    format!(
        "{}:{:02}:{:02}.{:02}",
        cs / 360000,
        cs / 6000 % 60,
        cs / 100 % 60,
        cs % 100
    )
}

pub fn write_assets(dir: &Path, edit: &Edit) -> Result<(), String> {
    for (name, bytes) in ASSETS {
        fs::write(dir.join(name), bytes).map_err(|e| e.to_string())?;
    }
    let intro = include_str!("../assets/sdvg/intro.ass");
    let (intro_header, events) = intro
        .split_once("Dialogue:")
        .ok_or("Missing intro events")?;
    let intro = format!("Dialogue:{events}")
        .replace("GAME_DATE", &edit.date)
        .replace(
            "0:00:06.15",
            &subtitle_time(intro_seconds(edit.duration_sec) - 0.11),
        );
    let start = edit.duration_sec - 3.0;
    let template = include_str!("../assets/sdvg/outro.ass");
    let (outro_header, outro) = template
        .split_once("Dialogue:")
        .ok_or("Missing outro events")?;
    let (styles, events_header) = intro_header
        .split_once("[Events]")
        .ok_or("Missing events header")?;
    let mut header = styles.to_owned();
    for line in outro_header
        .lines()
        .filter(|line| line.starts_with("Style: "))
    {
        header.push_str(&line.replacen("Style: ", "Style: Outro", 1));
        header.push('\n');
    }
    header.push_str("[Events]");
    header.push_str(events_header);
    let mut outro = format!("Dialogue:{outro}");
    for style in ["Head", "Place", "Accent"] {
        outro = outro.replace(&format!(",{style},"), &format!(",Outro{style},"));
    }
    for (placeholder, offset) in [
        ("T04.07", 0.07),
        ("T04.19", 0.19),
        ("T04.13", 0.13),
        ("T04.08", 0.08),
        ("T07.04", 3.04),
    ] {
        outro = outro.replace(placeholder, &subtitle_time(start + offset));
    }
    fs::write(dir.join("sdvg.ass"), format!("{header}{intro}\n{outro}")).map_err(|e| e.to_string())
}

fn args() -> Vec<String> {
    [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-filter_complex_threads",
        "4",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn crop(attack: &AttackCard) -> String {
    let w = attack.width;
    let h = attack.height;
    if w < 32 || h < 18 {
        return "null".into();
    }
    let Some((x, y)) = attack.focus.filter(|(x, y)| x.is_finite() && y.is_finite()) else {
        return "null".into();
    };
    let mut cw = (w / 2).max(32) & !1;
    let mut ch = (cw * 9 / 16).max(2) & !1;
    if ch > h {
        ch = h & !1;
        cw = (ch * 16 / 9) & !1;
    }
    let left = ((x - f64::from(cw) / 2.0)
        .round()
        .clamp(0.0, f64::from(w - cw)) as u32)
        & !1;
    let top = ((y + f64::from(ch) * 0.13 - f64::from(ch) / 2.0)
        .round()
        .clamp(0.0, f64::from(h - ch)) as u32)
        & !1;
    format!("crop={cw}:{ch}:{left}:{top}")
}

pub fn card_args(edit: &Edit, index: usize, dir: &Path, output: &Path) -> Vec<String> {
    let card = &edit.cards[index];
    let (x, y, degrees) = LAYOUTS[index % LAYOUTS.len()];
    let frames = card_frames(edit, index);
    let slot = frames as f64 / 30.0;
    let play = (slot - 0.36).min(card.duration_sec).clamp(0.10, 4.0);

    let seek = card.start_sec
        + (card.contact_offset_sec - play * 0.55)
            .max(0.0)
            .min(card.duration_sec - play);
    let angle = degrees.to_radians();
    let media_crop = crop(card);
    let filter = format!(
        "[0:v]fps=30,{media_crop},scale=704:396:force_original_aspect_ratio=increase:flags=lanczos,crop=704:396,setsar=1,format=yuv420p,trim=duration={play:.6},setpts=PTS-STARTPTS[video];\
         [1:v]format=rgba,alphaextract[mask];\
         [video][mask]alphamerge,pad=780:492:38:48:color=black@0,rotate={angle:.8}:fillcolor=none:ow=iw:oh=ih,\
         fade=t=in:st=0:d=0.30:alpha=1,fade=t=out:st={:.6}:d=0.32:alpha=1,format=yuva420p[layer];\
         color=c=black@0:s=1080x620:r=30:d={slot:.6},format=yuva420p[canvas];\
         [canvas][layer]overlay=x='{}+34*pow(max(0,1-t/0.43),2)':y='{}+24*pow(max(0,1-t/0.43),2)':eof_action=pass:format=yuv420:alpha=straight,format=yuva420p[out]",
        (play-0.32).max(0.0),x-390,y-246
    );
    let mut args = args();
    args.extend([
        "-ss".into(),
        format!("{seek:.6}"),
        "-i".into(),
        path(&card.source),
        "-i".into(),
        path(&dir.join("attack.png")),
        "-filter_complex".into(),
        filter,
        "-map".into(),
        "[out]".into(),
        "-an".into(),
        "-frames:v".into(),
        frames.to_string(),
        "-c:v".into(),
        "ffv1".into(),
        "-threads".into(),
        "3".into(),
        "-pix_fmt".into(),
        "yuva420p".into(),
        path(output),
    ]);
    args
}

fn filter_path(file: &Path) -> String {
    path(file)
        .replace('\\', "/")
        .replace(':', "\\:")
        .replace('\'', "'\\''")
}

pub fn finish_args(
    edit: &Edit,
    joined: &Path,
    cards: &Path,
    dir: &Path,
    output: &Path,
    hardware: bool,
) -> Vec<String> {
    let duration = edit.duration_sec;
    let end = duration - 3.0;
    let card_start = intro_frames(duration);
    let intro_end = intro_seconds(duration) - 0.1;
    let intro_fade = intro_end - 0.62;
    let fade_frame = (end * 30.0).round() as u64;
    let audio_index = if edit.song.is_some() { 7 } else { 1 };
    let subtitles = filter_path(&dir.join("sdvg.ass"));
    let filter = format!(
        "[0:v]fps=30,setsar=1,split=2[wide][play];\
         [wide]scale=136:242:force_original_aspect_ratio=increase,crop=136:242,gblur=sigma=14:steps=2,scale=1080:1920,setsar=1[blur];\
         [play]scale=1080:608:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos,setsar=1[game];\
         [blur][game]overlay=(W-w)/2:(H-h)/2:shortest=1[base];\
         [2:v]format=rgba,alphaextract[mask];\
         [1:v]fps=30,scale=884:498:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos,pad=884:498:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p[clip];\
         [clip][mask]alphamerge,scale=784:442,pad=888:578:52:68:color=black@0,rotate=angle='(-3.2+0.38*sin(2*PI*t/11)-2.5*pow(max(0,1-t/0.75),2))*PI/180':fillcolor=none:ow=iw:oh=ih,fade=t=in:st=0:d=0.58:alpha=1[inset];\
         [3:v]scale=888:578,format=rgba,fade=t=in:st=0:d=0.58:alpha=1[shadow];\
         [base][shadow]overlay=x=96:y='1307+36*pow(max(0,1-t/0.72),2)'[shaded];\
         [shaded][inset]overlay=x=96:y='1307+36*pow(max(0,1-t/0.72),2)'[lower];\
         [6:v]format=yuva420p,setpts=N/(30*TB)+{card_start}/(30*TB)[cards];\
         [lower][cards]overlay=x=0:y=0:eof_action=pass:enable='between(t,{:.6},{end:.6})'[highlights];\
         [4:v]scale=888:394,format=rgba,fade=t=in:st=0:d=0.46:alpha=1,fade=t=out:st={intro_fade:.6}:d=0.62:alpha=1[welcome];\
         [highlights][welcome]overlay=x=96:y='138+25*pow(max(0,1-t/0.55),2)':enable='lt(t,{intro_end:.6})'[intro];\
         [5:v]scale=888:394,format=rgba,fade=t=in:st={end:.6}:d=0.28:alpha=1[goodbye];\
         [intro][goodbye]overlay=x=96:y='138+22*pow(max(0,1-(t-{end:.6})/0.40),2)':enable='gte(t,{end:.6})',\
         ass=filename='{subtitles}',fade=t=out:s={fade_frame}:n=89[v];\
         [{audio_index}:a:0]asetpts=PTS-STARTPTS,atrim=duration={duration:.6},apad=whole_dur={duration:.6},volume={:.6},afade=t=out:st={end:.6}:d=3[a]",
        card_start as f64/30.0, edit.volume / 100.0
    );
    let mut args = args();
    args.extend([
        "-i".into(),
        path(joined),
        "-stream_loop".into(),
        "-1".into(),
        "-ss".into(),
        format!("{:.6}", edit.clip_offset_sec),
        "-i".into(),
        path(&edit.clip),
        "-i".into(),
        path(&dir.join("clip.png")),
    ]);
    for name in ["shadow.png", "sand.png", "dusk.png"] {
        args.extend([
            "-loop".into(),
            "1".into(),
            "-framerate".into(),
            "30".into(),
            "-i".into(),
            path(&dir.join(name)),
        ]);
    }
    args.extend([
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        path(cards),
    ]);
    if let Some(song) = &edit.song {
        args.extend(["-i".into(), path(song)]);
    }
    args.extend([
        "-filter_complex".into(),
        filter,
        "-map".into(),
        "[v]".into(),
        "-map".into(),
        "[a]".into(),
        "-t".into(),
        format!("{duration:.6}"),
    ]);
    args.extend(encode_flags(hardware));
    args.extend([
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "192k".into(),
        "-movflags".into(),
        "+faststart".into(),
        path(output),
    ]);
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::montage::{concat_playlist, verify_mp4_quality};
    use std::{
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn run(arguments: &[String]) {
        let output = Command::new("ffmpeg").args(arguments).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn pixel(file: &Path, time: f64, x: u32, y: u32) -> Vec<u8> {
        let out = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-ss",
                &time.to_string(),
                "-i",
                &path(file),
                "-vf",
                &format!("crop=2:2:{x}:{y}"),
                "-frames:v",
                "1",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout.len(), 12);
        out.stdout
    }

    #[test]
    fn composes_portrait_cards_and_fades_without_inference() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("volley-sdvg-{}-{stamp} т", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let generate = |color: &str| {
            let file = dir.join(format!("{color}.mp4"));
            let mut arguments: Vec<_> = ["-v", "error", "-f", "lavfi", "-i"]
                .into_iter()
                .map(str::to_owned)
                .collect();
            arguments.extend([
                format!("color=c={color}:s=320x180:r=30:d=12"),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                "sine=frequency=550:sample_rate=48000:duration=12".into(),
                "-c:v".into(),
                "libx264".into(),
                "-c:a".into(),
                "aac".into(),
                path(&file),
            ]);
            run(&arguments);
            file
        };
        let game = generate("red");
        let clip = generate("blue");
        let attack = generate("lime");
        let edit = Edit {
            clip,
            clip_offset_sec: 0.0,
            song: None,
            volume: 100.0,
            date: "21.12.26".into(),
            duration_sec: 12.0,
            cards: vec![AttackCard {
                source: attack,
                start_sec: 0.4,
                duration_sec: 3.9,
                contact_offset_sec: 1.53,
                width: 320,
                height: 180,
                focus: Some((150.0, 98.0)),
            }],
        };
        write_assets(&dir, &edit).unwrap();
        let card = dir.join("card.mkv");
        run(&card_args(&edit, 0, &dir, &card));
        let list = dir.join("cards.ffconcat");
        fs::write(&list, concat_playlist(&[card]).unwrap()).unwrap();
        let output = dir.join("edited.mp4");
        run(&finish_args(&edit, &game, &list, &dir, &output, false));
        verify_mp4_quality(&output, PROFILE, 12.0, true).unwrap();
        let upper = pixel(&output, 7.3, 435, 340);
        assert!(upper[1] > 200 && upper[0] < 50, "upper {upper:?}");
        let corner = pixel(&output, 7.3, 30, 30);
        assert!(
            corner[0] > 200 && corner[1] < 50,
            "transparent canvas {corner:?}"
        );
        let center = pixel(&output, 7.3, 540, 960);
        assert!(center[0] > 200 && center[1] < 20, "center {center:?}");
        let lower = pixel(&output, 7.3, 540, 1580);
        assert!(lower[2] > 200 && lower[0] < 20, "lower {lower:?}");
        assert!(pixel(&output, 11.966, 540, 960).into_iter().all(|v| v < 3));
        fs::remove_dir_all(dir).unwrap();
    }
}
