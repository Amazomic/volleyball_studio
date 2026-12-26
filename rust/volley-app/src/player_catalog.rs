//! Isolated Rust-native global athlete registry editor.
//! Existing albums and project links are never rewritten by a rename.
use crate::{
    storage::{self, ApiError, ApiResult},
    AppState,
};
use axum::{extract::State, http::HeaderMap, Json};
use fs2::FileExt;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io,
    sync::Arc,
};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

const MAX_PLAYERS: usize = 2000;
const MAX_REGISTRY_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogRequest {
    action: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    player_id: Option<String>,
    #[serde(default)]
    expected_revision: Option<String>,
}

fn registry_path(state: &AppState) -> std::path::PathBuf {
    state.data_root.join("players").join("registry.json")
}

fn checked_registry_path(
    state: &AppState,
    for_write: bool,
) -> Result<std::path::PathBuf, ApiError> {
    let folder = state.data_root.join("players");
    if for_write {
        if !state.writes_enabled {
            return Err(storage::conflict(
                "Изменение игроков требует отдельного VOLLEY_RUST_DATA_ROOT",
            ));
        }
        fs::create_dir_all(&folder)
            .map_err(|e| storage::internal(format!("Player registry directory: {e}")))?;
    }
    if let Ok(meta) = fs::symlink_metadata(&folder) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(storage::bad_request(
                "Каталог игроков должен быть обычным каталогом",
            ));
        }
        if for_write {
            let resolved = folder
                .canonicalize()
                .map_err(|e| storage::internal(format!("Resolve player folder: {e}")))?;
            if !resolved.starts_with(
                &state
                    .data_root
                    .canonicalize()
                    .map_err(|e| storage::internal(format!("Resolve player data root: {e}")))?,
            ) {
                return Err(storage::bad_request(
                    "Каталог игроков вне рабочего хранилища",
                ));
            }
        }
    }
    let path = registry_path(state);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_REGISTRY_BYTES {
            return Err(storage::bad_request("Недопустимый файл реестра игроков"));
        }
    }
    Ok(path)
}

pub(crate) fn load(state: &AppState, for_write: bool) -> Result<(Value, String), ApiError> {
    let path = checked_registry_path(state, for_write)?;
    let bytes = match fs::read(&path) {
        Ok(value) => value,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok((json!({"schema":1,"players":[]}), "absent".into()));
        }
        Err(e) => return Err(storage::internal(format!("Read player registry: {e}"))),
    };
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(storage::bad_request("Реестр игроков слишком большой"));
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| storage::bad_request("Повреждён реестр игроков"))?;
    let players = value
        .get("players")
        .and_then(Value::as_array)
        .ok_or_else(|| storage::bad_request("Реестр игроков не содержит список игроков"))?;
    if !value.is_object() || players.len() > MAX_PLAYERS {
        return Err(storage::bad_request("Некорректный реестр игроков"));
    }
    let revision = format!("{:x}", Sha256::digest(&bytes));
    Ok((value, revision))
}

fn normalized_name(name: &str) -> Result<String, ApiError> {
    let name = name.nfkc().collect::<String>();
    let trimmed = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if (1..=80).contains(&trimmed.chars().count()) && !trimmed.chars().any(|ch| ch.is_control()) {
        Ok(trimmed)
    } else {
        Err(storage::bad_request(
            "Имя игрока должно содержать от 1 до 80 символов",
        ))
    }
}

