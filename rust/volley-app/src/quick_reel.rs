//! Independent Rust Quick Reel orchestration. NO project data and NO Python
//! inference reuse. Fresh CUDA/CPU stages run in a private per-reel namespace.
//! No project inference data, analysis proxy or Python worker may be reused.
//! All writes require VOLLEY_RUST_DATA_ROOT outside the original checkout.

#[cfg(test)]
use crate::quick_reel_source::prepared_plan_for_quick_reel;
use crate::quick_reel_source::{mtime, source_for, verify_source, Source, QUICK_ROOT};
use crate::{
    inference_full, montage, preparation,
    storage::{self, ApiError, ApiResult},
    AppState,
};
use axum::{
    extract::{Multipart, Query, State},
    http::{header, HeaderMap},
    response::Response,
    Json,
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{watch, Mutex};
use uuid::Uuid;
use volley_media::montage::{SelectedClip, VideoLayout};
#[path = "quick_reel_pipeline.rs"]
mod pipeline;
use pipeline::run_native_pipeline;
#[cfg(test)]
use pipeline::{best_quick_rallies, create_run_workspace, RankedRally};
use volley_media::preparation::{PreparationPlan, PreparationReuse};

const MAX_VIDEOS: usize = 30;
const MAX_SELECTION_BYTES: u64 = 16 * 1024;
const MAX_BROWSER_UPLOAD: u64 = storage::MAX_BROWSER_VIDEO_BYTES;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectRequest {
    pub paths: Vec<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseRequest {
    pub selection_ids: Vec<String>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickReelLayout {
    #[default]
    VerticalBlur,
    VerticalFollow,
}
impl QuickReelLayout {
    fn montage_layout(self) -> VideoLayout {
        match self {
            Self::VerticalBlur => VideoLayout::VerticalBlur,
            Self::VerticalFollow => VideoLayout::VerticalFollow,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartRequest {
    pub selection_ids: Vec<String>,
    pub audio_file: String,
    #[serde(default)]
    pub layout: QuickReelLayout,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRequest {
    pub id: String,
}
#[derive(Debug, Deserialize)]
pub struct StatusQuery {
    pub id: Option<String>,
}

struct Running {
    id: String,
    cancel: watch::Sender<bool>,
}
pub struct QuickReelManager {
    current: Mutex<Option<Running>>,
}
impl QuickReelManager {
    pub(crate) async fn cancel_for_shutdown(&self) {
        if let Some(job) = self.current.lock().await.as_ref() {
            let _ = job.cancel.send(true);
        }
    }

    pub(crate) async fn has_active(&self) -> bool {
        self.current.lock().await.is_some()
    }
    pub fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }
}
#[derive(Clone)]
struct PreparedRun {
    id: String,
    sources: Vec<Source>,
    plans: Vec<PreparationPlan>,
    audio: String,
    audio_duration: f64,
    layout: QuickReelLayout,
    root: PathBuf,
}
fn root(state: &AppState) -> PathBuf {
    state.data_root.join(QUICK_ROOT)
}
/// Reject symlinks in writable quick-reel and prepared cache roots. This
/// preserves the separation from the original Python results even if the
/// isolated development directory is manually misconfigured.
fn checked_work_root(state: &AppState, subdir: &str) -> Result<PathBuf, ApiError> {
    ensure_write(state)?;
    let original = state
        .data_root
        .canonicalize()
        .map_err(|_| storage::bad_request("Недоступно рабочее хранилище"))?;
    let target = original.join(subdir);
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(storage::bad_request(
                "Рабочая папка не может быть символической ссылкой",
            ));
        }
    } else {
        fs::create_dir(&target)
            .map_err(|e| storage::internal(format!("Create working directory: {e}")))?;
    }
    let actual = target
        .canonicalize()
        .map_err(|_| storage::bad_request("Не удалось проверить рабочий каталог"))?;
    if actual == original || !actual.starts_with(&original) {
        return Err(storage::bad_request(
            "Рабочая директория выходит из изолированного хранилища",
        ));
    }
    Ok(actual)
}
fn checked_selections(state: &AppState) -> Result<PathBuf, ApiError> {
    let folder = checked_work_root(state, QUICK_ROOT)?;
    let target = folder.join("selections");
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(storage::bad_request("Папка выбора файлов является ссылкой"));
        }
    } else {
        fs::create_dir(&target)
            .map_err(|e| storage::internal(format!("Create selections: {e}")))?;
    }
    let real = target
        .canonicalize()
        .map_err(|_| storage::bad_request("Невозможно проверить папку файлов"))?;
    if !real.starts_with(&folder) || real == folder {
        return Err(storage::bad_request("Папка выбора файлов вне Quick Reel"));
    }
    Ok(real)
}
pub(crate) use volley_core::contracts::job_id as is_id;
fn ensure_write(state: &AppState) -> Result<(), ApiError> {
    if !state.writes_enabled {
        Err(storage::conflict(
            "Быстрый рилс доступен только в рабочем хранилище",
        ))
    } else {
        Ok(())
    }
}
fn selection_file(state: &AppState, id: &str) -> Result<PathBuf, ApiError> {
    if !is_id(id) {
        return Err(storage::bad_request("Неправильный ID выбранного видео"));
    }
    Ok(root(state).join("selections").join(format!("{id}.json")))
}
fn read_source(state: &AppState, id: &str) -> Result<Source, ApiError> {
    // Validate the full isolated path before following selection metadata.
    checked_selections(state)?;
    let file = selection_file(state, id)?;
    let meta = fs::symlink_metadata(&file)
        .map_err(|_| storage::bad_request("Видео не выбрано текущим окном выбора файлов"))?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_SELECTION_BYTES {
        return Err(storage::bad_request("Повреждены данные выбранного файла"));
    }
    let item: Source = serde_json::from_slice(
        &fs::read(file).map_err(|e| storage::internal(format!("Read selection: {e}")))?,
    )
    .map_err(|_| storage::bad_request("Повреждён файл выбора видео"))?;
    if item.id != id {
        return Err(storage::bad_request("ID выбранного видео не совпадает"));
    }
    verify_source(&item)?;
    Ok(item)
}
/// Resolve a selection created by the trusted native file picker.
pub(crate) fn picked_path(state: &AppState, id: &str) -> Result<PathBuf, ApiError> {
    let source = read_source(state, id)?;
    Ok(PathBuf::from(source.source))
}

pub async fn select_sources(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<SelectRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    ensure_write(&state)?;
    if request.paths.is_empty() || request.paths.len() > MAX_VIDEOS {
        return Err(storage::bad_request("Выберите от 1 до 30 видео"));
    }
    let state2 = state.clone();
    let sources = tokio::task::spawn_blocking(move || {
        let mut sources = Vec::new();
        let mut unique = HashSet::new();
        for input in &request.paths {
            let candidate = source_for(input)?;
            if !unique.insert(candidate.source.clone()) {
                return Err(storage::bad_request("Одно видео выбрано несколько раз"));
            }
            sources.push(candidate);
        }
        Ok::<_, ApiError>(sources)
    })
    .await
    .map_err(|e| storage::internal(format!("Quick Reel file selection: {e}")))??;
    checked_selections(&state2)?;
    let mut selected = Vec::new();
    for source in &sources {
        let file = selection_file(&state2, &source.id)?;
        storage::write_json_atomic(
            &file,
            &serde_json::to_value(source)
                .map_err(|e| storage::internal(format!("Serialize selection: {e}")))?,
        )?;
        selected.push(
            json!({"id":source.id,"name":source.display_name.as_deref().unwrap_or(&source.name),
            "size_gb":(source.size as f64/1e9*100.0).round()/100.0,
            "linked":true,"copied":false}),
        );
    }
    Ok(Json(json!({"videos":selected,"project_created":false})))
}

/// Native desktop explorer: original files are only linked by absolute path,
/// never uploaded or copied. The fixed PowerShell program has no user input.
const PICK_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$owner = New-Object System.Windows.Forms.Form
$owner.Text = 'Volleyball Studio'
$owner.TopMost = $true
$owner.ShowInTaskbar = $false
$owner.Opacity = 0
$owner.StartPosition = [System.Windows.Forms.FormStartPosition]::CenterScreen
$d = New-Object System.Windows.Forms.OpenFileDialog
$d.Title = 'Volleyball Studio — Выбор видео'
$d.Filter = 'Video files|*.mp4;*.mov;*.mkv;*.avi;*.webm;*.m4v;*.mts'
$d.Multiselect = $true
$d.CheckFileExists = $true
try {
    $owner.Show()
    $owner.Activate()
    if ($d.ShowDialog($owner) -eq [System.Windows.Forms.DialogResult]::OK) {
        [Console]::Out.WriteLine((ConvertTo-Json -InputObject @($d.FileNames) -Compress))
    } else {
        [Console]::Out.WriteLine('[]')
    }
} finally {
    $d.Dispose()
    $owner.Dispose()
}
"#;

/// PowerShell Unicode -EncodedCommand uses UTF-16LE base64 and avoids the
/// Windows/WSL shell quotation ambiguity for embedded GUI script strings.
/// This is a fixed checked-in command, NOT based on browser input.
fn powershell_command(script: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = script
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = *chunk.get(1).unwrap_or(&0);
        let c = *chunk.get(2).unwrap_or(&0);
        encoded.push(ALPHABET[(a >> 2) as usize] as char);
        encoded.push(ALPHABET[((a & 3) << 4 | b >> 4) as usize] as char);
        encoded.push(if chunk.len() > 1 {
            ALPHABET[((b & 15) << 2 | c >> 6) as usize] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            ALPHABET[(c & 63) as usize] as char
        } else {
            '='
        });
    }
    encoded
}
async fn desktop_paths(raw: &[String]) -> Result<Vec<String>, ApiError> {
    if raw.len() > MAX_VIDEOS {
        return Err(storage::bad_request("Выберите не более 30 видео"));
    }
    let mut paths = Vec::with_capacity(raw.len());
    for win in raw {
        if win.len() > 4096 || !win.contains(':') || win.contains('\0') {
            return Err(storage::bad_request("Неправильный путь из проводника"));
        }
        if cfg!(windows) {
            paths.push(win.clone());
            continue;
        }
        // WSL starts the real Windows Explorer dialog, but Rust processes
        // the files through its Linux /mnt/<drive>/ pathname.
        let conversion = tokio::process::Command::new("wslpath")
            .args(["-u", win])
            .output()
            .await
            .map_err(|_| storage::bad_request("WSL path translation unavailable"))?;
        if !conversion.status.success() || conversion.stdout.len() > 4096 {
            return Err(storage::bad_request("Windows path cannot be used by WSL"));
        }
        let linux = String::from_utf8(conversion.stdout)
            .map_err(|_| storage::bad_request("Invalid WSL pathname encoding"))?;
        paths.push(linux.trim_end_matches(['\r', '\n']).to_owned());
    }
    Ok(paths)
}
fn desktop_picker_executable() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let executable = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "SystemRoot is missing or invalid"))?
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    #[cfg(not(windows))]
    let executable = PathBuf::from("/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe");
    if !executable.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Windows PowerShell executable is missing",
        ));
    }
    Ok(executable)
}

