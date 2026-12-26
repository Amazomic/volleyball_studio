use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt::Write, fs, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Card {
    title: String,
    label: String,
    value: String,
    hint: String,
}
impl Card {
    fn new(title: &str, label: &str, value: impl ToString) -> Self {
        Self {
            title: title.into(),
            label: label.into(),
            value: value.to_string(),
            hint: String::new(),
        }
    }
}
pub type Deck = Vec<Vec<Card>>;

pub fn deck(data: &Value, date: &str) -> Deck {
    let count = |v: &Value| v.as_u64().unwrap_or(0);
    let decimal = |x: f64| format!("{x:.1}").replace('.', ",");
    let mut groups = vec![vec![Card::new("ПЛЯЖНЫЙ ВОЛЕЙБОЛ", "Отчётная игра", date)]];
    let all = "ВСЯ ИГРА";
    let mut summary = vec![
        Card::new(all, "Розыгрыши", count(&data["rally_candidates"])),
        Card::new(
            all,
            "Касания игроков",
            count(&data["report_assigned_touches"]),
        ),
    ];
    if let Some(sec) = data["total_rally_duration_sec"].as_f64() {
        let t = sec.round() as u64;
        summary.push(Card::new(
            all,
            "Время всех розыгрышей",
            format!("{}:{:02}", t / 60, t % 60),
        ));
    }
    for (field, title) in [
        ("max_rally_duration_sec", "Самый долгий розыгрыш"),
        ("mean_rally_duration_sec", "Среднее время розыгрыша"),
        ("max_rally_touches", "Максимум касаний за розыгрыш"),
        ("mean_rally_touches", "В среднем касаний за розыгрыш"),
    ] {
        if let Some(x) = data[field].as_f64() {
            let val = if field.ends_with("sec") {
                format!("{} с", decimal(x))
            } else if field.starts_with("mean") {
                decimal(x)
            } else {
                x.to_string()
            };
            summary.push(Card::new(all, title, val));
        }
    }
    groups.push(summary);
    for p in data["players"].as_array().into_iter().flatten() {
        let name = p["name"].as_str().unwrap_or("").trim().to_uppercase();
        if name.is_empty() {
            continue;
        }
        let player_stat = |label: &str, value: u64| Card::new(&name, label, format!("≈ {value}"));
        let mut g = vec![player_stat("Всего касаний", count(&p["report_touches"]))];
        let a = &p["estimated_actions"];
        let serves = count(&p["initial_serve_candidates"]);
        if serves > 0 {
            g.push(player_stat("Подачи", serves));
        }
        for (key, title) in [
            ("dig", "Приёмы снизу"),
            ("overhead_pass", "Верхние передачи"),
        ] {
            if count(&a[key]) > 0 {
                g.push(player_stat(title, count(&a[key])));
            }
        }
        match (count(&a["attack"]), count(&a["block"])) {
            (0, 0) => (),
            (x, 0) => g.push(player_stat("Атаки", x)),
            (0, x) => g.push(player_stat("Блоки", x)),
            (x, y) => g.push(Card::new(&name, "Атаки  /  Блоки", format!("≈ {x} / {y}"))),
        }
        let u = count(&p["unclassified_touches"]);
        if u > 0 {
            g.push(player_stat("Тип касания не определён", u));
        }
        if let Some(w) = p["won_rallies"].as_u64() {
            let mut card = player_stat("Победы в розыгрышах", w);
            card.hint = format!(
                "из них ≈ {} от касания игрока",
                count(&p["winning_touches"])
            );
            g.push(card);
        }
        if let Some(m) = p["distance_m"].as_f64() {
            g.push(Card::new(
                &name,
                "Дистанция на песке",
                format!("≈ {} м", m.round()),
            ));
        }
        groups.push(g);
    }
    groups.push(vec![Card::new(
        "СПАСИБО ВСЕМ ЗА ИГРУ!",
        "До встречи на песке!",
        "",
    )]);
    groups
}