fn apply_edit(state: &AppState, req: CatalogRequest) -> Result<Value, ApiError> {
    if !matches!(req.action.as_str(), "create" | "rename" | "delete") {
        return Err(storage::bad_request("Неизвестное изменение списка игроков"));
    }
    let name = if req.action == "delete" {
        String::new()
    } else {
        normalized_name(req.name.as_deref().unwrap_or_default())?
    };
    let expected = req
        .expected_revision
        .as_deref()
        .ok_or_else(|| storage::bad_request("Нужна версия реестра expected_revision"))?;
    if expected != "absent"
        && (expected.len() != 64
            || !expected
                .bytes()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()))
    {
        return Err(storage::bad_request("Неправильная версия реестра"));
    }
    let path = checked_registry_path(state, true)?;
    let lock_path = path.with_file_name(".registry.edit.lock");
    if fs::symlink_metadata(&lock_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(storage::bad_request("Недопустимый файл блокировки игроков"));
    }
    let lock: File = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| storage::internal(format!("Open player edit lock: {e}")))?;
    lock.lock_exclusive()
        .map_err(|e| storage::internal(format!("Lock player registry: {e}")))?;
    let (mut document, revision) = load(state, true)?;
    if revision != expected {
        return Err(storage::conflict(
            "Реестр игроков изменён в другом окне. Обновите список",
        ));
    }
    let entries = document["players"]
        .as_array_mut()
        .ok_or_else(|| storage::bad_request("Повреждён реестр игроков"))?;
    let duplicate = |id: Option<&str>| {
        entries.iter().any(|row| {
            row["deleted"] != true
                && row["name"]
                    .as_str()
                    .is_some_and(|old| old.to_lowercase() == name.to_lowercase())
                && row["id"].as_str() != id
        })
    };
    let player_id = if req.action == "create" {
        if entries.len() >= MAX_PLAYERS {
            return Err(storage::bad_request("Достигнут лимит игроков"));
        }
        if duplicate(None) {
            return Err(storage::conflict("Игрок с таким именем уже существует"));
        }
        let id = (0..20)
            .map(|_| Uuid::new_v4().simple().to_string()[..12].to_string())
            .find(|id| !entries.iter().any(|row| row["id"].as_str() == Some(id)))
            .ok_or_else(|| storage::internal("Cannot allocate player ID"))?;
        entries.push(json!({"id":id,"name":name,"created_by":"manual"}));
        id
    } else {
        let id = req
            .player_id
            .as_deref()
            .ok_or_else(|| storage::bad_request("Укажите ID игрока"))?;
        if id.len() != 12
            || !id
                .bytes()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
        {
            return Err(storage::bad_request("Недопустимый ID игрока"));
        }
        if req.action == "rename" && duplicate(Some(id)) {
            return Err(storage::conflict("Игрок с таким именем уже существует"));
        }
        let player = entries
            .iter_mut()
            .find(|row| row["id"].as_str() == Some(id))
            .ok_or_else(|| storage::not_found("Игрок не найден"))?;
        if player["deleted"] == true {
            return Err(storage::conflict("Игрок уже удалён из активной библиотеки"));
        }
        if req.action == "delete" {
            // Soft delete: old source-linked assignments and verified albums
            // must remain readable and auditable. No irreversible data purge.
            player["deleted"] = json!(true);
            player["deleted_utc"] = json!(chrono::Utc::now().to_rfc3339());
        } else {
            player["name"] = json!(name);
        }
        id.to_string()
    };
    storage::write_json_atomic(&path, &document)?;
    let (_, new_revision) = load(state, true)?;
    let active = active_players(state, &document)?;
    Ok(json!({"players":active,"player_id":player_id,"revision":new_revision}))
}

fn active_players(state: &AppState, document: &Value) -> Result<Vec<Value>, ApiError> {
    let rows = document["players"]
        .as_array()
        .ok_or_else(|| storage::bad_request("Некорректный реестр игроков"))?;
    let mut active = Vec::with_capacity(rows.len());
    for row in rows {
        if row["deleted"] == true {
            continue;
        }
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        if !crate::native_player_tracks::valid_player_id(id) {
            continue;
        }
        let (count, cover) = crate::native_player_tracks::player_photo_summary(state, id)?;
        let mut player = row.clone();
        player["saved_photo_count"] = json!(count);
        player["cover_reference_id"] = json!(cover);
        active.push(player);
    }
    Ok(active)
}

pub async fn edit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CatalogRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if req.action == "read" {
        let (players, revision) = tokio::task::spawn_blocking(move || {
            let (document, revision) = load(&state, false)?;
            Ok::<_, ApiError>((active_players(&state, &document)?, revision))
        })
        .await
        .map_err(|e| storage::internal(format!("Load registry task: {e}")))??;
        return Ok(Json(json!({"players":players,"revision":revision})));
    }
    let edited = tokio::task::spawn_blocking(move || apply_edit(&state, req))
        .await
        .map_err(|e| storage::internal(format!("Edit player task: {e}")))??;
    Ok(Json(edited))
}

const TRANSFER_LIMIT: usize = 256 * 1024 * 1024;
const TRANSFER_SCHEMA: &str = "volley-player-library/1";