#[cfg(target_os = "linux")]
fn linux_picker_paths(raw: &str, separator: char) -> Result<Vec<String>, ApiError> {
    let output = raw.strip_suffix('\n').unwrap_or(raw);
    if output.is_empty() {
        return Ok(Vec::new());
    }
    let paths = output
        .split(separator)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if paths.len() > MAX_VIDEOS
        || paths
            .iter()
            .any(|path| path.len() > 4096 || path.contains('\0') || !Path::new(path).is_absolute())
    {
        return Err(storage::bad_request(
            "Некорректные пути из проводника Linux",
        ));
    }
    Ok(paths)
}

#[cfg(target_os = "linux")]
fn linux_picker_command() -> Option<(tokio::process::Command, char)> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let kde = desktop.to_ascii_lowercase().contains("kde");
    let tools = if kde {
        ["kdialog", "zenity"]
    } else {
        ["zenity", "kdialog"]
    };
    let path = std::env::var_os("PATH")?;
    for name in tools {
        let Some(executable) = std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_absolute() && candidate.is_file())
        else {
            continue;
        };
        let mut command = tokio::process::Command::new(executable);
        if name == "zenity" {
            command.args([
                "--file-selection",
                "--multiple",
                "--separator=\u{1f}",
                "--title=Volleyball Studio — Выбор видео",
                "--file-filter=Видео | *.mp4 *.mov *.mkv *.avi *.webm *.m4v *.mts",
            ]);
            return Some((command, '\u{1f}'));
        }
        command.args([
            "--title",
            "Volleyball Studio — Выбор видео",
            "--getopenfilename",
            ".",
            "Video files (*.mp4 *.mov *.mkv *.avi *.webm *.m4v *.mts)",
            "--multiple",
            "--separate-output",
        ]);
        return Some((command, '\n'));
    }
    None
}

pub async fn native_pick(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    ensure_write(&state)?;
    #[cfg(target_os = "linux")]
    let native_linux = linux_picker_command();
    #[cfg(not(target_os = "linux"))]
    let native_linux: Option<(tokio::process::Command, char)> = None;
    let (mut program, separator) = if let Some((program, separator)) = native_linux {
        (program, Some(separator))
    } else {
        let executable = desktop_picker_executable().map_err(|error| {
            eprintln!("Desktop file picker: {error}");
            storage::bad_request(
                "Системный проводник недоступен. Используйте перетаскивание файлов.",
            )
        })?;
        let mut program = tokio::process::Command::new(executable);
        let command = powershell_command(PICK_SCRIPT);
        program.args(["-NoLogo", "-NoProfile", "-STA", "-EncodedCommand", &command]);
        (program, None)
    };
    program.kill_on_drop(true);
    let result = tokio::time::timeout(Duration::from_secs(240), program.output())
        .await
        .map_err(|_| storage::bad_request("Окно выбора файлов закрыто по тайм-ауту"))?
        .map_err(|_| {
            storage::bad_request(
                "Системный проводник недоступен. Используйте перетаскивание файлов.",
            )
        })?;
    if separator.is_some() && result.status.code() == Some(1) {
        return Ok(Json(
            json!({"videos":[],"cancelled":true,"project_created":false}),
        ));
    }
    if !result.status.success() || result.stdout.len() > 128 * 1024 {
        return Err(storage::bad_request(
            "Не удалось открыть системный проводник",
        ));
    }
    #[cfg(target_os = "linux")]
    let files = if let Some(separator) = separator {
        let text = std::str::from_utf8(&result.stdout)
            .map_err(|_| storage::bad_request("Некорректная кодировка пути"))?;
        linux_picker_paths(text, separator)?
    } else {
        let windows: Vec<String> = serde_json::from_slice(&result.stdout)
            .map_err(|_| storage::bad_request("Некорректный ответ проводника Windows"))?;
        desktop_paths(&windows).await?
    };
    #[cfg(not(target_os = "linux"))]
    let files = {
        let windows: Vec<String> = serde_json::from_slice(&result.stdout)
            .map_err(|_| storage::bad_request("Некорректный ответ проводника Windows"))?;
        desktop_paths(&windows).await?
    };
    if files.is_empty() {
        return Ok(Json(
            json!({"videos":[],"cancelled":true,"project_created":false}),
        ));
    }
    let paths = files;
    select_sources(State(state), headers, Json(SelectRequest { paths })).await
}

/// Browser drag-and-drop has no privileged filesystem path. Copy only such
/// explicitly dropped videos, streaming to a size-bounded isolated root.
/// A desktop picker must be preferred for large recordings to avoid copies.
pub async fn upload_source(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> ApiResult<Value> {
    use tokio::io::AsyncWriteExt;
    storage::validate_origin(&headers)?;
    ensure_write(&state)?;
    let mut file = multipart
        .next_field()
        .await
        .map_err(|_| storage::bad_request("Повреждена загрузка видео"))?
        .ok_or_else(|| storage::bad_request("Нет загружаемого видео"))?;
    if file.name() != Some("file") {
        return Err(storage::bad_request("Ожидалось поле file"));
    }
    let display = file.file_name().unwrap_or("").to_owned();
    storage::video_name(&display)?;
    if display.len() > 255 {
        return Err(storage::bad_request("Слишком длинное имя видео"));
    }
    let ext = Path::new(&display)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let base = checked_work_root(&state, QUICK_ROOT)?;
    let dir = base.join("uploads");
    if let Ok(meta) = fs::symlink_metadata(&dir) {
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(storage::bad_request("Папка временных видео небезопасна"));
        }
    } else {
        fs::create_dir(&dir).map_err(|e| storage::internal(format!("Quick upload folder: {e}")))?;
    }
    let output_path = dir.join(format!("drop_{}.{}", Uuid::new_v4().simple(), ext));
    let mut partial = storage::PartialUpload::new(output_path.clone());
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&output_path)
        .await
        .map_err(|e| storage::internal(format!("Quick Reel temporary upload: {e}")))?;
    let result: Result<u64, ApiError> = async {
        let mut length = 0u64;
        while let Some(bytes) = file
            .chunk()
            .await
            .map_err(|_| storage::bad_request("Сбой получения видео"))?
        {
            length = length
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| storage::bad_request("Размер видео переполнен"))?;
            if length > MAX_BROWSER_UPLOAD {
                return Err(storage::bad_request("Загрузка ограничена 32 ГиБ."));
            }
            output
                .write_all(&bytes)
                .await
                .map_err(|e| storage::internal(format!("Video upload write: {e}")))?;
        }
        if length == 0 {
            return Err(storage::bad_request("Пустой видеофайл"));
        }
        output
            .flush()
            .await
            .map_err(|e| storage::internal(format!("Video upload flush: {e}")))?;
        output
            .sync_all()
            .await
            .map_err(|e| storage::internal(format!("Video upload sync: {e}")))?;
        Ok(length)
    }
    .await;
    drop(file);
    drop(output);
    if let Err(err) = result {
        let _ = tokio::fs::remove_file(&output_path).await;
        return Err(err);
    }
    if multipart
        .next_field()
        .await
        .map_err(|_| storage::bad_request("Ошибка окончания загрузки"))?
        .is_some()
    {
        let _ = tokio::fs::remove_file(&output_path).await;
        return Err(storage::bad_request("Загрузите один файл за запрос"));
    }
    let path = output_path.clone();
    let source = tokio::task::spawn_blocking(move || source_for(&path.to_string_lossy()))
        .await
        .map_err(|e| storage::internal(format!("Video probe task: {e}")))?;
    let mut source = match source {
        Ok(value) => value,
        Err(error) => {
            let _ = tokio::fs::remove_file(&output_path).await;
            return Err(error);
        }
    };
    source.display_name = Some(display.clone());
    let saved = (|| -> Result<Value, ApiError> {
        checked_selections(&state)?;
        storage::write_json_atomic(
            &selection_file(&state, &source.id)?,
            &serde_json::to_value(&source)
                .map_err(|e| storage::internal(format!("Quick selection encoding: {e}")))?,
        )?;
        Ok(json!({"videos":[{
            "id":source.id,"name":display,"size_gb":(source.size as f64/1e9*100.0).round()/100.0,
            "linked":false,"copied":true
        }],"project_created":false}))
    })();
    if saved.is_err() {
        let _ = tokio::fs::remove_file(&output_path).await;
    }
    let saved = saved?;
    partial.disarm();
    Ok(Json(saved))
}

const RESULTS_ROOT: &str = "quick_reel_results";

fn results_root(state: &AppState) -> PathBuf {
    state.data_root.join(RESULTS_ROOT)
}

fn run_folder(state: &AppState, id: &str) -> Result<PathBuf, ApiError> {
    if !is_id(id) {
        return Err(storage::bad_request("Invalid Quick Reel ID"));
    }
    for base in [results_root(state), root(state)] {
        match fs::symlink_metadata(&base) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => return Err(storage::bad_request("Unsafe Quick Reel storage")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(storage::internal(format!("Quick Reel storage: {error}"))),
        }
        let folder = base.join(id);
        match fs::symlink_metadata(&folder) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                let actual = folder
                    .canonicalize()
                    .map_err(|e| storage::internal(format!("Quick Reel folder: {e}")))?;
                let parent = state
                    .data_root
                    .canonicalize()
                    .map_err(|e| storage::internal(format!("Quick Reel root: {e}")))?;
                if actual
                    != parent
                        .join(
                            base.file_name().ok_or_else(|| {
                                storage::bad_request("Invalid Quick Reel storage")
                            })?,
                        )
                        .join(id)
                {
                    return Err(storage::bad_request("Unsafe Quick Reel folder"));
                }
                return Ok(folder);
            }
            Ok(_) => return Err(storage::bad_request("Unsafe Quick Reel folder")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(storage::internal(format!("Quick Reel folder: {error}"))),
        }
    }
    Err(storage::not_found("Quick Reel run missing"))
}