fn capacity(seconds: f64) -> usize {
    (((seconds - 0.5) / 3.5 + 0.00001).floor() as usize).max(3)
}

fn fit(deck: &Deck, seconds: f64) -> std::borrow::Cow<'_, Deck> {
    let slots = capacity(seconds);
    if deck.len() <= slots || slots == 3 {
        return std::borrow::Cow::Borrowed(deck);
    }
    let mut groups = deck[..2].to_vec();
    let players = &deck[2..deck.len() - 1];
    let per = players.len().div_ceil(slots - 3).min(2);
    for chunk in players.chunks(per) {
        if let [a, b] = chunk {
            let short = |c: &Card| c.title.chars().take(17).collect::<String>();
            let mut card = Card::new(
                "КАСАНИЯ ИГРОКОВ",
                &format!("{}   ·   {}", short(&a[0]), a[0].value),
                "",
            );
            card.hint = format!("{}   ·   {}", short(&b[0]), b[0].value);
            groups.push(vec![card]);
        } else {
            groups.push(chunk[0].clone());
        }
    }
    groups.push(deck.last().unwrap().clone());
    std::borrow::Cow::Owned(groups)
}

fn schedule(deck: &Deck, seconds: f64) -> Vec<(usize, usize, usize)> {
    let slots = capacity(seconds);
    let mut used = vec![0; deck.len()];
    let last = deck.len() - 1;
    used[0] = 1;
    used[last] = 1;
    for _ in 2..slots {
        let Some(i) = (1..last)
            .filter(|&i| used[i] < deck[i].len())
            .min_by_key(|&i| used[i])
        else {
            break;
        };
        used[i] += 1;
    }
    used.iter()
        .enumerate()
        .flat_map(|(i, &n)| (0..n).map(move |j| (i, j, n)))
        .collect()
}

pub fn preview(deck: &Deck, seconds: f64) -> Vec<String> {
    let total: usize = deck.iter().map(Vec::len).sum();
    let deck = fit(deck, seconds);
    let plan = schedule(&deck, seconds);
    let mut lines = vec![format!("Отчётная игра · {}", deck[0][0].value)];
    if plan.len() < total {
        lines.push(format!(
            "Сокращённый отчёт: {} карточек вместо {}. Для полного нужно {} с видео.",
            plan.len() - 2,
            total - 2,
            (total as f64 * 3.5 + 0.5).ceil()
        ));
    }
    for (i, j, _) in plan {
        if i == 0 || i == deck.len() - 1 {
            continue;
        }
        let c = &deck[i][j];
        if c.value.is_empty() {
            lines.push(format!("{} · {} / {}", c.title, c.label, c.hint));
        } else {
            lines.push(format!("{} · {} — {}", c.title, c.label, c.value));
        }
    }
    lines
}

