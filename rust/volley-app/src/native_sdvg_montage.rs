use crate::{
    montage, montage_material, native_rally_evidence, project_guard,
    storage::{self, ApiError, ApiResult},
    AppState,
};
use axum::{
    extract::{Multipart, State},
    http::HeaderMap,
    Json,
};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use volley_core::statistics::ACTION_TYPES;
use volley_media::{
    montage::{SelectedClip, VideoLayout},
    preparation::source_provenance,
    sdvg::{AttackCard, Edit, Report, ReportSlide},
};

const MAX_VIDEO_BYTES: usize = 512 * 1024 * 1024;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    project_id: String,
    rally_run_ids: Vec<String>,
    operation: String,
    expected_source_fingerprint: Option<String>,
    clip_file: String,
    game_date: String,
    #[serde(default = "default_action_kind")]
    action_kind: String,
    #[serde(default)]
    include_report: bool,
    audio_file: Option<String>,
    audio_volume: f64,
    encoder: Option<String>,
    #[serde(default)]
    clip_offset_sec: f64,
}

pub(crate) struct Layers {
    pub(crate) edit: Edit,
    pub(crate) sources: Vec<(PathBuf, Value)>,
    pub(crate) receipt: Value,
}

struct Selection {
    clips: Vec<SelectedClip>,
    preview: Value,
    layers: Layers,
}

fn default_action_kind() -> String {
    "attack".into()
}

fn matching_contact_kind<'a>(contact: &'a Value, selected: &str) -> Option<&'a str> {
    let kind = contact["reviewed_action"]["action_kind"]
        .as_str()
        .or(contact["kind"].as_str())
        .unwrap_or("unknown_touch");
    (contact["contact_verified"] == true
        && ACTION_TYPES.contains(&kind)
        && (selected == "all" || selected == kind))
        .then_some(kind)
}

fn allowed_extension(extension: &str) -> bool {
    matches!(extension, "mp4" | "mov" | "m4v" | "mkv" | "webm")
}

#[derive(Default)]
struct PlayerReport {
    name: String,
    touches: u64,
    attacks: u64,
    blocks: u64,
    overhead_passes: u64,
    digs: u64,
    automatic_links: bool,
}

#[derive(Default)]
struct ReportTotals {
    long_rallies: u64,
    rally_frames: u64,
    touches: u64,
    players: BTreeMap<String, PlayerReport>,
}

impl ReportTotals {
    fn add_source(
        &mut self,
        material: &Value,
        rallies: &[native_rally_evidence::QuickRallyCandidate],
    ) {
        for (id, name) in material["dependencies"]["roster"]
            .as_object()
            .into_iter()
            .flatten()
        {
            if let Some(name) = name.as_str() {
                self.players
                    .entry(id.clone())
                    .or_insert_with(|| PlayerReport {
                        name: name.to_owned(),
                        ..Default::default()
                    });
            }
        }
        let mut intervals: Vec<_> = rallies
            .iter()
            .map(|(_, start, end, _, _)| (*start, *end))
            .collect();
        intervals.sort_unstable_by_key(|&(_, end)| end);
        let mut counts = vec![0_u64; intervals.len()];
        self.rally_frames += intervals
            .iter()
            .map(|&(start, end)| end - start + 1)
            .sum::<u64>();
        for touch in material["touch_annotations"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(frame) = touch["frame_index"].as_u64() else {
                continue;
            };
            if touch["touch_attributed"] != true {
                continue;
            }
            let index = intervals.partition_point(|&(_, end)| end < frame);
            if !intervals
                .get(index)
                .is_some_and(|&(start, _)| start <= frame)
            {
                continue;
            }
            counts[index] += 1;
            self.touches += 1;
            let Some(player) = touch["player_id"]
                .as_str()
                .and_then(|id| self.players.get_mut(id))
            else {
                continue;
            };
            player.touches += 1;
            player.automatic_links |= touch["automatic_identity"] == true;
            let kind = touch["reviewed_action"]["action_kind"]
                .as_str()
                .or(touch["kind"].as_str());
            match kind {
                Some("attack") => player.attacks += 1,
                Some("block") => player.blocks += 1,
                Some("overhead_pass") => player.overhead_passes += 1,
                Some("dig") => player.digs += 1,
                _ => {}
            }
        }
        self.long_rallies += counts.into_iter().filter(|&count| count > 3).count() as u64;
    }