/// Only the status-confirmed, original-media, AAC-verified MP4 for this UUID
/// is downloadable. No caller-provided filename/path is ever opened.
fn completed_quick_media(state: &AppState, id: &str) -> Result<PathBuf, ApiError> {
    let folder = run_folder(state, id)?;
    let directory =
        fs::symlink_metadata(&folder).map_err(|_| storage::not_found("Quick Reel run missing"))?;
    if directory.file_type().is_symlink() || !directory.is_dir() {
        return Err(storage::bad_request("Quick Reel run folder is unsafe"));
    }
    let receipt_file = folder.join("result.json");
    let receipt_stat = fs::symlink_metadata(&receipt_file)
        .map_err(|_| storage::not_found("Quick Reel receipt missing"))?;
    if receipt_stat.file_type().is_symlink()
        || !receipt_stat.is_file()
        || receipt_stat.len() > 128 * 1024
    {
        return Err(storage::bad_request("Quick Reel receipt is unsafe"));
    }
    let status = status_in_folder(&folder, id)?;
    let receipt = storage::read_json(&receipt_file)?
        .ok_or_else(|| storage::not_found("Quick Reel output not ready"))?;
    let expected = status["output"]["size_bytes"]
        .as_u64()
        .filter(|n| *n >= 1024)
        .ok_or_else(|| storage::conflict("Quick Reel MP4 not published"))?;
    if status["status"] != "complete"
        || status["id"] != id
        || status["fresh_gpu_cpu"] != true
        || status["inference_cache_reuse"] != false
        || !matches!(
            receipt["schema"].as_str(),
            Some(
                "volley-native-quick-reel/2"
                    | "volley-native-quick-reel/3"
                    | "volley-native-quick-reel/4"
                    | "volley-native-quick-reel/5"
            )
        )
        || (matches!(
            receipt["schema"].as_str(),
            Some("volley-native-quick-reel/4" | "volley-native-quick-reel/5")
        ) && (receipt["layout"] != status["layout"]
            || receipt["output"]["layout"] != receipt["layout"]))
        || receipt["id"] != id
        || receipt["project_created"] != false
        || receipt["source_type"] != "fresh_native_gpu_cpu"
        || receipt["output"]["file"] != "quick_reel.mp4"
        || receipt["output"]["size_bytes"].as_u64() != Some(expected)
        || receipt["output"]["native_original_clips_verified"] != true
        || receipt["output"]["mp4_quality"]["has_audio"] != true
    {
        return Err(storage::conflict(
            "Quick Reel completion evidence is inconsistent",
        ));
    }
    let file = folder.join("quick_reel.mp4");
    let meta =
        fs::symlink_metadata(&file).map_err(|_| storage::not_found("Quick Reel MP4 not found"))?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() != expected {
        return Err(storage::conflict(
            "Quick Reel MP4 file differs from validated receipt",
        ));
    }
    Ok(file)
}
fn archive_completed(state: &AppState, id: &str) -> Result<(), ApiError> {
    let output = completed_quick_media(state, id)?;
    let folder = output
        .parent()
        .ok_or_else(|| storage::bad_request("Invalid Quick Reel folder"))?;
    if folder == results_root(state).join(id) {
        return Ok(());
    }
    let base = checked_work_root(state, RESULTS_ROOT)?;
    let expected = results_root(state)
        .canonicalize()
        .map_err(|e| storage::internal(format!("Quick Reel results root: {e}")))?;
    let parent = state
        .data_root
        .canonicalize()
        .map_err(|e| storage::internal(format!("Quick Reel data root: {e}")))?;
    if base != expected || base != parent.join(RESULTS_ROOT) {
        return Err(storage::bad_request("Unsafe Quick Reel results root"));
    }
    let target = base.join(id);
    if target.exists() {
        return Err(storage::conflict("Quick Reel result already exists"));
    }
    fs::rename(folder, target)
        .map_err(|e| storage::internal(format!("Archive Quick Reel: {e}")))?;
    Ok(())
}

pub(crate) fn recover_completed(state: &AppState) {
    if !state.writes_enabled || !root(state).is_dir() {
        return;
    }
    let Ok(base) = checked_work_root(state, QUICK_ROOT) else {
        return;
    };
    let lockpath = base.join(".active.lock");
    if fs::symlink_metadata(&lockpath).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return;
    }
    let Ok(lock) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lockpath)
    else {
        return;
    };
    if lock.try_lock_exclusive().is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if is_id(&id) && completed_quick_media(state, &id).is_ok() {
            if let Err(error) = archive_completed(state, &id) {
                eprintln!("Preserving Quick Reel {id}: {error:?}");
            }
        }
    }
}

pub(crate) fn list_completed(state: &AppState) -> Vec<Value> {
    let mut ids = HashSet::new();
    for base in [results_root(state), root(state)] {
        if let Ok(entries) = fs::read_dir(base) {
            ids.extend(entries.flatten().filter_map(|entry| {
                let id = entry.file_name().into_string().ok()?;
                is_id(&id).then_some(id)
            }));
        }
    }
    ids.into_iter()
        .filter_map(|id| {
            let path = completed_quick_media(state, &id).ok()?;
            let status = status_in_folder(path.parent()?, &id).ok()?;
            let stat = path.metadata().ok()?;
            let created_at = stat
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs();
            let url = format!("/api/quick-reel/native/media?id={id}");
            Some(json!({
                "kind":"quick_reel","id":id,"name":"quick_reel.mp4",
                "label":"Быстрый рилс","project_id":null,"project_name":"Быстрые рилсы",
                "created_at":created_at,"duration_sec":status["output"]["duration_sec"],
                "layout":status["output"]["layout"],"mp4_quality":status["output"]["mp4_quality"],
                "size_mb":((stat.len() as f64 / 1024.0 / 1024.0)*10.0).round()/10.0,
                "url":url,"download_url":url,"music":true
            }))
        })
        .collect()
}

pub(crate) async fn delete_completed(state: &AppState, id: &str) -> ApiResult<Value> {
    ensure_write(state)?;
    let active = state.quick_reel.current.lock().await;
    if active.as_ref().is_some_and(|job| job.id == id) {
        return Err(storage::conflict("Дождитесь завершения быстрого рилса"));
    }
    let output = completed_quick_media(state, id)?;
    let folder = output
        .parent()
        .ok_or_else(|| storage::bad_request("Invalid Quick Reel folder"))?;
    fs::remove_dir_all(folder).map_err(|e| storage::internal(format!("Delete Quick Reel: {e}")))?;
    Ok(Json(json!({"deleted":true,"job_id":id})))
}