fn pack_library(state: &AppState) -> Result<Vec<u8>, ApiError> {
    use std::io::{Cursor, Write};
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};
    let (document, _) = load(state, false)?;
    let players = document["players"]
        .as_array()
        .expect("validated registry")
        .iter()
        .filter(|row| row["deleted"] != true)
        .cloned()
        .collect::<Vec<_>>();
    let manifest = serde_json::to_vec(&json!({"schema":TRANSFER_SCHEMA,"players":players}))
        .map_err(|e| storage::internal(e.to_string()))?;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut total = 0usize;
    let mut add = |name: &str, data: &[u8]| -> Result<(), ApiError> {
        total = total.saturating_add(data.len() + name.len() * 2 + 256);
        if total > TRANSFER_LIMIT {
            return Err(storage::bad_request("Player archive exceeds 256 MiB"));
        }
        zip.start_file(name, options)
            .map_err(|e| storage::internal(e.to_string()))?;
        zip.write_all(data)
            .map_err(|e| storage::internal(e.to_string()))
    };
    add("manifest.json", &manifest)?;
    for player in &players {
        let id = player["id"]
            .as_str()
            .ok_or_else(|| storage::bad_request("Missing player ID"))?;
        let (album, images) = crate::native_player_tracks::transfer_read_album(state, id)?;
        add(
            &format!("{id}/index.json"),
            &serde_json::to_vec(&album).map_err(|e| storage::internal(e.to_string()))?,
        )?;
        for (name, bytes) in images {
            add(&format!("{id}/{name}"), &bytes)?;
        }
    }
    Ok(zip
        .finish()
        .map_err(|e| storage::internal(e.to_string()))?
        .into_inner())
}

fn unpack_library(state: &AppState, bytes: &[u8]) -> Result<Value, ApiError> {
    use std::{
        collections::BTreeSet,
        io::{Cursor, Read},
    };
    if bytes.len() > TRANSFER_LIMIT {
        return Err(storage::bad_request("Player archive exceeds 256 MiB"));
    }
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| storage::bad_request("Invalid player ZIP"))?;
    let mut names = BTreeSet::new();
    let mut total = 0u64;
    let entries_count = zip.len();
    let mut read = |name: &str, limit: u64| -> Result<Vec<u8>, ApiError> {
        if !names.insert(name.to_owned()) {
            return Err(storage::bad_request("Duplicate player archive entry"));
        }
        let file = zip
            .by_name(name)
            .map_err(|_| storage::bad_request(format!("Missing archive entry: {name}")))?;
        if file.is_dir() || file.size() > limit {
            return Err(storage::bad_request("Invalid archive entry size"));
        }
        let mut data = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut data)
            .map_err(|e| storage::bad_request(e.to_string()))?;
        total = total.saturating_add(data.len() as u64);
        if data.len() as u64 > limit || total > TRANSFER_LIMIT as u64 {
            return Err(storage::bad_request(
                "Expanded player archive exceeds limit",
            ));
        }
        Ok(data)
    };
    let manifest: Value = serde_json::from_slice(&read("manifest.json", MAX_REGISTRY_BYTES)?)
        .map_err(|_| storage::bad_request("Invalid player manifest"))?;
    let incoming = manifest["players"]
        .as_array()
        .filter(|p| p.len() <= MAX_PLAYERS)
        .ok_or_else(|| storage::bad_request("Invalid player list"))?;
    if manifest["schema"] != TRANSFER_SCHEMA {
        return Err(storage::bad_request("Unsupported player archive version"));
    }
    let path = checked_registry_path(state, true)?;
    let lockpath = path.with_file_name(".registry.edit.lock");
    if fs::symlink_metadata(&lockpath).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
        return Err(storage::bad_request("Unsafe registry lock"));
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lockpath)
        .map_err(|e| storage::internal(e.to_string()))?;
    lock.lock_exclusive()
        .map_err(|e| storage::internal(e.to_string()))?;
    let (mut document, _) = load(state, true)?;
    let players = document["players"]
        .as_array_mut()
        .expect("validated registry");
    let mut ids = BTreeSet::new();
    let mut albums = Vec::new();
    let mut added = 0;
    for player in incoming {
        let id = player["id"]
            .as_str()
            .filter(|s| crate::native_player_tracks::valid_player_id(s))
            .ok_or_else(|| storage::bad_request("Invalid player ID"))?;
        let name = player["name"]
            .as_str()
            .ok_or_else(|| storage::bad_request("Missing player name"))?;
        if player["deleted"] == true || normalized_name(name)? != name || !ids.insert(id) {
            return Err(storage::bad_request("Invalid or duplicate player"));
        }
        if let Some(old) = players.iter().find(|old| old["id"] == id) {
            if old["deleted"] == true || old["name"] != name {
                return Err(storage::conflict(format!("Конфликт ID игрока: {name}")));
            }
        } else {
            if players.iter().any(|old| {
                old["deleted"] != true
                    && old["name"]
                        .as_str()
                        .is_some_and(|s| s.to_lowercase() == name.to_lowercase())
            }) {
                return Err(storage::conflict(format!(
                    "Игрок с таким именем и другим ID уже существует: {name}"
                )));
            }
            players.push(player.clone());
            added += 1;
        }
        let raw = read(&format!("{id}/index.json"), 256 * 1024)?;
        albums.push(crate::native_player_tracks::transfer_prepare_album(
            state,
            id,
            &raw,
            |name, limit| read(&format!("{id}/{name}"), limit),
        )?);
    }
    if players.len() > MAX_PLAYERS
        || serde_json::to_vec_pretty(&document)
            .map_err(|e| storage::bad_request(e.to_string()))?
            .len() as u64
            > MAX_REGISTRY_BYTES
    {
        return Err(storage::bad_request("Merged registry exceeds limit"));
    }
    if names.len() != entries_count {
        return Err(storage::bad_request(
            "Unexpected or duplicate archive entries",
        ));
    }
    for album in albums {
        album.save()?;
    }
    storage::write_json_atomic(&path, &document)?;
    Ok(json!({"added":added,"imported":incoming.len()}))
}