    fn slides(self) -> Vec<ReportSlide> {
        let seconds = (self.rally_frames + 15) / 30;
        let time = if seconds < 3600 {
            format!("{}:{:02}", seconds / 60, seconds % 60)
        } else {
            format!(
                "{}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        };
        let mut slides = vec![
            ReportSlide::Total {
                title: "Розыгрыши с более чем 3 касаниями",
                value: self.long_rallies.to_string(),
            },
            ReportSlide::Total {
                title: "Общее время всех розыгрышей",
                value: time,
            },
            ReportSlide::Total {
                title: "Общее количество касаний",
                value: self.touches.to_string(),
            },
        ];
        let mut players: Vec<_> = self.players.into_values().collect();
        players.sort_by(|first, second| first.name.cmp(&second.name));
        slides.extend(players.into_iter().map(|player| ReportSlide::Player {
            name: player.name,
            touches: player.touches,
            attacks: player.attacks,
            blocks: player.blocks,
            overhead_passes: player.overhead_passes,
            digs: player.digs,
            automatic_links: player.automatic_links,
        }));
        slides
    }
}

fn upload_root(state: &AppState) -> PathBuf {
    state.data_root.join("uploads").join("sdvg")
}

fn uploaded_clip(state: &AppState, name: &str) -> Result<PathBuf, ApiError> {
    let (id, ext) = name.split_once('.').unwrap_or_default();
    if !id
        .strip_prefix("clip_")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        || !allowed_extension(ext)
    {
        return Err(storage::bad_request("Некорректный файл клипа СДВГ"));
    }
    let root = upload_root(state);
    storage::safe_folder(&root).map_err(storage::bad_request)?;
    storage::safe_file(&root, name, MAX_VIDEO_BYTES as u64).map_err(storage::bad_request)
}

pub async fn upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !state.writes_enabled {
        return Err(storage::conflict("Загрузка требует рабочего хранилища"));
    }
    let mut field = multipart
        .next_field()
        .await
        .map_err(|e| storage::bad_request(e.to_string()))?
        .ok_or_else(|| storage::bad_request("Выберите видеофайл"))?;
    if field.name() != Some("file") {
        return Err(storage::bad_request("Ожидалось поле file"));
    }
    let extension = Path::new(field.file_name().unwrap_or_default())
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !allowed_extension(&extension) {
        return Err(storage::bad_request(
            "Поддерживаются MP4, MOV, M4V, MKV и WebM",
        ));
    }
    let root = upload_root(&state);
    tokio::fs::create_dir_all(&root)
        .await
        .map_err(|e| storage::internal(e.to_string()))?;
    storage::safe_folder(&root).map_err(storage::bad_request)?;
    let name = format!("clip_{}.{}", uuid::Uuid::new_v4().simple(), extension);
    let path = root.join(&name);
    let temp = root.join(format!(".{name}.upload"));
    let mut partial = storage::PartialUpload::new(temp.clone());
    let mut output = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)
        .await
        .map_err(|e| storage::internal(e.to_string()))?;
    let mut len = 0usize;
    while let Some(bytes) = field
        .chunk()
        .await
        .map_err(|e| storage::bad_request(e.to_string()))?
    {
        len = len.saturating_add(bytes.len());
        if len > MAX_VIDEO_BYTES {
            return Err(storage::bad_request("Клип превышает 512 МиБ"));
        }
        output
            .write_all(&bytes)
            .await
            .map_err(|e| storage::internal(e.to_string()))?;
    }
    output
        .flush()
        .await
        .map_err(|e| storage::internal(e.to_string()))?;
    drop(output);
    drop(field);
    if multipart
        .next_field()
        .await
        .map_err(|e| storage::bad_request(e.to_string()))?
        .is_some()
    {
        return Err(storage::bad_request("Загрузите один клип"));
    }
    let mut prefix = [0; 8];
    tokio::fs::File::open(&temp)
        .await
        .map_err(|e| storage::internal(e.to_string()))?
        .read_exact(&mut prefix)
        .await
        .map_err(|_| storage::bad_request("Неполный видеофайл"))?;
    let container_ok = if matches!(extension.as_str(), "mkv" | "webm") {
        prefix[..4] == [0x1a, 0x45, 0xdf, 0xa3]
    } else {
        matches!(
            &prefix[4..],
            b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip"
        )
    };
    if !container_ok {
        return Err(storage::bad_request(
            "Содержимое файла не соответствует формату клипа",
        ));
    }
    let candidate = temp.clone();
    tokio::task::spawn_blocking(move || volley_media::probe(&candidate))
        .await
        .map_err(|e| storage::internal(e.to_string()))?
        .map_err(storage::bad_request)?;
    tokio::fs::rename(&temp, &path)
        .await
        .map_err(|e| storage::internal(e.to_string()))?;
    partial.disarm();
    Ok(Json(json!({"clip_file":name})))
}