pub async fn media(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StatusQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    ensure_write(&state)?;
    let id = query
        .id
        .ok_or_else(|| storage::bad_request("Quick Reel ID required"))?;
    let _publication = state.quick_reel.current.lock().await;
    let reading = state.clone();
    let path = tokio::task::spawn_blocking(move || completed_quick_media(&reading, &id))
        .await
        .map_err(|e| storage::internal(format!("Quick MP4 lookup: {e}")))??;
    let mut response = crate::playback::serve_mp4(path, &headers).await?;
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        "attachment; filename=\"quick_reel.mp4\""
            .parse()
            .expect("Fixed filename header"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("Fixed cache header"),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        "nosniff".parse().expect("Fixed MIME header"),
    );
    Ok(response)
}
/// Clear only this browser's explicitly selected tokens. Linked originals
/// are NEVER deleted, even if the user clicks clear. Dropped copies are
/// removed only from the isolated Quick Reel uploads directory and only
/// while no server instance is processing a reel.
pub async fn release_sources(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ReleaseRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    ensure_write(&state)?;
    if request.selection_ids.len() > MAX_VIDEOS
        || request.selection_ids.iter().any(|id| !is_id(id))
        || request.selection_ids.iter().collect::<HashSet<_>>().len() != request.selection_ids.len()
    {
        return Err(storage::bad_request("Invalid Quick Reel selection tokens"));
    }
    let current = state.quick_reel.current.lock().await;
    if current.is_some() {
        return Err(storage::conflict("Quick Reel is still active"));
    }
    let base = checked_work_root(&state, QUICK_ROOT)?;
    let lockpath = base.join(".active.lock");
    if fs::symlink_metadata(&lockpath).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(storage::bad_request("Unsafe Quick Reel active lock"));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lockpath)
        .map_err(|e| storage::internal(format!("Quick lock: {e}")))?;
    file.try_lock_exclusive()
        .map_err(|_| storage::conflict("Quick Reel is active on another server"))?;
    let upload_root = base.join("uploads");
    let mut removed = 0usize;
    for id in &request.selection_ids {
        let item = read_source(&state, id)?;
        let selected = selection_file(&state, id)?;
        fs::remove_file(selected)
            .map_err(|e| storage::internal(format!("Clear Quick selection: {e}")))?;
        if item.display_name.is_some() {
            let path = Path::new(&item.source);
            if path.parent() == Some(upload_root.as_path())
                && path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.starts_with("drop_"))
            {
                fs::remove_file(path)
                    .map_err(|e| storage::internal(format!("Remove temporary video: {e}")))?;
            }
        }
        removed += 1;
    }
    Ok(Json(json!({"released":removed,"project_created":false})))
}
fn audio_for(state: &AppState, filename: &str) -> Result<(String, f64), ApiError> {
    if filename.is_empty()
        || filename.len() > 200
        || filename.contains(['/', '\\', '\0'])
        || Path::new(filename).file_name().and_then(|s| s.to_str()) != Some(filename)
    {
        return Err(storage::bad_request(
            "Укажите музыкальный файл, загруженный в студию",
        ));
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "mp3" | "wav" | "m4a" | "flac" | "aac" | "ogg" | "opus"
    ) {
        return Err(storage::bad_request("Неподдерживаемый формат музыки"));
    }
    let parent = state
        .data_root
        .join("uploads/music")
        .canonicalize()
        .map_err(|_| storage::bad_request("Сначала загрузите музыкальный трек"))?;
    let audio = parent
        .join(filename)
        .canonicalize()
        .map_err(|_| storage::bad_request("Музыкальный трек не найден"))?;
    if !audio.starts_with(&parent) || !audio.is_file() {
        return Err(storage::bad_request(
            "Музыкальный файл вне рабочего хранилища",
        ));
    }
    let metadata = audio
        .metadata()
        .map_err(|_| storage::bad_request("Музыкальный файл недоступен"))?;
    if metadata.len() == 0 || metadata.len() > 256 * 1024 * 1024 {
        return Err(storage::bad_request("Музыкальный трек слишком большой"));
    }
    let probe = volley_media::ffprobe(&audio).map_err(storage::bad_request)?;
    if !probe["streams"].as_array().is_some_and(|streams| {
        streams
            .iter()
            .any(|s| s["codec_type"].as_str() == Some("audio"))
    }) {
        return Err(storage::bad_request("В файле нет аудиодорожки"));
    }
    let duration = probe["format"]["duration"]
        .as_f64()
        .or_else(|| {
            probe["format"]["duration"]
                .as_str()
                .and_then(|s| s.parse().ok())
        })
        .ok_or_else(|| storage::bad_request("Не удалось прочитать длительность музыки"))?;
    if !duration.is_finite() || !(10.0..=600.0).contains(&duration) {
        return Err(storage::bad_request("Музыка должна длиться 10–600 секунд"));
    }
    Ok((
        audio.to_string_lossy().into_owned(),
        (duration * 1000.0).round() / 1000.0,
    ))
}
fn default_analysis(layout: QuickReelLayout) -> Value {
    json!({
        "schema":"volley-quick-reel-defaults/4",
        "inference_cache_reuse":false,
        "model_ball":"VballNetV4c",
        "ball_backend":"onnx-cuda",
        "gpu_memory_limit_mb":0,
        "beach_volleyball":true,
        "automatic_court_calibration":true,"no_court_fallback":false,
        "cpu_golden_profile":"canonical_shared_primary_rallies",
        "rally_selection_strategy":"longest_first",
        "montage_mode":"montage",
        "follow_ball":layout == QuickReelLayout::VerticalFollow,
        "layout":layout,
        "soundtrack_volume_percent":40
    })
}
fn checked_request(state: &AppState, input: StartRequest) -> Result<PreparedRun, ApiError> {
    ensure_write(state)?;
    if input.selection_ids.is_empty()
        || input.selection_ids.len() > MAX_VIDEOS
        || input.selection_ids.iter().collect::<HashSet<_>>().len() != input.selection_ids.len()
    {
        return Err(storage::bad_request(
            "Выберите от 1 до 30 разных видео для рилса",
        ));
    }
    checked_work_root(state, "prepared")?;
    checked_selections(state)?;
    let mut sources = Vec::new();
    let mut paths = HashSet::new();
    let mut plans = Vec::new();
    for id in &input.selection_ids {
        let src = read_source(state, id)?;
        let source = verify_source(&src)?;
        if !paths.insert(source.clone()) {
            return Err(storage::bad_request(
                "Один исходный видеофайл выбран дважды",
            ));
        }
        plans.push(
            PreparationPlan::new(&source, &state.data_root, None)
                .and_then(PreparationPlan::bind_source)
                .map(PreparationPlan::read_original)
                .map_err(storage::bad_request)?,
        );
        sources.push(src);
    }
    let (audio, audio_duration) = audio_for(state, &input.audio_file)?;
    let id = Uuid::new_v4().simple().to_string();
    let root = root(state).join(&id);
    Ok(PreparedRun {
        id,
        sources,
        plans,
        audio,
        audio_duration,
        layout: input.layout,
        root,
    })
}
fn status_file(run: &PreparedRun) -> PathBuf {
    run.root.join("status.json")
}
fn running_json(
    run: &PreparedRun,
    state: &str,
    stage: &str,
    index: u8,
    percent: f64,
    videos: &[Value],
    error: Option<&str>,
) -> Value {
    json!({
        "id":run.id,
        "status":state,
        "stage":stage,
        "stage_index":index,
        "stage_total":4,
        "progress":(percent*100.0).round()/100.0,
        "videos":videos,
        "error":error,
        "music_duration":run.audio_duration,
        "layout":run.layout,
        "native_inference_available":true,
        "default_analysis":true,
        "output":Value::Null
    })
}
fn save_status(run: &PreparedRun, value: &Value) -> Result<(), ApiError> {
    storage::write_json_atomic(&status_file(run), value)
}
fn planned_request(run: &PreparedRun) -> Value {
    json!({
        "schema":"volley-rust-quick-reel/1",
        "id":run.id,
        "videos":run.sources,
        "audio_path":run.audio,
        "duration":run.audio_duration,
        "default_analysis":true,
        "layout":run.layout,
        "defaults":default_analysis(run.layout),
        "inference_cache_reuse":false,
        "analysis_cache_salt":run.id,
        "state":"preparing",
        "note":"Preparation only may reuse media; fresh CUDA VBallNet, Ball Stabilizer, primary Rally Detector and soundtrack-length montage follow per run."
    })
}
fn latest(state: &AppState) -> Result<Option<String>, ApiError> {
    let path = root(state).join("latest.json");
    let doc = storage::read_json(&path)?;
    let id = doc.as_ref().and_then(|v| v["id"].as_str());
    match id {
        None => Ok(None),
        Some(id) if is_id(id) => Ok(Some(id.to_owned())),
        Some(_) => Err(storage::bad_request("Повреждён latest.json быстрого рилса")),
    }
}
fn prune_scratch(state: &AppState, keep: &str) {
    // Only scratch dirs with exact generated UUIDs. Do not touch the
    // prepared cache, user media or output outside the private Quick Reel root.
    let Ok(entries) = fs::read_dir(root(state)) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name == keep || !is_id(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        if entry.path().join("quick_reel.mp4").exists() {
            if let Err(error) = archive_completed(state, &name) {
                eprintln!("Preserving Quick Reel {name}: {error:?}");
            }
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

/// Under the exclusive Quick Reel start lock, collect ONLY stale browser
/// copies and their matching selection tokens. Never remove originals,
/// cached prepared videos, the active run's uploads, recently selected files,
/// or anything outside the isolated quick_reels/uploads directory.
fn prune_stale_browser_uploads(state: &AppState, run: &PreparedRun) {
    let base = root(state);
    let uploads = base.join("uploads");
    let selections = base.join("selections");
    if [&base, &uploads, &selections].iter().any(|dir| {
        !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
    }) {
        return;
    }
    let Ok(cutoff) = fs::metadata(run.root.join("request.json")).and_then(|m| m.modified()) else {
        return;
    };
    let Ok(entries) = fs::read_dir(&selections) else {
        return;
    };
    for entry in entries.flatten() {
        let selection_file = entry.path();
        let Some(id) = selection_file.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !is_id(id) || selection_file.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&selection_file) else {
            continue;
        };
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.len() > MAX_SELECTION_BYTES
            || !meta.modified().is_ok_and(|time| time < cutoff)
            || run.sources.iter().any(|source| source.id == id)
        {
            continue;
        }
        let Ok(bytes) = fs::read(&selection_file) else {
            continue;
        };
        let Ok(source) = serde_json::from_slice::<Source>(&bytes) else {
            continue;
        };
        if source.id != id || source.display_name.is_none() {
            continue; // Real user files selected by path must never be deleted.
        }
        let copied = Path::new(&source.source);
        let Some(name) = copied.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let valid_generated = name
            .strip_prefix("drop_")
            .and_then(|name| name.rsplit_once('.'))
            .is_some_and(|(uuid, ext)| {
                is_id(uuid)
                    && matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "mts"
                    )
            });
        if !valid_generated
            || copied.parent() != Some(uploads.as_path())
            || source.name != name
            || run
                .sources
                .iter()
                .any(|current| current.source == source.source)
        {
            continue;
        }
        let Ok(file_meta) = fs::symlink_metadata(copied) else {
            continue;
        };
        if file_meta.file_type().is_symlink()
            || !file_meta.is_file()
            || file_meta.len() != source.size
            || mtime(&file_meta).ok() != Some(source.mtime_ns)
            || !file_meta.modified().is_ok_and(|time| time < cutoff)
        {
            continue;
        }
        if fs::remove_file(copied).is_ok() {
            let _ = fs::remove_file(selection_file);
        }
    }
}

async fn perform(
    state: Arc<AppState>,
    run: PreparedRun,
    cancelled: watch::Receiver<bool>,
    _lock: File,
) {
    let mut videos = run
        .sources
        .iter()
        .map(|source| {
            json!({"video":source.display_name.as_deref().unwrap_or(&source.name),"state":"queued","progress":0.0,
            "prepared_reused":Value::Null,"preparation":"pending"})
        })
        .collect::<Vec<_>>();
    let total = run.sources.len();
    let mut status = running_json(&run, "running", "Подготовка видео", 1, 0.0, &videos, None);
    let _ = save_status(&run, &status);
    for (index, plan) in run.plans.iter().enumerate() {
        if *cancelled.borrow() {
            status = running_json(
                &run,
                "cancelled",
                "Обработка остановлена",
                1,
                15.0 * index as f64 / total as f64,
                &videos,
                None,
            );
            let _ = save_status(&run, &status);
            break;
        }
        // Reusing a compatible video is allowed. Inference must always be
        // NEW per Quick Reel id; CPU outputs are never imported.
        let already = preparation::reused_async(plan).await.unwrap_or(None);
        if already.is_some() {
            videos[index]["state"] = json!("ready");
            videos[index]["progress"] = json!(100.0);
            videos[index]["prepared_reused"] = json!(true);
            videos[index]["preparation"] = json!(if already == Some(PreparationReuse::Original) {
                "not_required"
            } else {
                "cached"
            });
        } else {
            videos[index]["state"] = json!("preparing");
            let progress = Arc::new(Mutex::new(preparation::Progress::queued()));
            let work = preparation::prepare_standalone(
                state.clone(),
                plan.clone(),
                cancelled.clone(),
                progress.clone(),
            );
            tokio::pin!(work);
            let outcome = loop {
                tokio::select! {
                    result=&mut work=>break result,
                    _=tokio::time::sleep(Duration::from_millis(600))=>{
                        let pct=progress.lock().await.progress;
                        videos[index]["progress"]=json!(pct);
                        let entire=15.0*(index as f64+pct/100.0)/total as f64;
                        status=running_json(&run,"running","Подготовка видео",1,
                            entire,&videos,None);
                        let _=save_status(&run,&status);
                    }
                }
            };
            if let Err(err) = outcome {
                let was_cancelled = err == "cancelled" || *cancelled.borrow();
                let label = if was_cancelled { "cancelled" } else { "failed" };
                videos[index]["state"] = json!(label);
                status = running_json(
                    &run,
                    label,
                    if was_cancelled {
                        "Обработка остановлена"
                    } else {
                        "Ошибка подготовки видео"
                    },
                    1,
                    15.0 * index as f64 / total as f64,
                    &videos,
                    (!was_cancelled).then_some(err.as_str()),
                );
                let _ = save_status(&run, &status);
                break;
            }
            videos[index]["state"] = json!("ready");
            videos[index]["progress"] = json!(100.0);
            videos[index]["prepared_reused"] = json!(false);
            videos[index]["preparation"] = json!("encoded");
        }
        // Never advance if the selected path was replaced while FFmpeg ran.
        if let Err(err) = verify_source(&run.sources[index]) {
            status = running_json(
                &run,
                "failed",
                "Исходное видео изменилось",
                1,
                15.0 * index as f64 / total as f64,
                &videos,
                Some(&format!("{err:?}")),
            );
            let _ = save_status(&run, &status);
            break;
        }
        let stage_progress = 15.0 * (index + 1) as f64 / total as f64;
        status = running_json(
            &run,
            "running",
            "Подготовка видео",
            1,
            stage_progress,
            &videos,
            None,
        );
        let _ = save_status(&run, &status);
    }
    if status["status"].as_str() == Some("running") {
        if *cancelled.borrow() {
            status = running_json(
                &run,
                "cancelled",
                "Остановлено после подготовки",
                1,
                status["progress"].as_f64().unwrap_or(0.0),
                &videos,
                None,
            );
        } else {
            match run_native_pipeline(&state, &run, videos.clone(), cancelled.clone()).await {
                Ok((output, video_status)) => {
                    videos = video_status;
                    status = running_json(
                        &run,
                        "complete",
                        "Quick Reel MP4 готов",
                        4,
                        100.0,
                        &videos,
                        None,
                    );
                    status["output"] = output;
                    status["inference_cache_reuse"] = json!(false);
                    status["fresh_gpu_cpu"] = json!(true);
                }
                Err(error) => {
                    // Keep last GPU/CPU stage and per-video provenance, even
                    // when an ONNX CUDA provider or model weight is missing.
                    let mut failed_stage = 2u8;
                    let mut failed_progress = 15.0;
                    if let Ok(Some(current)) = storage::read_json(&status_file(&run)) {
                        failed_stage = current["stage_index"]
                            .as_u64()
                            .and_then(|i| u8::try_from(i).ok())
                            .unwrap_or(2);
                        failed_progress = current["progress"].as_f64().unwrap_or(15.0);
                        if let Some(rows) = current["videos"].as_array() {
                            videos = rows.clone();
                        }
                    }
                    let was_cancelled = error == "cancelled" || *cancelled.borrow();
                    status = running_json(
                        &run,
                        if was_cancelled { "cancelled" } else { "failed" },
                        if was_cancelled {
                            "Quick Reel отменён"
                        } else {
                            "Не удалось выполнить нативный GPU/CPU/монтаж"
                        },
                        failed_stage,
                        failed_progress,
                        &videos,
                        (!was_cancelled).then_some(error.as_str()),
                    );
                    status["inference_cache_reuse"] = json!(false);
                    // An unsuccessful reel MUST NOT publish the MP4.
                    let _ = fs::remove_file(run.root.join("quick_reel.mp4"));
                }
            }
        }
        let _publication = state.quick_reel.current.lock().await;
        if save_status(&run, &status).is_ok() && status["status"] == "complete" {
            let archive_state = state.clone();
            let id = run.id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(error) = archive_completed(&archive_state, &id) {
                    eprintln!("Preserving Quick Reel {id}: {error:?}");
                }
            })
            .await;
        }
    }
    let mut current = state.quick_reel.current.lock().await;
    if current.as_ref().is_some_and(|entry| entry.id == run.id) {
        *current = None;
    }
}