fn clock(t: i32) -> String {
    format!(
        "{}:{:02}:{:02}.{:02}",
        t / 360000,
        t / 6000 % 60,
        t / 100 % 60,
        t % 100
    )
}
struct Canvas {
    script: String,
    x: i32,
    y: i32,
}
impl Canvas {
    fn event(&mut self, layer: u8, start: i32, end: i32, style: &str, text: &str) {
        if start < end {
            writeln!(
                self.script,
                "Dialogue: {layer},{},{},Default,,0,0,0,,{{{style}}}{text}",
                clock(start),
                clock(end)
            )
            .unwrap();
        }
    }
    fn bar(
        &mut self,
        span: (i32, i32),
        index: usize,
        num: usize,
        color: &str,
        fraction: f64,
        dy: i32,
    ) {
        let w = (((1350 / num as i32) - 17) as f64 * fraction).round() as i32;
        if w < 1 {
            return;
        }
        let x = self.x + 367 + (1350 * index / num) as i32;
        let y = self.y + 337 + dy;
        self.event(
            2,
            span.0,
            span.1,
            &format!(
                r"\an7\pos({x},{y})\p1\c&H{color}&\clip({},{},{},{})",
                self.x,
                self.y,
                self.x + 1800,
                self.y + 410
            ),
            &format!("m 0 0 l {w} 0 {w} 12 0 12"),
        );
    }
    fn draw(
        &mut self,
        c: &Card,
        span: (i32, i32),
        idx: (usize, usize),
        shift: (i32, i32),
        special: bool,
        bars: bool,
    ) {
        let (dx, dy) = shift;
        let (j, n) = idx;
        let (left, top) = (self.x, self.y);
        let mut text = |x: i32, y: i32, size: i32, max: i32, color: &str, s: &str, fixed: bool| {
            let clean: String = s
                .chars()
                .filter(|ch| !ch.is_control() && !matches!(ch, '{' | '}' | '\\'))
                .take(36)
                .collect();
            if clean.is_empty() {
                return;
            }
            let width = clean
                .chars()
                .map(|ch| {
                    if ch == ' ' {
                        0.32
                    } else if ch.is_uppercase() {
                        0.83
                    } else {
                        0.62
                    }
                })
                .sum::<f64>();
            let size = size.min((max as f64 * 1.26 / width) as i32);
            let align = if x > 1500 { 6 } else { 4 };
            let px = left + x + if fixed { 0 } else { dx };
            let py = top + y + dy;
            self.event(
                1,
                span.0,
                span.1,
                &format!(
                    r"\an{align}\pos({px},{py})\fs{size}\c&H{color}&\clip({},{},{},{})",
                    left + 338,
                    top + 8,
                    left + 1745,
                    top + 402
                ),
                &clean,
            );
        };
        if special {
            text(365, 116, 72, 1320, "DAED69", &c.title, true);
            text(
                360,
                250,
                134,
                if c.value.is_empty() { 1350 } else { 790 },
                "F6FCFC",
                &c.label,
                false,
            );
            text(1720, 255, 109, 517, "65CFFF", &c.value, false);
            return;
        }
        if dx <= 0 {
            text(362, 95, 96, 1320, "DAED69", &c.title, true);
        }
        let limit = if c.value.is_empty() {
            1320
        } else if c.value.chars().count() > 5 {
            727
        } else {
            922
        };
        if c.hint.is_empty() {
            text(362, 235, 101, limit, "F6FCFC", &c.label, false);
        } else {
            text(362, 189, 76, limit, "F6FCFC", &c.label, false);
            text(362, 277, 68, limit, "E8D9B7", &c.hint, false);
        }
        text(1710, 226, 149, 1295 - limit, "65CFFF", &c.value, false);
        if bars {
            for k in 0..n {
                self.bar(
                    span,
                    k,
                    n,
                    if k < j {
                        "DAED69"
                    } else if k == j {
                        "65CFFF"
                    } else {
                        "614F37"
                    },
                    1.,
                    dy,
                );
            }
        }
    }
}