fn select_rallies(lengths: &[u64], budget: u64) -> Vec<usize> {
    let mut order: Vec<_> = (0..lengths.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(lengths[i]), i));
    let mut remaining = budget;
    let mut chosen = Vec::new();
    while chosen.len() + 1 < montage::MAX_CLIPS
        && chosen.len() + 1 < order.len()
        && lengths[order[chosen.len()]].saturating_add(90) <= remaining
    {
        let index = order[chosen.len()];
        chosen.push(index);
        remaining -= lengths[index];
    }
    if let Some(&index) = order[chosen.len()..]
        .iter()
        .min_by_key(|&&i| (lengths[i].abs_diff(remaining), lengths[i] > remaining, i))
    {
        chosen.push(index);
    }
    chosen
}

fn alternate_players(players: &[&str], cap: usize) -> Vec<usize> {
    let mut groups: Vec<(&str, VecDeque<usize>)> = Vec::new();
    for (index, player) in players.iter().copied().enumerate() {
        if let Some((_, group)) = groups.iter_mut().find(|row| row.0 == player) {
            group.push_back(index);
        } else {
            groups.push((player, VecDeque::from([index])));
        }
    }
    let mut result = Vec::new();
    while result.len() < cap.min(players.len()) {
        for (_, group) in &mut groups {
            if let Some(index) = group.pop_front() {
                result.push(index);
                if result.len() == cap {
                    break;
                }
            }
        }
        groups.retain(|(_, group)| !group.is_empty());
    }
    result
}

fn duration(stream: &Value) -> Option<f64> {
    stream["duration"]
        .as_str()?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
}