pub async fn start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<StartRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    ensure_write(&state)?;
    let _admission = crate::studio_pipeline::admission_guard().await;
    if crate::studio_pipeline::has_active().await || state.full_inference.has_active().await {
        return Err(storage::conflict(
            "GPU занят анализом Studio или отдельной GPU-задачей",
        ));
    }
    // In-process single flight. The separate file lock also protects
    // multiple Rust servers that happen to share the same dev data root.
    let mut slot = state.quick_reel.current.lock().await;
    if slot.is_some() {
        return Err(storage::conflict(
            "Предыдущий быстрый рилс ещё обрабатывается",
        ));
    }
    let local = state.clone();
    let run = tokio::task::spawn_blocking(move || checked_request(&local, request))
        .await
        .map_err(|e| storage::internal(format!("Quick Reel request: {e}")))??;
    let base = checked_work_root(&state, QUICK_ROOT)?;
    let lockfile = base.join(".active.lock");
    if fs::symlink_metadata(&lockfile)
        .ok()
        .is_some_and(|m| m.file_type().is_symlink())
    {
        return Err(storage::bad_request("Quick Reel lock cannot be a symlink"));
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lockfile)
        .map_err(|e| storage::internal(format!("Quick Reel lock file: {e}")))?;
    match lock.try_lock_exclusive() {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            return Err(storage::conflict(
                "Другой процесс студии уже выполняет быстрый рилс",
            ))
        }
        Err(e) => return Err(storage::internal(format!("Quick Reel lock: {e}"))),
    }
    fs::create_dir(&run.root).map_err(|e| storage::internal(format!("Quick Reel folder: {e}")))?;
    storage::write_json_atomic(&run.root.join("request.json"), &planned_request(&run))?;
    let videos = run
        .sources
        .iter()
        .map(|row| json!({"video":row.display_name.as_deref().unwrap_or(&row.name),"state":"queued","progress":0}))
        .collect::<Vec<_>>();
    save_status(
        &run,
        &running_json(&run, "queued", "Ожидание подготовки", 0, 0.0, &videos, None),
    )?;
    // Publish latest only after a valid durable request and queued status
    // exist. Never delete a previous latest on a failed start request.
    storage::write_json_atomic(&base.join("latest.json"), &json!({"id":run.id}))?;
    // Scratch reclamation can delete gigabyte directories; never do it on a
    // tokio worker while the start request is being served.
    let prune_state = state.clone();
    let prune_run = run.clone();
    let _ = tokio::task::spawn_blocking(move || {
        prune_scratch(&prune_state, &prune_run.id);
        prune_stale_browser_uploads(&prune_state, &prune_run);
    })
    .await;
    let id = run.id.clone();
    let layout = run.layout;
    let (tx, rx) = watch::channel(false);
    *slot = Some(Running {
        id: id.clone(),
        cancel: tx,
    });
    tokio::spawn(perform(state.clone(), run, rx, lock));
    Ok(Json(
        json!({"id":id,"status":"queued","stage_total":4,"layout":layout,
        "default_analysis":true,"inference_cache_reuse":false,
        "project_created":false,"native_gpu_inference_available":true}),
    ))
}

fn status_for(state: &AppState, id: &str) -> Result<Value, ApiError> {
    if !is_id(id) {
        return Err(storage::bad_request("Некорректный идентификатор рилса"));
    }
    status_in_folder(&run_folder(state, id)?, id)
}