pub async fn export_library(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    storage::validate_origin(&headers)?;
    let _slot = state
        .identity_limit
        .acquire()
        .await
        .map_err(|e| storage::internal(e.to_string()))?;
    let snapshot = state.clone();
    let data = tokio::task::spawn_blocking(move || pack_library(&snapshot))
        .await
        .map_err(|e| storage::internal(e.to_string()))??;
    axum::response::Response::builder()
        .header("Content-Type", "application/zip")
        .header(
            "Content-Disposition",
            "attachment; filename=volley-players.zip",
        )
        .header("Cache-Control", "private, no-store")
        .body(axum::body::Body::from(data))
        .map_err(|e| storage::internal(e.to_string()))
}

pub async fn import_library(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    let _slot = state
        .identity_limit
        .acquire()
        .await
        .map_err(|e| storage::internal(e.to_string()))?;
    let snapshot = state.clone();
    let result = tokio::task::spawn_blocking(move || unpack_library(&snapshot, &bytes))
        .await
        .map_err(|e| storage::internal(e.to_string()))??;
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_normalize_and_reject_controls() {
        assert_eq!(normalized_name("  Ильнур    А  ").unwrap(), "Ильнур А");
        assert_eq!(normalized_name("Ｆｏｏ").unwrap(), "Foo");
        assert!(normalized_name("  ").is_err());
        assert!(normalized_name(&"x".repeat(81)).is_err());
        assert!(normalized_name("A\u{0000}B").is_err());
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    fn test_state() -> (std::path::PathBuf, AppState) {
        let dir = std::env::temp_dir().join(format!("volley-rust-catalog-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let state = AppState {
            repository_root: dir.join("original-readonly"),
            data_root: dir.join("sandbox"),
            writes_enabled: true,
            analysis_write_lease: None,
            montage: std::sync::Arc::new(crate::montage::MontageManager::new()),
            preparation: std::sync::Arc::new(crate::preparation::PreparationManager::new()),
            preview_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            touch_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            continuity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            reid_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            identity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            statistics_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            marks_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            quick_reel: std::sync::Arc::new(crate::quick_reel::QuickReelManager::new()),
            inference_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            full_inference: std::sync::Arc::new(crate::inference_full::FullInferenceManager::new()),
        };
        (dir, state)
    }

    #[test]
    fn library_transfer_preserves_photos_and_is_repeatable() {
        let (source_dir, source) = test_state();
        let (target_dir, target) = test_state();
        let id = "123456789abc";
        let reference = "123456789abcdef012345678";
        let player = json!({"id":id,"name":"Анна","created_by":"manual"});
        storage::write_json_atomic(
            &registry_path(&source),
            &json!({"schema":1,"players":[player]}),
        )
        .unwrap();
        let mut jpeg = vec![0u8; 128];
        jpeg[0..2].copy_from_slice(&[0xff, 0xd8]);
        jpeg[126..].copy_from_slice(&[0xff, 0xd9]);
        let filename = format!("ref-{reference}.jpg");
        let index = json!({"schema":"volley-native-player-references/1","player_id":id,"photos":[{
            "id":reference,"filename":filename,"image_sha256":format!("{:x}", Sha256::digest(&jpeg)),
            "source_replay_sha256":"a".repeat(64),"track_id":1,"manually_enrolled":true,"reid_active":false
        }]});
        let folder = source
            .data_root
            .join("players/native_reference_photos")
            .join(id);
        storage::write_json_atomic(&folder.join("index.json"), &index).unwrap();
        fs::write(folder.join(&filename), &jpeg).unwrap();
        let archive = pack_library(&source).unwrap();
        let local = json!({"id":"aaaaaaaaaaaa","name":"Борис"});
        storage::write_json_atomic(
            &registry_path(&target),
            &json!({"schema":1,"players":[local]}),
        )
        .unwrap();
        assert_eq!(unpack_library(&target, &archive).unwrap()["added"], 1);
        assert_eq!(unpack_library(&target, &archive).unwrap()["added"], 0);
        let (doc, _) = load(&target, false).unwrap();
        assert_eq!(doc["players"], json!([local, player]));
        let (album, images) =
            crate::native_player_tracks::transfer_read_album(&target, id).unwrap();
        assert_eq!(album, index);
        assert_eq!(images, vec![(filename, jpeg)]);
        let before = fs::read(registry_path(&target)).unwrap();
        assert!(unpack_library(&target, b"not a zip").is_err());
        assert_eq!(fs::read(registry_path(&target)).unwrap(), before);
        fs::remove_dir_all(source_dir).unwrap();
        fs::remove_dir_all(target_dir).unwrap();
    }

    #[test]
    fn library_transfer_rejects_identity_conflict_without_overwriting() {
        let (source_dir, source) = test_state();
        let (target_dir, target) = test_state();
        let source_player = json!({"id":"123456789abc","name":"Анна"});
        let target_player = json!({"id":"aaaaaaaaaaaa","name":"Анна"});
        storage::write_json_atomic(
            &registry_path(&source),
            &json!({"schema":1,"players":[source_player]}),
        )
        .unwrap();
        let local = json!({"schema":1,"players":[target_player]});
        storage::write_json_atomic(&registry_path(&target), &local).unwrap();
        assert_eq!(
            unpack_library(&target, &pack_library(&source).unwrap())
                .unwrap_err()
                .0,
            axum::http::StatusCode::CONFLICT
        );
        assert_eq!(load(&target, false).unwrap().0, local);
        fs::remove_dir_all(source_dir).unwrap();
        fs::remove_dir_all(target_dir).unwrap();
    }

    #[test]
    fn lifecycle_uses_revision_and_preserves_player_identity() {
        let (dir, state) = test_state();
        let (initial, version) = load(&state, false).unwrap();
        assert_eq!(version, "absent");
        assert!(initial["players"].as_array().unwrap().is_empty());
        let created = apply_edit(
            &state,
            CatalogRequest {
                action: "create".into(),
                name: Some("  Ильнур  ".into()),
                player_id: None,
                expected_revision: Some(version),
            },
        )
        .unwrap();
        assert_eq!(created["players"][0]["name"], "Ильнур");
        let id = created["player_id"].as_str().unwrap().to_owned();
        let current = created["revision"].as_str().unwrap().to_owned();
        let stale = apply_edit(
            &state,
            CatalogRequest {
                action: "create".into(),
                name: Some("Ирек".into()),
                player_id: None,
                expected_revision: Some("absent".into()),
            },
        );
        assert_eq!(stale.unwrap_err().0, axum::http::StatusCode::CONFLICT);
        let renamed = apply_edit(
            &state,
            CatalogRequest {
                action: "rename".into(),
                name: Some("Ирек".into()),
                player_id: Some(id.clone()),
                expected_revision: Some(current),
            },
        )
        .unwrap();
        assert_eq!(renamed["players"][0]["id"], id);
        assert_eq!(renamed["players"][0]["created_by"], "manual");
        assert_eq!(renamed["players"][0]["name"], "Ирек");
        assert_ne!(created["revision"], renamed["revision"]);
        let another = apply_edit(
            &state,
            CatalogRequest {
                action: "create".into(),
                name: Some("ирек".into()),
                player_id: None,
                expected_revision: Some(renamed["revision"].as_str().unwrap().into()),
            },
        );
        assert_eq!(another.unwrap_err().0, axum::http::StatusCode::CONFLICT);
        let deleted = apply_edit(
            &state,
            CatalogRequest {
                action: "delete".into(),
                name: None,
                player_id: Some(id.clone()),
                expected_revision: Some(renamed["revision"].as_str().unwrap().into()),
            },
        )
        .unwrap();
        assert!(deleted["players"].as_array().unwrap().is_empty());
        let (persisted, _) = load(&state, false).unwrap();
        assert_eq!(persisted["players"][0]["id"], id);
        assert_eq!(persisted["players"][0]["deleted"], true);
        assert_eq!(persisted["players"][0]["name"], "Ирек");
        // Old SHA-bound identity stays in the registry for historical links.
        let reread = active_players(&state, &persisted).unwrap();
        assert!(reread.is_empty());
        assert_eq!(
            apply_edit(
                &state,
                CatalogRequest {
                    action: "rename".into(),
                    name: Some("Новое имя".into()),
                    player_id: Some(id.clone()),
                    expected_revision: Some(deleted["revision"].as_str().unwrap().into()),
                }
            )
            .unwrap_err()
            .0,
            axum::http::StatusCode::CONFLICT
        );
        assert!(!state.repository_root.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn library_photo_count_and_cover_survive_soft_delete() {
        let (dir, state) = test_state();
        let created = apply_edit(
            &state,
            CatalogRequest {
                action: "create".into(),
                name: Some("Тимур".into()),
                player_id: None,
                expected_revision: Some("absent".into()),
            },
        )
        .unwrap();
        let player_id = created["player_id"].as_str().unwrap();
        let folder = state
            .data_root
            .join("players")
            .join("native_reference_photos")
            .join(player_id);
        fs::create_dir_all(&folder).unwrap();
        let photo_id = "a".repeat(24);
        storage::write_json_atomic(
            &folder.join("index.json"),
            &json!({
                "schema":"volley-native-player-references/1",
                "player_id":player_id,
                "photos":[{
                    "id":photo_id,
                    "filename":format!("ref-{photo_id}.jpg"),
                    "image_sha256":"b".repeat(64),
                    "source_replay_sha256":"c".repeat(64),
                    "manually_enrolled":true,
                    "track_id":7
                }]
            }),
        )
        .unwrap();
        let (document, _) = load(&state, false).unwrap();
        let displayed = active_players(&state, &document).unwrap();
        assert_eq!(displayed[0]["saved_photo_count"], 1);
        assert_eq!(displayed[0]["cover_reference_id"], photo_id);
        let deleted = apply_edit(
            &state,
            CatalogRequest {
                action: "delete".into(),
                name: None,
                player_id: Some(player_id.to_owned()),
                expected_revision: Some(created["revision"].as_str().unwrap().to_owned()),
            },
        )
        .unwrap();
        assert!(deleted["players"].as_array().unwrap().is_empty());
        assert!(
            folder.join("index.json").exists(),
            "historical references retained"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_nonisolated_edits_and_symlinks() {
        let (dir, mut state) = test_state();
        state.writes_enabled = false;
        let read_only = apply_edit(
            &state,
            CatalogRequest {
                action: "create".into(),
                name: Some("Ирек".into()),
                player_id: None,
                expected_revision: Some("absent".into()),
            },
        );
        assert_eq!(read_only.unwrap_err().0, axum::http::StatusCode::CONFLICT);
        assert!(!state.data_root.exists());
        state.writes_enabled = true;
        #[cfg(unix)]
        {
            let external = dir.join("external.json");
            fs::write(&external, r#"{"schema":1,"players":[]}"#).unwrap();
            let players = state.data_root.join("players");
            fs::create_dir_all(&players).unwrap();
            std::os::unix::fs::symlink(&external, players.join("registry.json")).unwrap();
            assert_eq!(
                load(&state, true).unwrap_err().0,
                axum::http::StatusCode::BAD_REQUEST
            );
            assert_eq!(
                fs::read_to_string(external).unwrap(),
                r#"{"schema":1,"players":[]}"#
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