fn plan(state: &AppState, req: &Request) -> Result<Selection, ApiError> {
    let date = NaiveDate::parse_from_str(&req.game_date, "%Y-%m-%d")
        .ok()
        .filter(|d| d.format("%Y-%m-%d").to_string() == req.game_date)
        .ok_or_else(|| storage::bad_request("Укажите дату игры"))?;
    if !matches!(req.operation.as_str(), "preview" | "start")
        || !(1..=40).contains(&req.rally_run_ids.len())
        || !req.clip_offset_sec.is_finite()
        || req.clip_offset_sec < 0.0
        || !req.audio_volume.is_finite()
        || !(0.0..=100.0).contains(&req.audio_volume)
    {
        return Err(storage::bad_request("Проверьте параметры монтажа СДВГ"));
    }
    if req.action_kind != "all" && !ACTION_TYPES.contains(&req.action_kind.as_str()) {
        return Err(storage::bad_request(
            "Неподдерживаемый тип касания для карточек",
        ));
    }
    let clip = uploaded_clip(state, &req.clip_file)?;
    let song = montage::validate_audio_file(state, req.audio_file.as_deref())?;
    if song.is_none() && req.clip_offset_sec != 0.0 {
        return Err(storage::bad_request(
            "Смещение клипа доступно с отдельной музыкой",
        ));
    }
    let clip_info = volley_media::ffprobe(&clip).map_err(storage::bad_request)?;
    let video_length = clip_info["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["codec_type"] == "video" && row["disposition"]["attached_pic"] != 1)
        .and_then(duration)
        .or_else(|| duration(&clip_info["format"]))
        .ok_or_else(|| storage::bad_request("Не удалось определить длительность клипа"))?;
    if req.clip_offset_sec >= video_length {
        return Err(storage::bad_request("Смещение выходит за конец клипа"));
    }
    let probe_path = song.as_deref().unwrap_or(&clip);
    let music_info = if song.is_some() {
        volley_media::ffprobe(probe_path).map_err(storage::bad_request)?
    } else {
        clip_info
    };
    let stream = music_info["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["codec_type"] == "audio")
        .ok_or_else(|| storage::bad_request("У клипа нет звука. Добавьте отдельную музыку"))?;
    let target = duration(stream)
        .or_else(|| duration(&music_info["format"]))
        .filter(|time| (8.0..=montage::MAX_TOTAL_SECONDS).contains(time))
        .ok_or_else(|| storage::bad_request("Длительность музыки должна быть 8–600 секунд"))?;
    let budget = (target * 30.0).round() as u64;
    let mut sources = vec![(
        clip.clone(),
        source_provenance(&clip).map_err(storage::bad_request)?,
    )];
    let music_stamp = if let Some(path) = &song {
        let meta = std::fs::metadata(path).map_err(|e| storage::bad_request(e.to_string()))?;
        json!([
            req.audio_file,
            meta.len(),
            meta.modified()
                .ok()
                .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|value| value.as_nanos())
        ])
    } else {
        Value::Null
    };
    let mut report_totals = req.include_report.then(ReportTotals::default);
    let mut versions = Vec::new();
    let mut rallies = Vec::new();
    let mut players = Vec::new();
    let mut cards = Vec::new();
    let mut kinds = Vec::new();
    let mut videos = HashSet::new();
    let mut ids = req.rally_run_ids.clone();
    ids.sort();
    for id in ids {
        let run = native_rally_evidence::inspect_project(state, &req.project_id, &id)?;
        if !videos.insert(run.video.clone()) {
            return Err(storage::bad_request("Выберите одну CPU-версию на исходник"));
        }
        let material = montage_material::montage_material(state, &run)?;
        let offset = run.analysis_range.map_or(0.0, |range| range.start_sec);
        let candidates = native_rally_evidence::verified_quick_rally_candidates(&run)
            .map_err(storage::bad_request)?;
        if let Some(totals) = &mut report_totals {
            totals.add_source(&material, &candidates);
        }
        for (_, start, end, _, _) in &candidates {
            if end >= start && end - start + 1 >= 90 {
                rallies.push(SelectedClip {
                    video: run.video.clone(),
                    start_frame: *start,
                    end_frame: *end,
                    analysis_offset_sec: Some(offset),
                });
            }
        }
        let proof = material["dependencies"]["original_source"].clone();
        if proof.is_null() || material["readiness"]["original_verified_against_analysis"] != true {
            return Err(storage::conflict(
                "CPU-версия не привязана к проверенному оригиналу",
            ));
        }
        let dimension = |name| {
            proof["video"][name]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .filter(|&value| value > 0)
        };
        let width = dimension("width")
            .ok_or_else(|| storage::conflict("В анализе отсутствует ширина оригинала"))?;
        let height = dimension("height")
            .ok_or_else(|| storage::conflict("В анализе отсутствует высота оригинала"))?;
        sources.push((run.project_source.clone(), proof));
        versions.push(json!({"id":id,"revision":material["material_revision"]}));
        for contact in material["touch_annotations"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(kind) = matching_contact_kind(contact, &req.action_kind) else {
                continue;
            };
            let (Some(player), Some(frame)) = (
                contact["player_id"].as_str(),
                contact["frame_index"].as_u64(),
            ) else {
                continue;
            };
            if !candidates
                .iter()
                .any(|(_, start, end, _, _)| (*start..=*end).contains(&frame))
            {
                continue;
            }
            let start = frame.saturating_sub(46);
            let seconds = (run.frames.saturating_sub(start).min(119)) as f64 / 30.0;
            if seconds < 2.0 {
                continue;
            }
            let ball = &contact["ball_position_px"];
            players.push(player.to_owned());
            kinds.push(kind.to_owned());
            cards.push(AttackCard {
                source: run.project_source.clone(),
                start_sec: offset + start as f64 / 30.0,
                duration_sec: seconds,
                contact_offset_sec: (frame - start) as f64 / 30.0,
                width,
                height,
                focus: ball[0].as_f64().zip(ball[1].as_f64()).map(|(x, y)| {
                    (
                        x * f64::from(width) / f64::from(run.width.max(1)),
                        y * f64::from(height) / f64::from(run.height.max(1)),
                    )
                }),
            });
        }
    }
    let lengths: Vec<_> = rallies
        .iter()
        .map(|r| r.end_frame - r.start_frame + 1)
        .collect();
    let mut remaining = budget;
    let chosen = select_rallies(&lengths, budget);
    let clips: Vec<_> = chosen
        .iter()
        .map(|&index| {
            let mut clip = rallies[index].clone();
            let frames = lengths[index].min(remaining);
            clip.start_frame = clip.end_frame + 1 - frames;
            remaining -= frames;
            clip
        })
        .collect();
    if clips.is_empty() || budget - remaining < 240 {
        return Err(storage::bad_request(
            "Нужно не менее 8 секунд сохранённых розыгрышей",
        ));
    }
    let seconds = (budget - remaining) as f64 / 30.0;
    let report = report_totals
        .map(|totals| {
            let slides = totals.slides();
            let count = slides.len();
            Report::new(budget - remaining, slides).ok_or_else(|| {
                storage::bad_request(format!(
                    "Для отчёта из {count} слайдов нужен монтаж длительностью от {} сек.",
                    Report::minimum_seconds(count),
                ))
            })
        })
        .transpose()?;
    let count = volley_media::sdvg::card_count(seconds).min(cards.len());
    let source_keys: Vec<_> = cards
        .iter()
        .map(|card| card.source.to_str().unwrap_or_default())
        .collect();
    let by_source = alternate_players(&source_keys, cards.len());
    let groups: Vec<_> = by_source
        .iter()
        .map(|&index| players[index].as_str())
        .collect();
    let card_indices: Vec<_> = alternate_players(&groups, count)
        .into_iter()
        .map(|index| by_source[index])
        .collect();
    if card_indices.is_empty() {
        return Err(storage::bad_request(
            "В выбранных анализах нет подтверждённых касаний, подходящих под этот фильтр",
        ));
    }
    let distinct = card_indices
        .iter()
        .map(|&i| &players[i])
        .collect::<HashSet<_>>()
        .len();
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&json!({
        "schema":"volley-sdvg-plan/1","project":req.project_id,"date":date.to_string(),
        "versions":versions, "clip":sources[0].1, "music":music_stamp,
        "duration":seconds,"indices":chosen,"cards":card_indices,"offset":req.clip_offset_sec,
        "volume":req.audio_volume,"encoder":req.encoder,"action_kind":req.action_kind,
        "report":report,
    })).map_err(|e| storage::internal(e.to_string()))?));
    if req.operation == "start" && req.expected_source_fingerprint.as_deref() != Some(&fingerprint)
    {
        return Err(storage::conflict("Подборка изменилась. Проверьте её снова"));
    }
    let contacts: Vec<_> = card_indices.iter().map(|&i|json!({
        "video":cards[i].source,"start_sec":cards[i].start_sec,"duration_sec":cards[i].duration_sec,
        "action_kind":kinds[i],
    })).collect();
    let attacks: Vec<_> = contacts
        .iter()
        .filter(|contact| contact["action_kind"] == "attack")
        .collect();
    let preview = json!({
        "project_id":req.project_id,"source_fingerprint":fingerprint,
        "selected_rallies":clips.len(),"selected_content_sec":seconds,
        "requested_duration_sec":target,"attack_cards":attacks.len(),"contact_cards":count,
        "action_kind":req.action_kind,"player_groups":distinct,
        "sources":versions,"game_date":date.to_string(),
        "report":report.as_ref().map(|report|json!({
            "slides":report.slides.len(),"start_sec":report.start_frame as f64/30.0,
            "end_sec":report.end_frame() as f64/30.0,
        })),
    });
    let receipt = json!({
        "schema":"volley-sdvg-montage/1","selection":preview,"clip_original":sources[0].1,
        "clip_offset_sec":req.clip_offset_sec,"soundtrack":if song.is_some() {"separate"} else {"clip"},
        "contacts":contacts,"attacks":attacks,"report":report,
    });
    let edit = Edit {
        clip,
        clip_offset_sec: req.clip_offset_sec,
        song,
        volume: req.audio_volume,
        date: date.format("%d.%m.%y").to_string(),
        duration_sec: seconds,
        cards: card_indices.into_iter().map(|i| cards[i].clone()).collect(),
        report,
    };
    Ok(Selection {
        clips,
        preview,
        layers: Layers {
            edit,
            sources,
            receipt,
        },
    })
}