fn status_in_folder(folder: &Path, id: &str) -> Result<Value, ApiError> {
    let path = folder.join("status.json");
    let meta =
        fs::symlink_metadata(&path).map_err(|_| storage::not_found("Быстрый рилс не найден"))?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 128 * 1024 {
        return Err(storage::bad_request("Повреждён статус быстрого рилса"));
    }
    let status = storage::read_json(&path)?
        .ok_or_else(|| storage::not_found("Статус быстрого рилса недоступен"))?;
    if status["id"].as_str() != Some(id) {
        return Err(storage::bad_request("Статус относится к другому рилсу"));
    }
    Ok(status)
}
fn elapsed_seconds(folder: &Path, active: bool) -> Option<f64> {
    let modified = |name: &str| {
        let meta = fs::symlink_metadata(folder.join(name)).ok()?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return None;
        }
        meta.modified().ok()
    };
    let start = modified("request.json")?;
    let end = if active {
        std::time::SystemTime::now()
    } else {
        modified("status.json")?
    };
    Some(end.duration_since(start).ok()?.as_secs_f64())
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StatusQuery>,
) -> ApiResult<Value> {
    ensure_write(&state)?;
    let publication = state.quick_reel.current.lock().await;
    let latest_requested = query.id.is_none();
    let id = match query.id {
        Some(id) if is_id(&id) => Some(id),
        Some(_) => return Err(storage::bad_request("Неправильный id быстрого рилса")),
        None => latest(&state)?,
    };
    let Some(id) = id else {
        return Ok(Json(json!({"status":"idle","stage_total":4})));
    };
    let mut result = match status_for(&state, &id) {
        Ok(value) => value,
        Err(error) if latest_requested && error.0 == axum::http::StatusCode::NOT_FOUND => {
            return Ok(Json(json!({"status":"idle","stage_total":4})));
        }
        Err(error) => return Err(error),
    };
    if result["status"] == "complete" {
        if let Err(error) = completed_quick_media(&state, &id) {
            if error.0 == axum::http::StatusCode::NOT_FOUND {
                return Ok(Json(json!({"status":"idle","stage_total":4})));
            }
            return Err(error);
        }
    }
    if matches!(result["status"].as_str(), Some("queued" | "running"))
        && publication.as_ref().is_none_or(|job| job.id != id)
    {
        // A crashed Rust process must never leave a spinner forever.
        // Other processes sharing the isolated root are protected by
        // the active lock; do not falsely mark their run interrupted.
        let lockpath = root(&state).join(".active.lock");
        let cross_process_busy = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lockpath)
            .ok()
            .is_some_and(|file| file.try_lock_exclusive().is_err());
        if !cross_process_busy {
            result["status"] = json!("interrupted");
            result["stage"] = json!("Запуск прерван остановкой студии");
            result["error"] = json!(
                "Подготовку нужно запустить заново; старые GPU-результаты использовать нельзя."
            );
        }
    }
    let active = matches!(result["status"].as_str(), Some("queued" | "running"));
    result["elapsed_sec"] = json!(elapsed_seconds(&run_folder(&state, &id)?, active));
    Ok(Json(result))
}
pub async fn cancel(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<CancelRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    ensure_write(&state)?;
    if !is_id(&request.id) {
        return Err(storage::bad_request("Неправильный идентификатор рилса"));
    }
    let current = state.quick_reel.current.lock().await;
    let job = current
        .as_ref()
        .ok_or_else(|| storage::conflict("Сейчас нет активной обработки быстрого рилса"))?;
    if job.id != request.id {
        return Err(storage::not_found("Этот рилс не выполняется"));
    }
    let accepted = job.cancel.send(true).is_ok();
    Ok(Json(json!({"id":request.id,"cancel_requested":accepted})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_rally_priority_is_duration_and_last_clip_fits_soundtrack() {
        let entry = |video: &str, frames: u64| RankedRally {
            video: video.into(),
            ball_job_id: "a".repeat(32),
            start: 50,
            end: 50 + frames - 1,
        };
        let selected = best_quick_rallies(
            vec![
                entry("short.mp4", 90),
                entry("longest.mp4", 450),
                entry("medium.mp4", 240),
            ],
            600,
        );
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].video, "longest.mp4");
        assert_eq!(selected[0].end, 499);
        assert_eq!(selected[1].video, "medium.mp4");
        assert_eq!(selected[1].end, 199);
        let short = best_quick_rallies(vec![entry("only.mp4", 90)], 600);
        assert_eq!(short[0].end, 139);
        assert!(best_quick_rallies(vec![], 600).is_empty());
        assert!(best_quick_rallies(vec![entry("only.mp4", 90)], 0).is_empty());
    }

    fn fixture_state(root: &Path) -> AppState {
        let repository_root = root.join("original_repo");
        let data_root = root.join("sandbox");
        fs::create_dir_all(&repository_root).unwrap();
        fs::create_dir_all(&data_root).unwrap();
        AppState {
            repository_root,
            data_root,
            writes_enabled: true,
            montage: montage::MontageManager::new(),
            preparation: preparation::PreparationManager::new(),
            preview_limit: tokio::sync::Semaphore::new(1),
            touch_limit: tokio::sync::Semaphore::new(1),
            continuity_limit: tokio::sync::Semaphore::new(1),
            reid_limit: tokio::sync::Semaphore::new(1),
            identity_limit: tokio::sync::Semaphore::new(1),
            statistics_limit: tokio::sync::Semaphore::new(1),
            marks_limit: tokio::sync::Semaphore::new(1),
            quick_reel: QuickReelManager::new(),
            inference_limit: tokio::sync::Semaphore::new(1),
            full_inference: inference_full::FullInferenceManager::new(),
        }
    }
    #[test]
    fn elapsed_time_uses_persisted_request_and_terminal_status() {
        let temp = std::env::temp_dir().join(format!("quick-elapsed-{}", Uuid::new_v4()));
        fs::create_dir(&temp).unwrap();
        assert_eq!(elapsed_seconds(&temp, false), None);
        let start = std::time::SystemTime::now() - Duration::from_secs(125);
        let request = File::create(temp.join("request.json")).unwrap();
        request.set_modified(start).unwrap();
        let status = File::create(temp.join("status.json")).unwrap();
        status
            .set_modified(start + Duration::from_secs(65))
            .unwrap();
        assert_eq!(elapsed_seconds(&temp, false), Some(65.0));
        assert!(elapsed_seconds(&temp, true).unwrap() >= 125.0);
        drop(request);
        drop(status);
        fs::remove_dir_all(&temp).unwrap();
    }
    #[test]
    fn new_reel_collects_only_stale_browser_upload_copies() {
        let temp = std::env::temp_dir().join(format!("quick-prune-{}", Uuid::new_v4()));
        let state = fixture_state(&temp);
        let selection_dir = checked_selections(&state).unwrap();
        let uploads = state.data_root.join(QUICK_ROOT).join("uploads");
        fs::create_dir(&uploads).unwrap();
        let source_for_test = |id: String, path: &Path, linked: bool| {
            let meta = fs::metadata(path).unwrap();
            Source {
                id,
                name: path.file_name().unwrap().to_string_lossy().into_owned(),
                source: path.to_string_lossy().into_owned(),
                size: meta.len(),
                mtime_ns: mtime(&meta).unwrap(),
                display_name: (!linked).then(|| "match.mp4".to_owned()),
            }
        };
        let old_id = Uuid::new_v4().simple().to_string();
        let current_id = Uuid::new_v4().simple().to_string();
        let linked_id = Uuid::new_v4().simple().to_string();
        let late_id = Uuid::new_v4().simple().to_string();
        let old = uploads.join(format!("drop_{}.mp4", Uuid::new_v4().simple()));
        let current = uploads.join(format!("drop_{}.mp4", Uuid::new_v4().simple()));
        let original = temp.join("original.mp4");
        fs::write(&old, b"old").unwrap();
        fs::write(&current, b"current").unwrap();
        fs::write(&original, b"original-user-media").unwrap();
        let old_source = source_for_test(old_id, &old, false);
        let current_source = source_for_test(current_id, &current, false);
        let original_source = source_for_test(linked_id, &original, true);
        for item in [&old_source, &current_source, &original_source] {
            storage::write_json_atomic(
                &selection_dir.join(format!("{}.json", item.id)),
                &serde_json::to_value(item).unwrap(),
            )
            .unwrap();
        }
        // A later selection is intentionally not eligible for garbage collection
        // while another browser tab is still uploading or preparing the next run.
        std::thread::sleep(Duration::from_millis(35));
        let run_id = Uuid::new_v4().simple().to_string();
        let run_folder = state.data_root.join(QUICK_ROOT).join(&run_id);
        fs::create_dir(&run_folder).unwrap();
        let run = PreparedRun {
            id: run_id,
            sources: vec![current_source.clone()],
            plans: vec![],
            audio: String::new(),
            audio_duration: 0.0,
            layout: QuickReelLayout::default(),
            root: run_folder,
        };
        storage::write_json_atomic(&run.root.join("request.json"), &json!({"id": run.id})).unwrap();
        std::thread::sleep(Duration::from_millis(35));
        let late = uploads.join(format!("drop_{}.mp4", Uuid::new_v4().simple()));
        fs::write(&late, b"newly-selected").unwrap();
        let late_source = source_for_test(late_id, &late, false);
        storage::write_json_atomic(
            &selection_dir.join(format!("{}.json", late_source.id)),
            &serde_json::to_value(&late_source).unwrap(),
        )
        .unwrap();
        prune_stale_browser_uploads(&state, &run);
        assert!(!old.exists(), "Previous upload must be reclaimed");
        assert!(!selection_dir
            .join(format!("{}.json", old_source.id))
            .exists());
        assert!(current.exists(), "Active run's video must be preserved");
        assert!(selection_dir
            .join(format!("{}.json", current_source.id))
            .exists());
        assert!(original.exists(), "Linked original must never be removed");
        assert!(selection_dir
            .join(format!("{}.json", original_source.id))
            .exists());
        assert!(late.exists(), "Newly selected upload must remain available");
        assert!(selection_dir
            .join(format!("{}.json", late_source.id))
            .exists());
        fs::remove_dir_all(temp).unwrap();
    }

    fn ffmpeg(cmd: &[String]) {
        let output = std::process::Command::new("ffmpeg")
            .args(cmd)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "FFmpeg fixture: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    #[tokio::test]
    async fn run_private_native_gpu_preflight_never_reuses_project_inference_or_fakes_mp4() {
        if !std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            panic!("Required test dependency unavailable: stage78 Quick Reel pipeline isolation: FFmpeg not installed");
        }
        let base = std::env::temp_dir().join(format!("quick-reel-78-{}", Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        let state = Arc::new(fixture_state(&base));
        let video = base.join("rally.mp4");
        ffmpeg(
            &[
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=640x360:r=30:d=3",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-an",
            ]
            .iter()
            .map(|s| s.to_string())
            .chain([video.to_string_lossy().into_owned()])
            .collect::<Vec<_>>(),
        );
        let music = base.join("sample.wav");
        ffmpeg(
            &[
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1",
                "-c:a",
                "pcm_s16le",
            ]
            .iter()
            .map(|s| s.to_string())
            .chain([music.to_string_lossy().into_owned()])
            .collect::<Vec<_>>(),
        );
        let original = source_for(video.to_str().unwrap()).unwrap();
        let plan = PreparationPlan::new(&video, &state.data_root, None).unwrap();
        if plan.ready_path().is_none() {
            fs::create_dir_all(plan.output.parent().unwrap()).unwrap();
            fs::copy(&plan.source, &plan.output).unwrap();
            storage::write_json_atomic(
                &plan.manifest,
                &json!({
                    "identity":plan.identity,"status":"ready","progress":100
                }),
            )
            .unwrap();
        }
        let id = Uuid::new_v4().simple().to_string();
        let root = state.data_root.join(QUICK_ROOT).join(&id);
        fs::create_dir_all(&root).unwrap();
        let run = PreparedRun {
            id: id.clone(),
            sources: vec![original],
            plans: vec![plan],
            audio: music.to_string_lossy().into_owned(),
            audio_duration: 1.0,
            layout: QuickReelLayout::default(),
            root: root.clone(),
        };
        storage::write_json_atomic(&root.join("request.json"), &planned_request(&run)).unwrap();
        let work = create_run_workspace(&state, &run).unwrap();
        assert!(
            !state.data_root.join("projects").exists(),
            "Quick Reel must never register a real user project"
        );
        assert_eq!(work.project_id, run.id[..12]);
        let info = crate::projects::existing_project(&work.app, &work.project_id).unwrap();
        assert_eq!(info["quick_reel_internal"], true);
        let inspected = prepared_plan_for_quick_reel(&work.app, &info, &work.aliases[0]).unwrap();
        let mut wrong_run = info.clone();
        wrong_run["quick_reel_run_id"] = json!("f".repeat(32));
        assert!(
            prepared_plan_for_quick_reel(&work.app, &wrong_run, &work.aliases[0]).is_err(),
            "Cross-run transient project must be rejected"
        );
        let mut wrong_source = info.clone();
        wrong_source["source_paths"][&work.aliases[0]] = json!("/tmp/other-source.mp4");
        assert!(
            prepared_plan_for_quick_reel(&work.app, &wrong_source, &work.aliases[0]).is_err(),
            "Quick Reel cannot import another project source without run identity"
        );
        assert_eq!(inspected.source, video.canonicalize().unwrap());
        assert!(inspected.ready_path().is_some());
        assert_eq!(
            crate::video_edits::calibration_source(&work.app, &work.project_id, &work.aliases[0])
                .unwrap(),
            inspected.source
        );
        let project = |[x, y, z]: [f64; 3]| {
            [
                (0.5 + 0.03 * x + 0.04 * y) / (1.0 + 0.05 * x),
                (0.5 - 0.01 * x - 0.09 * z) / (1.0 + 0.05 * x),
            ]
        };
        let edit = serde_json::from_value(json!({
            "project_id":work.project_id,"video":work.aliases[0],
            "trim_start_sec":0.0,"trim_end_sec":null,
            "court":([[-9., -4.5, 0.], [9., -4.5, 0.], [9., 4.5, 0.], [-9., 4.5, 0.]].map(project)),
            "net":([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)),
            "geometry_source":"automatic"
        }))
        .unwrap();
        let _ = crate::video_edits::set(State(work.app.clone()), HeaderMap::new(), Json(edit))
            .await
            .unwrap();
        let saved =
            crate::video_edits::court_snapshot(&work.app, &work.project_id, &work.aliases[0])
                .unwrap()
                .unwrap();
        assert!(saved.net.is_some());
        assert!(saved
            .transform
            .as_ref()
            .and_then(volley_core::rally_reconstruction::serve_flight::ServeFlightDetector::new)
            .is_some());
        let err = crate::studio_pipeline::run_quick_primary_rallies(
            &work.app,
            &work.project_id,
            &work.aliases[0],
            &inspected.source,
            inspected.duration_sec,
            &std::sync::atomic::AtomicBool::new(false),
            |_, _, _, _| Ok(()),
        )
        .err()
        .expect("Missing fixture models must fail");
        assert!(
            err.contains("GPU") && err.contains("models"),
            "Missing real model must give explicit GPU failure: {err}"
        );
        assert!(work
            .app
            .data_root
            .join("projects")
            .join(&work.project_id)
            .exists());
        assert!(work
            .app
            .data_root
            .starts_with(state.data_root.join("quick_reels")));

        let private_path = work.app.data_root.clone();
        drop(work);
        // An actual start always allocates its own new private workspace;
        // discard the inspected fixture before re-entering the runner.
        fs::remove_dir_all(private_path).unwrap();

        let (_, receiver) = watch::channel(false);
        let result = tokio::time::timeout(
            Duration::from_secs(25),
            run_native_pipeline(&state, &run, vec![json!({"video":"rally.mp4"})], receiver),
        )
        .await
        .expect("Automatic geometry validation never terminated");
        let err = result.unwrap_err();
        assert!(
            err.contains("геометрию поля и сетки"),
            "Missing court geometry must fail before model inference: {err}"
        );
        assert!(!root.join("quick_reel.mp4").exists());
        assert_eq!(video.metadata().unwrap().len(), run.sources[0].size);
        assert!(
            !state.data_root.join("projects").exists(),
            "GPU adapter must not touch real project registry"
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn cancellation_before_gpu_does_not_create_private_project_or_mp4() {
        let root = std::env::temp_dir().join(format!("quick-cancel-78-{}", Uuid::new_v4()));
        let state = Arc::new(fixture_state(&root));
        let run = PreparedRun {
            id: Uuid::new_v4().simple().to_string(),
            sources: vec![],
            plans: vec![],
            audio: String::new(),
            audio_duration: 0.0,
            layout: QuickReelLayout::default(),
            root: root.join("no-run"),
        };
        let (_, receiver) = watch::channel(true);
        assert_eq!(
            run_native_pipeline(&state, &run, vec![], receiver)
                .await
                .unwrap_err(),
            "cancelled"
        );
        assert!(!state.data_root.join("projects").exists());
        assert!(!run.root.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn source_identity_json_contract() {
        let source = Source {
            id: "a".repeat(32),
            name: "clip.mp4".into(),
            source: "/tmp/clip.mp4".into(),
            size: 17,
            mtime_ns: 123456789,
            display_name: None,
        };
        assert_eq!(
            serde_json::to_value(&source).unwrap(),
            json!({
                "id":"a".repeat(32),"name":"clip.mp4","source":"/tmp/clip.mp4",
                "size":17,"mtime_ns":123456789,"display_name":null
            })
        );
        let mut saved = serde_json::to_value(&source).unwrap();
        saved.as_object_mut().unwrap().remove("display_name");
        assert!(serde_json::from_value::<Source>(saved)
            .unwrap()
            .display_name
            .is_none());
    }

    #[test]
    fn source_identity_rejects_metadata_changes_without_probe() {
        let folder = std::env::temp_dir().join(format!("volley-source-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let file = folder.join("clip.mp4");
        fs::write(&file, b"fixture without a media stream").unwrap();
        let canonical = file.canonicalize().unwrap();
        let meta = canonical.metadata().unwrap();
        let source = Source {
            id: "a".repeat(32),
            name: "clip.mp4".into(),
            source: canonical.to_string_lossy().into_owned(),
            size: meta.len(),
            mtime_ns: mtime(&meta).unwrap(),
            display_name: None,
        };
        assert_eq!(verify_source(&source).unwrap(), canonical);
        for changed in 0..5 {
            let mut invalid = source.clone();
            match changed {
                0 => invalid.id = "../escape".into(),
                1 => invalid.size += 1,
                2 => invalid.mtime_ns += 1,
                3 => invalid.name = "other.mp4".into(),
                _ => invalid.source = "relative.mp4".into(),
            }
            assert!(verify_source(&invalid).is_err(), "change {changed}");
        }
        fs::write(&file, b"changed").unwrap();
        assert!(verify_source(&source).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn source_token_cannot_traverse() {
        assert!(is_id("0123456789abcdef0123456789abcdef"));
        assert!(!is_id("../another-file"));
        assert!(!is_id("0123456789ABCDEF0123456789ABCDEF"));
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_picker_decodes_paths_without_wsl_translation() {
        let files = linux_picker_paths(
            "/home/user/first video.mp4\u{1f}/home/user/видео.mkv\n",
            '\u{1f}',
        )
        .unwrap();
        assert_eq!(
            files,
            vec!["/home/user/first video.mp4", "/home/user/видео.mkv"]
        );
        assert!(linux_picker_paths("relative.mp4", '\u{1f}').is_err());
        assert!(linux_picker_paths("/tmp/a\0.mp4", '\u{1f}').is_err());
        assert_eq!(
            linux_picker_paths("", '\u{1f}').unwrap(),
            Vec::<String>::new()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_picker_starts_without_powershell_on_path() {
        let executable = desktop_picker_executable().unwrap();
        assert!(executable.is_absolute());
        let command = powershell_command("[Console]::Out.WriteLine('[]')");
        let result = std::process::Command::new(executable)
            .args(["-NoLogo", "-NoProfile", "-STA", "-EncodedCommand", &command])
            .env("PATH", "")
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(
            serde_json::from_slice::<Vec<String>>(&result.stdout).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn windows_picker_script_encoding_is_utf16le_base64() {
        assert_eq!(powershell_command("A"), "QQA=");
        assert!(PICK_SCRIPT.contains("System.Windows.Forms.OpenFileDialog"));
        assert!(PICK_SCRIPT.contains("ConvertTo-Json"));
        assert!(!PICK_SCRIPT.contains("Invoke-Expression"));
    }

    #[tokio::test]
    async fn http_browser_drop_and_linked_selection_without_creating_user_project() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if !std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            panic!("Required test dependency unavailable: HTTP browser drop integration without FFmpeg");
        }
        let root = std::env::temp_dir().join(format!("quick-http-79-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let state = Arc::new(fixture_state(&root));
        let video = root.join("original.mp4");
        ffmpeg(
            &[
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=1.2",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-an",
            ]
            .iter()
            .map(|s| s.to_string())
            .chain([video.to_string_lossy().into_owned()])
            .collect::<Vec<_>>(),
        );
        let original_size = fs::metadata(&video).unwrap().len();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = state.clone();
        let task = tokio::spawn(async move {
            axum::serve(listener, crate::app(app)).await.unwrap();
        });
        async fn http(
            addr: std::net::SocketAddr,
            verb: &str,
            route: &str,
            kind: &str,
            content: &[u8],
        ) -> (String, Value) {
            let mut connection = tokio::net::TcpStream::connect(addr).await.unwrap();
            let head=format!(
                "{verb} {route} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                content.len()
            );
            connection.write_all(head.as_bytes()).await.unwrap();
            connection.write_all(content).await.unwrap();
            // Content-Length is authoritative; let Hyper close the connection.
            let mut bytes = Vec::new();
            connection.read_to_end(&mut bytes).await.unwrap();
            let split = bytes
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .unwrap_or_else(|| {
                    panic!(
                        "HTTP response has no header delimiter ({} bytes): {:?}",
                        bytes.len(),
                        String::from_utf8_lossy(&bytes)
                    )
                })
                + 4;
            let response = String::from_utf8_lossy(&bytes[..split]).to_string();
            let json = serde_json::from_slice::<Value>(&bytes[split..]).unwrap();
            (response, json)
        }
        let selection = json!({"paths":[video.to_string_lossy().to_string()]});
        let (status, direct) = http(
            addr,
            "POST",
            "/api/quick-reel/native/select",
            "application/json",
            &serde_json::to_vec(&selection).unwrap(),
        )
        .await;
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(direct["videos"][0]["linked"], true);
        assert_eq!(direct["videos"][0]["copied"], false);
        let direct_id = direct["videos"][0]["id"].as_str().unwrap().to_owned();
        let boundary = "----native-quick-79";
        let mut body=format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"dropped.mp4\"\r\nContent-Type: video/mp4\r\n\r\n"
        ).into_bytes();
        body.extend(fs::read(&video).unwrap());
        body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
        let (status, uploaded) = http(
            addr,
            "POST",
            "/api/quick-reel/native/upload",
            &format!("multipart/form-data; boundary={boundary}"),
            &body,
        )
        .await;
        assert!(status.starts_with("HTTP/1.1 200"), "{status} {uploaded}");
        assert_eq!(uploaded["videos"][0]["name"], "dropped.mp4");
        assert_eq!(uploaded["videos"][0]["copied"], true);
        let copied_id = uploaded["videos"][0]["id"].as_str().unwrap().to_owned();
        let linked = read_source(&state, &direct_id).unwrap();
        let copied = read_source(&state, &copied_id).unwrap();
        assert!(copied.source.contains("quick_reels"));
        assert_eq!(copied.display_name.as_deref(), Some("dropped.mp4"));
        assert_eq!(linked.display_name, None);
        assert!(
            !state.data_root.join("projects").exists(),
            "Quick Reel uploads must never create project analysis storage"
        );
        let request = json!({"selection_ids":[direct_id,copied_id]});
        let (status, cleared) = http(
            addr,
            "POST",
            "/api/quick-reel/native/release",
            "application/json",
            &serde_json::to_vec(&request).unwrap(),
        )
        .await;
        assert!(status.starts_with("HTTP/1.1 200"), "{status} {cleared}");
        assert_eq!(cleared["released"], 2);
        assert!(!Path::new(&copied.source).exists());
        assert!(video.exists());
        assert_eq!(video.metadata().unwrap().len(), original_size);
        task.abort();
        let _ = task.await;
        fs::remove_dir_all(root).unwrap();
    }
    #[tokio::test]
    async fn quick_reel_mp4_download_is_receipt_scoped_and_byte_ranged() {
        let root = std::env::temp_dir().join(format!("quick-media-79-{}", Uuid::new_v4()));
        let state = Arc::new(fixture_state(&root));
        let id = Uuid::new_v4().simple().to_string();
        let folder = state.data_root.join(QUICK_ROOT).join(&id);
        fs::create_dir_all(&folder).unwrap();
        assert!(
            completed_quick_media(&state, &id).is_err(),
            "Absent status must never serve media"
        );
        let video = vec![0x41u8; 4096];
        fs::write(folder.join("quick_reel.mp4"), &video).unwrap();
        let status = json!({
            "id":id,"status":"running","fresh_gpu_cpu":true,
            "inference_cache_reuse":false,
            "output":{"file":"quick_reel.mp4","size_bytes":4096}
        });
        let receipt = json!({
            "schema":"volley-native-quick-reel/2","id":id,
            "project_created":false,"source_type":"fresh_native_gpu_cpu",
            "output":{"file":"quick_reel.mp4","size_bytes":4096,
                "native_original_clips_verified":true,
                "mp4_quality":{"has_audio":true}}
        });
        storage::write_json_atomic(&folder.join("status.json"), &status).unwrap();
        storage::write_json_atomic(&folder.join("result.json"), &receipt).unwrap();
        assert!(
            completed_quick_media(&state, &id).is_err(),
            "Running MP4 is never downloadable"
        );
        let mut ready = status.clone();
        ready["status"] = json!("complete");
        storage::write_json_atomic(&folder.join("status.json"), &ready).unwrap();
        let mut request_headers = HeaderMap::new();
        request_headers.insert(header::RANGE, "bytes=20-29".parse().unwrap());
        let response = media(
            State(state.clone()),
            Query(StatusQuery {
                id: Some(id.clone()),
            }),
            request_headers.clone(),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "10");
        assert_eq!(
            response.headers()[header::CONTENT_RANGE],
            "bytes 20-29/4096"
        );
        assert_eq!(response.headers()[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            "attachment; filename=\"quick_reel.mp4\""
        );
        let payload = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(payload.as_ref(), &[0x41u8; 10]);
        let mut invalid = receipt.clone();
        invalid["output"]["mp4_quality"]["has_audio"] = json!(false);
        storage::write_json_atomic(&folder.join("result.json"), &invalid).unwrap();
        assert!(
            completed_quick_media(&state, &id).is_err(),
            "Cannot download MP4 without verified AAC"
        );
        storage::write_json_atomic(&folder.join("result.json"), &receipt).unwrap();
        let keep = Uuid::new_v4().simple().to_string();
        recover_completed(&state);
        let archived = results_root(&state).join(&id);
        assert!(!folder.exists());
        assert_eq!(
            completed_quick_media(&state, &id).unwrap(),
            archived.join("quick_reel.mp4")
        );
        assert_eq!(list_completed(&state).len(), 1);
        prune_scratch(&state, &keep);
        assert!(archived.join("quick_reel.mp4").exists());
        fs::write(archived.join("quick_reel.mp4"), vec![0u8; 123]).unwrap();
        assert!(
            completed_quick_media(&state, &id).is_err(),
            "Size mismatch denies download"
        );
        assert!(
            completed_quick_media(&state, "../a").is_err(),
            "Traversal denied"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn release_selection_removes_only_browser_copy_not_linked_original() {
        let root = std::env::temp_dir().join(format!("quick-release-79-{}", Uuid::new_v4()));
        let state = Arc::new(fixture_state(&root));
        let base = checked_work_root(&state, QUICK_ROOT).unwrap();
        let upload = base.join("uploads");
        fs::create_dir_all(&upload).unwrap();
        let original = root.join("original.mp4");
        fs::write(&original, b"untouched original media").unwrap();
        let dropped = upload.join(format!("drop_{}.mp4", Uuid::new_v4().simple()));
        fs::copy(&original, &dropped).unwrap();
        let build = |path: &Path, copy: bool| {
            let absolute = path.canonicalize().unwrap();
            let metadata = fs::metadata(&absolute).unwrap();
            Source {
                id: Uuid::new_v4().simple().to_string(),
                name: absolute.file_name().unwrap().to_string_lossy().to_string(),
                source: absolute.to_string_lossy().to_string(),
                size: metadata.len(),
                mtime_ns: mtime(&metadata).unwrap(),
                display_name: copy.then(|| "uploaded.mp4".into()),
            }
        };
        let files = [build(&dropped, true), build(&original, false)];
        checked_selections(&state).unwrap();
        for row in &files {
            storage::write_json_atomic(
                &selection_file(&state, &row.id).unwrap(),
                &serde_json::to_value(row).unwrap(),
            )
            .unwrap();
        }
        let Json(done) = release_sources(
            State(state.clone()),
            HeaderMap::new(),
            Json(ReleaseRequest {
                selection_ids: files.iter().map(|s| s.id.clone()).collect(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(done["released"], 2);
        assert!(!dropped.exists(), "Browser copies are removed");
        assert!(original.exists(), "Linked original is NEVER deleted");
        for row in &files {
            assert!(!selection_file(&state, &row.id).unwrap().exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn quick_camera_track_uses_only_selected_stabilized_frames() {
        let points = (0..400)
            .map(|i| Some([i as f64 / 400.0, 0.5]))
            .collect::<Vec<_>>();
        let track = pipeline::camera_track_for_clip(&points, 60, 300).unwrap();
        assert_eq!(track.len(), 100);
        assert_eq!(track[0].time_sec, 0.0);
        assert_eq!(track[0].x, 0.15);
        assert_eq!(track.last().unwrap().time_sec, 8.0);
        assert_eq!(track.last().unwrap().x, 0.75);
        assert!(track
            .windows(2)
            .all(|pair| pair[0].time_sec < pair[1].time_sec));
        assert!(pipeline::camera_track_for_clip(&points, 390, 400).is_err());
        assert!(pipeline::camera_track_for_clip(&[None, None], 0, 1).is_err());
        assert_eq!(
            pipeline::camera_track_for_clip(&points, 100, 100)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn quick_layout_request_defaults_to_blur_and_rejects_non_portrait_modes() {
        let request = json!({"selection_ids":[],"audio_file":"track.wav"});
        let default: StartRequest = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(default.layout, QuickReelLayout::VerticalBlur);
        let mut follow = request.clone();
        follow["layout"] = json!("vertical_follow");
        let follow: StartRequest = serde_json::from_value(follow).unwrap();
        assert_eq!(follow.layout.montage_layout(), VideoLayout::VerticalFollow);
        let mut wrong = request;
        wrong["layout"] = json!("original");
        assert!(serde_json::from_value::<StartRequest>(wrong).is_err());
    }

    #[test]
    fn golden_config_forces_new_analysis() {
        let config = default_analysis(QuickReelLayout::default());
        assert_eq!(config["inference_cache_reuse"], false);
        assert_eq!(config["beach_volleyball"], true);
        assert_eq!(config["ball_backend"], "onnx-cuda");
        assert_eq!(config["automatic_court_calibration"], true);
        assert_eq!(config["no_court_fallback"], false);
        assert_eq!(
            config["cpu_golden_profile"],
            "canonical_shared_primary_rallies"
        );
        assert!(config["model_players"].is_null());
        assert_eq!(config["rally_selection_strategy"], "longest_first");
        assert_eq!(config["gpu_memory_limit_mb"], 0);
        assert_eq!(config["follow_ball"], false);
        assert_eq!(
            default_analysis(QuickReelLayout::VerticalFollow)["follow_ball"],
            true
        );
    }
    #[test]
    fn incomplete_quick_reel_never_claims_finished_output() {
        let run = PreparedRun {
            id: "0123456789abcdef0123456789abcdef".into(),
            sources: vec![],
            plans: vec![],
            audio: String::new(),
            audio_duration: 120.0,
            layout: QuickReelLayout::default(),
            root: PathBuf::new(),
        };
        let status = running_json(
            &run,
            "failed",
            "GPU CUDA/ONNX evidence missing",
            2,
            15.0,
            &[],
            None,
        );
        assert!(status["output"].is_null());
        assert_eq!(status["native_inference_available"], true);
        assert_eq!(status["stage_total"], 4);
    }
}