fn script(deck: &Deck, width: u32, height: u32, seconds: f64) -> (String, i32, i32, i32) {
    let scale = (width as f64 / 2160.).min(height as f64 / 2250.);
    let w = (width as f64 / scale).round() as i32;
    let h = (height as f64 / scale).round() as i32;
    let x = (w - 1800) / 2;
    let y = (h as f64 * 0.0536) as i32;
    let mut cv=Canvas{x,y,script:format!("[Script Info]\nScriptType: v4.00+\nPlayResX: {w}\nPlayResY: {h}\nWrapStyle: 2\nScaledBorderAndShadow: yes\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Segoe UI,90,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n")};
    let deck = fit(deck, seconds);
    let plan = schedule(&deck, seconds);
    let end = (seconds * 100.).round() as i32;
    let last = plan.len() - 1;
    let step = 350.min((end - 50) / plan.len() as i32);
    let offset = if step < 350 && end >= 650 {
        (end - 400) / 2 - step
    } else {
        0
    };
    let boundary = |i: usize| {
        if i == 0 {
            0
        } else if offset != 0 {
            step + offset + (i as i32 - 1) * 350
        } else {
            i as i32 * step
        }
    };
    let finish = |i: usize| {
        if i == last {
            end - 50
        } else {
            boundary(i + 1)
        }
    };
    let gap = (end - 50 - step * plan.len() as i32).max(0);
    let split = finish(last - 1);
    let breaks = gap >= 120;
    let close = end - step - 50;
    let panel="m 60 0 l 1740 0 b 1774 0 1800 26 1800 60 l 1800 350 b 1800 384 1774 410 1740 410 l 60 410 b 26 410 0 384 0 350 l 0 60 b 0 26 26 0 60 0";
    for (a, b) in if breaks {
        vec![(0, split + 50), (close, end)]
    } else {
        vec![(0, end)]
    } {
        cv.event(
            0,
            a,
            b,
            &format!(r"\an7\pos({x},{y})\p1\c&H2B1807&\alpha&H14&\fad(350,350)"),
            panel,
        );
    }
    for (i, &(g, j, n)) in plan.iter().enumerate() {
        let special = g == 0 || g == deck.len() - 1;
        let start = if i == last && breaks {
            close
        } else {
            boundary(i)
        };
        cv.draw(
            &deck[g][j],
            (start + 50, finish(i)),
            (j, n),
            (0, 0),
            special,
            true,
        );
        let previous = i
            .checked_sub(1)
            .map(|p| plan[p])
            .filter(|_| !(breaks && i == last));
        let horizontal = previous.is_some_and(|p| p.0 == g);
        for q in 0..15 {
            let span = (start + q * 50 / 15, start + (q + 1) * 50 / 15);
            let t = (1. - (std::f64::consts::PI * q as f64 / 15.).cos()) / 2.;
            let dx = (1400. * t).round() as i32;
            let dy = (410. * t).round() as i32;
            if let Some((pg, pj, pn)) = previous {
                cv.draw(
                    &deck[pg][pj],
                    span,
                    (pj, pn),
                    if horizontal { (-dx, 0) } else { (0, -dy) },
                    pg == 0,
                    !horizontal,
                );
            }
            cv.draw(
                &deck[g][j],
                span,
                (j, n),
                if horizontal {
                    (1400 - dx, 0)
                } else {
                    (0, 410 - dy)
                },
                special,
                !horizontal,
            );
            if horizontal {
                for k in 0..n {
                    let color = if k + 1 == j {
                        let mix = |a: f64, b: f64| (a + (b - a) * t).round() as u8;
                        format!(
                            "{:02X}{:02X}{:02X}",
                            mix(101., 218.),
                            mix(207., 237.),
                            mix(255., 105.)
                        )
                    } else if k < j {
                        "DAED69".into()
                    } else {
                        "614F37".into()
                    };
                    cv.bar(span, k, n, &color, 1., 0);
                }
                cv.bar(span, j, n, "65CFFF", t, 0);
            }
            if i == last || breaks && i + 1 == last {
                cv.draw(
                    &deck[g][j],
                    (finish(i) + q * 50 / 15, finish(i) + (q + 1) * 50 / 15),
                    (j, n),
                    (0, -dy),
                    special,
                    true,
                );
            }
        }
    }
    (
        cv.script,
        (240. * scale).round().max(2.) as i32,
        ((y + 84) as f64 * scale).round() as i32,
        if breaks { split } else { end },
    )
}