pub async fn sdvg(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    let worker = state.clone();
    let args = req.clone();
    let selected = tokio::task::spawn_blocking(move || {
        let _guard = project_guard::write_guard(&worker, &args.project_id)?;
        plan(&worker, &args)
    })
    .await
    .map_err(|e| storage::internal(e.to_string()))??;
    if req.operation == "preview" {
        return Ok(Json(selected.preview));
    }
    let materials = montage_material::material_bindings(
        state.clone(),
        req.project_id.clone(),
        req.rally_run_ids,
    )
    .await?;
    if materials.iter().any(|row| {
        !selected.preview["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|source| source["id"] == row.rally_run_id && source["revision"] == row.revision)
    }) {
        return Err(storage::conflict("Сохранённая версия монтажа изменилась"));
    }
    let Json(status) = montage::start_montage(
        state,
        headers,
        montage::MontageRequest {
            project_id: req.project_id,
            clips: selected.clips,
            materials,
            preferred_rally_run_id: None,
            audio_file: None,
            audio_volume: req.audio_volume,
            encoder: req.encoder,
            layout: VideoLayout::Original,
            include_recognition_data: false,
            target_duration_sec: None,
            camera_zoom: 1.0,
            camera_tracks: None,
            report_outro: None,
            verified_highlights: None,
        },
        Some(selected.layers),
    )
    .await?;
    let mut response = selected.preview;
    response["job_id"] = status["job_id"].clone();
    response["status"] = status["status"].clone();
    Ok(Json(response))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_the_closest_complete_final_rally_before_using_a_truncated_one() {
        let options = [720, 600, 435, 405, 390];
        let selected = select_rallies(&options, 1125);
        assert_eq!(selected, vec![0, 3]);
    }

    #[test]
    fn chooses_the_smallest_ending_error_when_no_rally_fits_exactly() {
        let options = [720, 600, 435, 390];
        assert_eq!(select_rallies(&options, 1120), vec![0, 3]);
        assert_eq!(select_rallies(&[720, 600, 420], 685), vec![0]);
    }

    #[test]
    fn card_filter_uses_reviewed_label_and_requires_verified_contact() {
        let reviewed = json!({"contact_verified":true,"kind":"attack","reviewed_action":{"action_kind":"block"}});
        assert_eq!(matching_contact_kind(&reviewed, "attack"), None);
        assert_eq!(matching_contact_kind(&reviewed, "block"), Some("block"));
        assert_eq!(matching_contact_kind(&reviewed, "all"), Some("block"));
        let pass = json!({"contact_verified":true,"kind":"overhead_pass"});
        assert_eq!(
            matching_contact_kind(&pass, "overhead_pass"),
            Some("overhead_pass")
        );
        let unknown = json!({"contact_verified":true});
        assert_eq!(
            matching_contact_kind(&unknown, "unknown_touch"),
            Some("unknown_touch")
        );
        let proposal = json!({"contact_verified":false,"kind":"block"});
        assert_eq!(matching_contact_kind(&proposal, "all"), None);
    }

    #[test]
    fn report_counts_every_interval_and_only_contacts_inside_rallies() {
        let intervals = vec![
            ("one".into(), 30, 59, 9, 0.9),
            ("two".into(), 75, 134, 9, 0.9),
        ];
        let report_material = json!({
            "dependencies":{"roster":{"id1":"Ирек","id2":"Раиля"}},
            "touch_annotations":[
                {"frame_index":30,"touch_attributed":true,"player_id":"id1","kind":"attack","reviewed_action":{"action_kind":"block"}},
                {"frame_index":35,"touch_attributed":true,"player_id":"id1","kind":"overhead_pass"},
                {"frame_index":58,"touch_attributed":true,"player_id":"id1","kind":"dig","automatic_identity":true},
                {"frame_index":75,"touch_attributed":true,"player_id":"id1","kind":"attack"},
                {"frame_index":76,"touch_attributed":true,"kind":"dig"},
                {"frame_index":77,"touch_attributed":true,"kind":"dig"},
                {"frame_index":134,"touch_attributed":true,"kind":"unknown_touch"},
                {"frame_index":135,"touch_attributed":true,"player_id":"id1","kind":"attack"},
                {"frame_index":40,"touch_attributed":false,"player_id":"id1","kind":"block"}
            ]
        });
        let mut totals = ReportTotals::default();
        totals.add_source(&report_material, &intervals);
        assert_eq!(
            (totals.long_rallies, totals.rally_frames, totals.touches),
            (1, 90, 7)
        );
        let player = &totals.players["id1"];
        assert_eq!(
            (
                player.touches,
                player.attacks,
                player.blocks,
                player.overhead_passes,
                player.digs
            ),
            (4, 1, 1, 1, 1)
        );
        assert!(player.automatic_links);
        let slides = totals.slides();
        assert_eq!(slides.len(), 5);
        assert!(matches!(&slides[1], ReportSlide::Total { value, .. } if value == "0:03"));
        assert!(
            matches!(&slides[4], ReportSlide::Player { name, touches: 0, .. } if name == "Раиля")
        );
    }

    #[test]
    fn cards_rotate_across_player_groups_before_repeating_a_player() {
        assert_eq!(
            alternate_players(&["a", "a", "b", "c"], 4),
            vec![0, 2, 3, 1]
        );
    }
}