pub fn attach(
    args: &mut Vec<String>,
    dir: &Path,
    deck: &Deck,
    width: u32,
    height: u32,
    seconds: f64,
) -> Result<(), String> {
    let (body, size, top, split) = script(deck, width, height, seconds);
    let file = dir.join("report.ass");
    let ball = dir.join("report-ball.webm");
    fs::write(&file, body).map_err(|e| e.to_string())?;
    fs::write(&ball, include_bytes!("../assets/report-ball.webm")).map_err(|e| e.to_string())?;
    let path = file
        .to_string_lossy()
        .replace('\\', "/")
        .replace(':', "\\:")
        .replace('\'', "'\\''");
    let graph = args
        .iter()
        .position(|v| v == "-filter_complex")
        .ok_or("Missing montage graph")?;
    let input = args[..graph].iter().filter(|v| *v == "-i").count();
    if args.get(graph + 2).map(String::as_str) != Some("-map") || graph + 3 >= args.len() {
        return Err("Missing montage output".into());
    }
    let mapped = args[graph + 3].clone();
    let left = (width as f64 / 2. - 842. * size as f64 / 240.).round() as i32;
    let enabled = if (split as f64) < seconds * 100. - 1. {
        format!(
            ":enable='lt(t,{})+gte(t,{})'",
            split as f64 / 100. + 0.3,
            seconds - 4.
        )
    } else {
        String::new()
    };
    let trail = (seconds - 0.4).max(0.);
    let smooth_spin = "settb=1/120,setpts=N*4,fps=120,tmix=frames=4";
    args[graph+1].push_str(&format!(";{mapped}ass=filename='{path}'[stats];[{input}:v]scale={size}:{size},format=yuva420p,{smooth_spin},fade=in:d=0.35:alpha=1,fade=out:st={trail}:d=0.35:alpha=1[spin];[stats][spin]overlay={left}:{top}:shortest=1{enabled}[report]"));
    args[graph + 3] = "[report]".into();
    args.splice(
        graph..graph,
        [
            "-stream_loop".into(),
            "-1".into(),
            "-c:v".into(),
            "libvpx-vp9".into(),
            "-i".into(),
            ball.to_string_lossy().into_owned(),
        ],
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn sample() -> Deck {
        deck(
            &json!({"rally_candidates":24,"report_assigned_touches":63,"total_rally_duration_sec":230.5,"max_rally_duration_sec":23.3,"mean_rally_duration_sec":9.6,"max_rally_touches":17,"mean_rally_touches":4.5,
        "players":[{"name":"Алексей","report_touches":21,"activity":0.6667,"distance_m":250.1,"won_rallies":11,"winning_touches":4,"estimated_actions":{"attack":1,"block":0}},{"name":"Мария","report_touches":42,"activity":1.3333,"estimated_actions":{"block":1}}]}),
            "13.12.2026",
        )
    }
    #[test]
    fn report_cards_match_report_and_skip_zero_actions() {
        let d = sample();
        assert_eq!(d[2][1].label, "Атаки");
        assert_eq!(d[3][1].label, "Блоки");
        assert!(d.iter().flatten().all(|c| c.label != "Коэффициент касаний"));
        assert_eq!(d[2][2].label, "Победы в розыгрышах");
        assert_eq!(d[2][2].hint, "из них ≈ 4 от касания игрока");
        assert_eq!(d[2][1].value, "≈ 1");
        assert_eq!(d[3][1].value, "≈ 1");
        assert!(preview(&d, 15.)
            .iter()
            .any(|line| line.contains("АЛЕКСЕЙ   ·   ≈ 21 / МАРИЯ   ·   ≈ 42")));
        assert_eq!(
            schedule(&d, 253.).len(),
            d.iter().map(Vec::len).sum::<usize>()
        );
        assert_eq!(
            schedule(&d, 18.).iter().map(|t| t.0).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(fit(&d, 15.).len(), 4);
        assert!(script(&d, 540, 960, 8.).0.contains("Розыгрыши"));
        let s = script(&d, 2160, 3840, 253.).0;
        assert!(s.contains("13.12.2026") && s.contains("До встречи на песке!"));
        assert!(!s.contains("Подачи"));
    }
    #[test]
    fn player_statistics_show_estimates_in_preview_and_video() {
        let d = deck(
            &json!({"rally_candidates":24, "players":[{
                "name":"Мария", "touches":37, "report_touches":42, "initial_serve_candidates":5,
                "estimated_actions":{"dig":10,"overhead_pass":7,"attack":12,"block":2},
                "unclassified_touches":6, "won_rallies":11, "winning_touches":4,
                "distance_m":250.1
            }]}),
            "13.12.2026",
        );
        let lines = preview(&d, 60.);
        assert_eq!(lines[1], "ВСЯ ИГРА · Розыгрыши — 24");
        assert_eq!(
            &lines[3..],
            [
                "МАРИЯ · Всего касаний — ≈ 42",
                "МАРИЯ · Подачи — ≈ 5",
                "МАРИЯ · Приёмы снизу — ≈ 10",
                "МАРИЯ · Верхние передачи — ≈ 7",
                "МАРИЯ · Атаки  /  Блоки — ≈ 12 / 2",
                "МАРИЯ · Тип касания не определён — ≈ 6",
                "МАРИЯ · Победы в розыгрышах — ≈ 11",
                "МАРИЯ · Дистанция на песке — ≈ 250 м",
            ]
        );
        let video = script(&d, 540, 960, 60.).0;
        assert!(video.contains("Тип касания не определён"));
        assert!(video.contains("≈ 12 / 2"));
        assert!(video.contains("из них ≈ 4 от касания игрока"));
    }
    #[test]
    fn report_ball_moves_every_frame_across_loop_at_60_fps() {
        let dir = std::env::temp_dir().join(format!("volley spin {}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut args: Vec<String> = "-v error -f lavfi -i color=gray:s=540x960:r=60:d=4.2 -filter_complex [0:v]null[combined] -map [combined]"
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        attach(&mut args, &dir, &sample(), 540, 960, 65.).unwrap();
        let graph = args.iter().position(|v| v == "-filter_complex").unwrap();
        args[graph + 1]
            .push_str(";[report]trim=start_frame=234,setpts=PTS-STARTPTS,crop=30:54:62:75[ball]");
        args[graph + 3] = "[ball]".into();
        let output = std::process::Command::new("ffmpeg")
            .args(args)
            .args(["-pix_fmt", "gray", "-f", "rawvideo", "-"])
            .output()
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let frames = output.stdout.as_chunks::<{ 30 * 54 }>().0;
        assert_eq!(frames.len(), 18);
        for (i, pair) in frames.windows(2).enumerate() {
            let change: usize = pair[0]
                .iter()
                .zip(&pair[1])
                .map(|(a, b)| a.abs_diff(*b) as usize)
                .sum();
            assert!(change > 500, "frame {i} stalled ({change})");
        }
    }

    #[test]
    fn report_cards_render_with_ffmpeg() {
        let dir = std::env::temp_dir().join(format!("volley cards {}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut args:Vec<String>="-y -v error -f lavfi -i color=gray:s=540x960:r=30:d=65 -filter_complex [0:v]null[combined] -map [combined] -c:v libx264 -preset ultrafast".split_whitespace().map(str::to_owned).collect();
        attach(&mut args, &dir, &sample(), 540, 960, 65.).unwrap();
        let out = dir.join("result.mp4");
        let result = std::process::Command::new("ffmpeg")
            .args(args)
            .arg(&out)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let meta = crate::montage::native_clip_format(&out).unwrap();
        assert_eq!((meta.0, meta.1), (540, 960));
        let frame = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-ss", "1", "-i"])
            .arg(&out)
            .args([
                "-frames:v",
                "1",
                "-vf",
                "crop=30:54:62:75",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "-",
            ])
            .output()
            .unwrap();
        assert!(frame
            .stdout
            .as_chunks::<3>()
            .0
            .iter()
            .any(|p| p[0] > 180 && p[1] > 130 && p[2] < 100));
        fs::remove_dir_all(dir).unwrap();
    }
}
