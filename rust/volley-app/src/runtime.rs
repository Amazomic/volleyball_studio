//! Rust-only process lifecycle: repository-scoped advisory lock and
//! truthful idle-job report. Never signals Python services or alters
//! historical project storage. A lock is held until process exit.
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct InstanceGuard {
    _file: File,
    #[cfg(test)]
    pub(crate) path: PathBuf,
}
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // Explicit unlock is necessary on filesystems such as WSL/DrvFs:
        // dropping a handle alone may not release the advisory lock promptly.
        let _ = FileExt::unlock(&self._file);
    }
}

pub(crate) fn lock_path(repository: &Path) -> io::Result<PathBuf> {
    let root = repository.canonicalize()?;
    #[cfg(windows)]
    if is_portable_bundle(&root, &std::env::current_exe()?) {
        return Ok(root.join(".volleyball-studio").join("instance.lock"));
    }
    let hash = Sha256::digest(root.to_string_lossy().as_bytes());
    Ok(std::env::temp_dir().join(format!("volley-rust-instance-{hash:x}.lock")))
}
pub(crate) fn is_portable_bundle(repository: &Path, executable: &Path) -> bool {
    !repository.join(".git").exists()
        && repository.join("BUILD-INFO.json").is_file()
        && executable
            .parent()
            .and_then(|path| path.canonicalize().ok())
            == repository.canonicalize().ok()
}

pub(crate) fn require_develop_checkout(repository: &Path, packaged: bool) -> io::Result<()> {
    if !repository.join(".git").exists() {
        if packaged {
            return Ok(());
        }
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Studio development launch denied: repository Git metadata is missing",
        ));
    }
    let git = |args: &[&str]| -> io::Result<String> {
        let result = std::process::Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(args)
            .output()?;
        if !result.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "Studio development launch denied: git {} failed",
                    args.join(" ")
                ),
            ));
        }
        Ok(String::from_utf8_lossy(&result.stdout).trim().to_owned())
    };
    let top = git(&["rev-parse", "--show-toplevel"])?;
    if Path::new(&top).canonicalize()? != repository.canonicalize()? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Studio development launch denied: repository root mismatch",
        ));
    }
    let branch = git(&["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if branch != "develop" {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("Studio development launch denied: only develop is allowed, got {branch}"),
        ));
    }
    let head = git(&["rev-parse", "--verify", "HEAD"])?;
    let published = git(&["rev-parse", "--verify", "refs/remotes/origin/develop"])?;
    if head != published {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Studio development launch denied: develop differs from origin/develop",
        ));
    }
    if git(&["-c", "core.autocrlf=input", "diff", "--quiet", "--"]).is_err()
        || git(&["diff", "--cached", "--quiet", "--"]).is_err()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Studio development launch denied: checkout has uncommitted changes",
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn limit_stalled_http_connection(
    socket: &tokio::net::TcpStream,
    timeout: std::time::Duration,
) -> io::Result<()> {
    socket2::SockRef::from(socket).set_tcp_user_timeout(Some(timeout))
}

pub(crate) struct BoundedHttpListener<L> {
    inner: L,
    write_timeout: std::time::Duration,
}

impl<L> BoundedHttpListener<L> {
    pub(crate) fn new(inner: L, write_timeout: std::time::Duration) -> Self {
        Self {
            inner,
            write_timeout,
        }
    }
}

impl<L: axum::serve::Listener> axum::serve::Listener for BoundedHttpListener<L> {
    type Io = BoundedHttpIo<L::Io>;
    type Addr = L::Addr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (inner, address) = self.inner.accept().await;
        (
            BoundedHttpIo {
                inner,
                timeout: self.write_timeout,
                deadline: None,
            },
            address,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub(crate) struct BoundedHttpIo<T> {
    inner: T,
    timeout: std::time::Duration,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<T> BoundedHttpIo<T> {
    fn write_progress<R>(
        &mut self,
        cx: &mut Context<'_>,
        result: Poll<io::Result<R>>,
    ) -> Poll<io::Result<R>> {
        if result.is_ready() {
            self.deadline = None;
            return result;
        }
        let timer = self
            .deadline
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(self.timeout)));
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP response write stalled",
            )));
        }
        Poll::Pending
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for BoundedHttpIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buffer)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for BoundedHttpIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buffer);
        self.write_progress(cx, result)
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffers: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write_vectored(cx, buffers);
        self.write_progress(cx, result)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_flush(cx);
        self.write_progress(cx, result)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_shutdown(cx);
        self.write_progress(cx, result)
    }
}

pub(crate) fn exclusive_instance(repository: &Path) -> io::Result<InstanceGuard> {
    let path = lock_path(repository)?;
    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Instance lock must be a regular file",
            ));
        }
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)?;
    file.try_lock_exclusive().map_err(|error| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "Another Volleyball Studio Rust instance already holds this repository: {error}"
            ),
        )
    })?;
    Ok(InstanceGuard {
        _file: file,
        #[cfg(test)]
        path,
    })
}

/// The lifecycle launcher has a bounded status->signal gap. All incoming
/// requests pass this process-local gate: SIGTERM can atomically close it
/// against new requests BEFORE checking active native GPU/CPU/FFmpeg workers.
/// Existing requests hold a guard until handler completion/cancellation.
#[derive(Default)]
pub(crate) struct ShutdownGate {
    state: std::sync::Mutex<GateState>,
    pub(crate) browser_sessions: crate::browser_lifecycle::BrowserSessions,
}
#[derive(Default)]
struct GateState {
    draining: bool,
    inflight: usize,
}
pub(crate) struct RequestHold {
    gate: std::sync::Arc<ShutdownGate>,
}
impl Drop for RequestHold {
    fn drop(&mut self) {
        let mut gate = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        gate.inflight -= 1;
    }
}
impl ShutdownGate {
    pub(crate) fn enter(self: &std::sync::Arc<Self>) -> Option<RequestHold> {
        let mut gate = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if gate.draining {
            return None;
        }
        gate.inflight += 1;
        Some(RequestHold { gate: self.clone() })
    }
    pub(crate) fn begin_browser_shutdown(&self) -> bool {
        let mut gate = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if gate.draining {
            return false;
        }
        gate.draining = true;
        true
    }

    fn begin_shutdown(&self) -> bool {
        let mut gate = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if gate.draining || gate.inflight != 0 {
            return false;
        }
        gate.draining = true;
        true
    }
    fn cancel_shutdown(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .draining = false;
    }

    pub(crate) fn inflight(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inflight
    }
    #[cfg(test)]
    fn is_draining(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .draining
    }
}
/// DNS-rebinding and cross-site navigation/CSRF protection on ALL routes,
/// including GET routes that may start preparation or expose local metadata.
/// CLI requests without Origin/Sec-Fetch-Site remain supported, but Host
/// must still be an explicit loopback hostname, never an attacker domain.
fn validate_local_request(headers: &axum::http::HeaderMap) -> Result<(), axum::http::StatusCode> {
    use axum::http::{header, StatusCode};
    let raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::FORBIDDEN)?;
    let host = raw.to_ascii_lowercase();
    let host_part = if let Some((prefix, port)) = host.rsplit_once(':') {
        if port.is_empty() || port.parse::<u16>().ok().filter(|p| *p > 0).is_none() {
            return Err(StatusCode::FORBIDDEN);
        }
        prefix
    } else {
        host.as_str()
    };
    if !matches!(host_part, "localhost" | "127.0.0.1" | "[::1]") {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let trusted = format!("http://{raw}");
        if origin.to_str().ok() != Some(trusted.as_str()) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    if let Some(site) = headers.get("sec-fetch-site") {
        if !matches!(site.to_str().ok(), Some("same-origin" | "none")) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
}
pub(crate) async fn guard_request(
    axum::extract::State(gate): axum::extract::State<std::sync::Arc<ShutdownGate>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if let Err(status) = validate_local_request(request.headers()) {
        return status.into_response();
    }
    let Some(hold) = gate.enter() else {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let response = next.run(request).await;
    if axum::body::HttpBody::size_hint(response.body())
        .exact()
        .is_some()
    {
        return response;
    }
    hold_until_body_finishes(response, hold)
}

fn hold_until_body_finishes(
    response: axum::response::Response,
    hold: RequestHold,
) -> axum::response::Response {
    use http_body_util::BodyExt;
    let (parts, body) = response.into_parts();
    let wrapped = body.map_frame(move |frame| {
        let _ = &hold;
        frame
    });
    axum::response::Response::from_parts(parts, axum::body::Body::new(wrapped))
}
pub(crate) async fn try_shutdown(state: &AppState, gate: &ShutdownGate) -> bool {
    if !gate.begin_shutdown() {
        eprintln!("Rust shutdown denied: in-flight HTTP request or concurrent shutdown attempt");
        return false;
    }
    let busy = active_job_types(state).await;
    if !busy.is_empty() {
        gate.cancel_shutdown();
        eprintln!("Rust shutdown denied: active work: {}", busy.join(", "));
        return false;
    }
    // New HTTP work has been excluded since begin_shutdown was called.
    true
}
#[cfg(target_os = "linux")]
pub(crate) async fn watch_snap_refresh(
    state: Arc<AppState>,
    gate: Arc<ShutdownGate>,
    notify: Arc<tokio::sync::Notify>,
    common: PathBuf,
    current: PathBuf,
    revision: String,
) {
    let request = common.join("refresh-gate/request");
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let requested = fs::read_to_string(&request).is_ok_and(|value| value.trim() == revision);
        let superseded = fs::read_link(&current).is_ok_and(|value| {
            value
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name != revision)
        });
        if (requested || superseded)
            && gate.inflight() == 0
            && active_job_types(&state).await.is_empty()
            && try_shutdown(&state, &gate).await
        {
            notify.notify_one();
            return;
        }
    }
}

#[cfg(windows)]
pub(crate) async fn windows_shutdown(
    headers: axum::http::HeaderMap,
    state: Arc<AppState>,
    gate: Arc<ShutdownGate>,
    notify: Arc<tokio::sync::Notify>,
) -> axum::http::StatusCode {
    use axum::http::StatusCode;
    if let Err(status) = validate_local_request(&headers) {
        return status;
    }
    let Ok(token) = std::env::var("VOLLEY_SHUTDOWN_TOKEN") else {
        return StatusCode::FORBIDDEN;
    };
    let supplied = headers
        .get("x-volley-shutdown-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if token.len() < 32 || token != supplied {
        return StatusCode::FORBIDDEN;
    }
    if !try_shutdown(&state, &gate).await {
        return StatusCode::CONFLICT;
    }
    notify.notify_one();
    StatusCode::ACCEPTED
}
use crate::AppState;
use axum::{response::IntoResponse, Json};
use serde::Serialize;
use std::sync::Arc;

#[derive(Serialize)]
pub(crate) struct RewriteStatus {
    name: &'static str,
    migration_complete: bool,
    production_ready: bool,
    person_detector: &'static str,
    isolated_writes_enabled: bool,
    pub(crate) shutdown_safe: bool,
    pub(crate) active_jobs: Vec<&'static str>,
    supported_api_endpoints: &'static [&'static str],
    pid: u32,
    build_profile: &'static str,
    restart_failed: bool,
}

/// Status report is intentionally read-only. The launch script checks
/// shutdown_safe AND validates /proc/PID/exe and /proc/PID/cwd before SIGINT.
pub(crate) async fn active_job_types(state: &AppState) -> Vec<&'static str> {
    let mut busy = Vec::new();
    if state.full_inference.has_active().await {
        busy.push("gpu_inference");
    }
    if crate::studio_pipeline::has_active().await {
        busy.push("studio_analysis");
    }
    if state.montage.has_active().await {
        busy.push("montage");
    }
    if state.quick_reel.has_active().await {
        busy.push("quick_reel");
    }
    if state.preparation.has_active().await {
        busy.push("video_preparation");
    }
    if crate::preparation::primary_preview::has_active(state) {
        busy.push("primary_preview_encoding");
    }
    if state.inference_limit.available_permits() == 0 && !busy.contains(&"gpu_inference") {
        busy.push("gpu_inference");
    }
    if state.preview_limit.available_permits() == 0 {
        busy.push("preview_processing");
    }
    // Permit-based guards catch synchronous CPU mutations that have no
    // persistent job entry. Read-only browser preview is not an analysis.
    if state.touch_limit.available_permits() == 0 {
        busy.push("touch_processing");
    }
    if state.continuity_limit.available_permits() == 0 {
        busy.push("continuity_processing");
    }
    if state.reid_limit.available_permits() == 0 {
        busy.push("reid_processing");
    }
    if state.identity_limit.available_permits() == 0 {
        busy.push("identity_processing");
    }
    if state.statistics_limit.available_permits() == 0 {
        busy.push("statistics_processing");
    }
    if state.marks_limit.available_permits() == 0 {
        busy.push("marks_processing");
    }
    busy
}
pub(crate) async fn rewrite_status(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::Extension(gate): axum::Extension<Arc<ShutdownGate>>,
) -> Json<RewriteStatus> {
    let mut active_jobs = active_job_types(&state).await;
    if gate.inflight() > 1 {
        active_jobs.push("http_responses");
    }
    Json(RewriteStatus {
        name: "Volleyball Studio - development instance",
        migration_complete: true,
        production_ready: false,
        person_detector: match volley_inference::person::DetectorVariant::from_env() {
            Ok(variant) => variant.id(),
            Err(_) => "invalid",
        },
        isolated_writes_enabled: state.writes_enabled,
        shutdown_safe:active_jobs.is_empty(),
        active_jobs,
        supported_api_endpoints: &[
            "GET /studio/ui.js (WASM UI state bootstrap, RU/EN, preference controls)",
            "GET /api/projects",
            "GET /api/videos",
            "GET /api/video-info",
            "GET /api/video-view",
            "GET /api/video-media (Range bytes)",
            "GET /api/video-preview",
            "GET /api/project-preparation",
            "POST /api/project-preparation/retry (isolated root)",
            "POST /api/project-preparation/cancel (isolated root)",
            "GET /api/analysis-profiles",
            "GET /api/players/library",
            "POST /api/players/library/native (read, create, rename; isolated root)",
            "GET /api/analysis-resources",
            "POST /api/project-create (isolated data root only)",
            "POST /api/project-update (isolated data root only)",
            "POST /api/montage/native/start (manual clips, isolated root)",
            "POST /api/montage/native/plan (CPU-based selection, read-only)",
            "POST /api/rallies/native/marks (read/set gold marks, isolated root)",
            "POST /api/quick-reel/native/select (explicit local video refs, isolated root)",
            "POST /api/quick-reel/native/pick (native desktop dialog, original paths not copied)",
            "POST /api/quick-reel/native/upload (streamed browser drop, isolated 2 GiB/file)",
            "POST /api/quick-reel/native/release (safe selection/copy cleanup)",
            "POST /api/quick-reel/native/start (independent fresh CUDA GPU/CPU + original-source MP4; isolated root)",
            "GET /api/quick-reel/native/status",
            "POST /api/quick-reel/native/cancel",
            "GET /api/quick-reel/native/media (verified MP4, Range, attachment)",
            "POST /api/inference/native/preflight (read-only model + optional ONNX sessions)",
            "POST /api/inference/native/clip-preview (one actual 9-frame window, read-only)",
            "POST /api/inference/native/window-scan (bounded multi-window ONNX diagnostic, read-only)",
            "POST /api/inference/native/evidence/save (isolated raw candidate snapshot)",
            "GET /api/inference/native/evidence (read/list isolated snapshots)",
            "POST /api/inference/native/full/start (queued full prepared-video model scan)",
            "GET /api/inference/native/full/status (model scan progress)",
            "POST /api/inference/native/full/cancel (model scan cancellation)",
            "POST /api/inference/native/fuse (verify and merge two raw model runs)",
            "GET /api/inference/native/fusion (isolated fusion manifest)",
            "POST /api/cpu/native/retrack (CPU provisional Track ID snapshot)",
            "POST /api/cpu/native/touches (CPU-only motion-gated Touch candidates)",
            "POST /api/cpu/native/rallies (rebuild provisional rally candidates)",
            "GET /api/cpu/native/rallies (read isolated rally manifest)",
            "GET /api/cpu/native/rallies/preview (verified paginated motion evidence and safe manual clips)",
            "GET /api/cpu/native/rallies/runs (browse isolated provisional snapshots)",
            "GET/POST /api/cpu/native/rallies/marks (revisioned gold candidates)",
            "POST /api/cpu/native/actions/review (explicit human game-action labels)",
            "GET /studio (standalone experimental preview/montage UI)",
            "GET /api/studio/analysis-overview (metadata-only native GPU/CPU stage inventory)",
            "GET /api/inference/native/full/active (read-only reconnect to running GPU job)",
            "POST /api/montage/native/start-from-rally-candidates (explicit manual selection, original media)",
            "GET /api/cpu/native/touches (read isolated Touch snapshot manifest)",
            "GET /api/cpu/native/retrack (read isolated tracking manifest)",
            "GET/POST /api/players/native/tracks (manual provisional Track ID links for a selected CPU replay)",
            "GET /api/players/native/track-photo (on-demand isolated player crop preview)",
            "POST /api/players/native/reid-groups (cached, review-only cosine suggestions)",
            "POST /api/players/native/reid-review (manual revisioned group merge/split)",
            "POST /api/players/native/continuity (read-only gap suggestions)",
            "POST /api/players/native/statistics (verified per-athlete project-wide counts)",
            "POST /api/montage/native/player-highlights (reviewed attack ranked preview/start)",
            "POST /api/cpu/native/ball-extrema (native selected-ball motion only)",
            "POST /api/players/continuity-preview (read-only geometry candidates)",
            "POST /api/players/reid-native/preview (saved embeddings, read-only)",
            "POST /api/players/reid-native/groups (read, merge, split; isolated root)",
            "POST /api/players/identity/native (manual review/edit, isolated root)",
            "POST /api/players/statistics/native (preview/recalculate, isolated root)",
            "POST /api/montage/native/start-from-run (CPU-backed, isolated root)",
            "GET /api/montage/native/status",
            "POST /api/montage/native/cancel (isolated root)",
            "GET /api/montage/native/library",
            "GET /api/montage/native/media (Range bytes)",
            "POST /api/montage/native/sdvg (saved rally and attack montage preview/start)",
            "POST /api/montage/native/sdvg/clip (multipart lower video)",
            "POST /api/montage/native/audio (multipart, isolated root)",
        ],
        pid: std::process::id(),
        build_profile: crate::studio_restart::current_profile(),
        restart_failed: crate::studio_restart::restart_failed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    #[test]
    fn portable_bundle_root_requires_adjacent_executable_and_manifest() {
        let root = std::env::temp_dir().join(format!("volley-bundle-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("other")).unwrap();
        let exe = root.join("volley-app.exe");
        fs::write(&exe, "test").unwrap();
        let other = root.join("other/volley-app.exe");
        fs::write(&other, "test").unwrap();
        assert!(!is_portable_bundle(&root, &exe));
        fs::write(root.join("BUILD-INFO.json"), "{}").unwrap();
        assert!(is_portable_bundle(&root, &exe));
        assert!(!is_portable_bundle(&root, &other));
        fs::create_dir(root.join(".git")).unwrap();
        assert!(!is_portable_bundle(&root, &exe));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn develop_only_native_entrypoint_rejects_unpublished_or_wrong_branch() {
        let repo = std::env::temp_dir().join(format!("volley-branch-check-{}", Uuid::new_v4()));
        fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&result.stderr)
            );
        };
        assert!(require_develop_checkout(&repo, false).is_err());
        assert!(require_develop_checkout(&repo, true).is_ok());
        git(&["init", "-b", "develop"]);
        git(&["config", "user.name", "Volley Test"]);
        git(&["config", "user.email", "volley-test@example.invalid"]);
        fs::write(repo.join("README.md"), "first\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-m", "first"]);
        git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
        require_develop_checkout(&repo, false).unwrap();
        git(&["checkout", "-b", "feature"]);
        assert!(require_develop_checkout(&repo, false).is_err());
        git(&["checkout", "develop"]);
        fs::write(repo.join("README.md"), "dirty\n").unwrap();
        assert!(require_develop_checkout(&repo, false).is_err());
        fs::write(repo.join("README.md"), "first\n").unwrap();
        require_develop_checkout(&repo, false).unwrap();
        fs::write(repo.join("README.md"), "first\r\n").unwrap();
        require_develop_checkout(&repo, false).unwrap();
        fs::write(repo.join("README.md"), "second\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-m", "second"]);
        assert!(require_develop_checkout(&repo, false).is_err());
        git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
        require_develop_checkout(&repo, false).unwrap();
        fs::remove_dir_all(repo).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stalled_tcp_receiver_is_disconnected_by_kernel_timeout() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        socket2::SockRef::from(&client)
            .set_recv_buffer_size(4096)
            .unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        limit_stalled_http_connection(&server, std::time::Duration::from_millis(1100)).unwrap();
        assert_eq!(
            socket2::SockRef::from(&server).tcp_user_timeout().unwrap(),
            Some(std::time::Duration::from_millis(1100))
        );
        let block = vec![0x5a; 64 * 1024];
        let status = tokio::time::timeout(std::time::Duration::from_secs(9), async {
            loop {
                server.write_all(&block).await?;
            }
            #[allow(unreachable_code)]
            Ok::<(), std::io::Error>(())
        })
        .await;
        assert!(
            matches!(status, Ok(Err(_))),
            "A zero-window client must not hold a response indefinitely: {status:?}"
        );
        drop(client);
    }

    #[tokio::test]
    async fn bounded_writer_resets_timeout_on_progress_and_does_not_expire_idle_connection() {
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (stream, mut reader) = tokio::io::duplex(8);
        let mut stream = BoundedHttpIo {
            inner: stream,
            timeout: Duration::from_millis(200),
            deadline: None,
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        stream.write_all(b"12345678").await.unwrap();
        let writer = tokio::spawn(async move {
            stream.write_all(b"abcdefghABCDEFGH87654321").await.unwrap();
            stream
        });
        let mut block = [0; 8];
        for expected in [b"12345678", b"abcdefgh", b"ABCDEFGH"] {
            tokio::time::sleep(Duration::from_millis(90)).await;
            reader.read_exact(&mut block).await.unwrap();
            assert_eq!(&block, expected);
        }
        let mut stream = writer.await.unwrap();
        let err = stream.write_all(b"x").await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        reader.read_exact(&mut block).await.unwrap();
        assert_eq!(&block, b"87654321");
    }

    #[tokio::test]
    async fn abandoned_range_response_releases_http_shutdown_hold() {
        use axum::{http::HeaderMap, routing::get, serve::ListenerExt, Router};
        use tokio::io::AsyncWriteExt;
        let source = std::env::temp_dir().join(format!("volley-stall-{}.mp4", Uuid::new_v4()));
        fs::write(&source, vec![0x77; 24 * 1024 * 1024]).unwrap();
        let gate = Arc::new(ShutdownGate::default());
        let path = source.clone();
        let app = Router::new()
            .route(
                "/media",
                get(move |headers: HeaderMap| {
                    let video = path.clone();
                    async move { crate::playback::serve_mp4(video, &headers).await }
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                gate.clone(),
                guard_request,
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                BoundedHttpListener::new(
                    listener.tap_io(|stream| {
                        socket2::SockRef::from(&*stream)
                            .set_send_buffer_size(4096)
                            .unwrap();
                    }),
                    std::time::Duration::from_millis(1100),
                ),
                app,
            )
            .await
            .unwrap();
        });
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        socket2::SockRef::from(&client)
            .set_recv_buffer_size(4096)
            .unwrap();
        client
            .write_all(
                format!(
                    "GET /media HTTP/1.1\r\nHost: {address}\r\nRange: bytes=0-\r\nConnection: keep-alive\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        for _ in 0..50 {
            if gate.inflight() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            gate.inflight() > 0,
            "Media body must hold active HTTP status"
        );
        assert!(!gate.begin_shutdown());
        for _ in 0..350 {
            if gate.inflight() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            gate.inflight(),
            0,
            "Zero-window Range response must release its HTTP shutdown guard"
        );
        assert!(gate.begin_shutdown());
        drop(client);
        server.abort();
        fs::remove_file(source).unwrap();
    }

    #[test]
    fn exclusive_same_repo_even_if_ports_or_data_dirs_differ() {
        let dir = std::env::temp_dir().join(format!("volley-runtime-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let first = exclusive_instance(&dir).unwrap();
        assert!(first
            .path
            .to_string_lossy()
            .contains("volley-rust-instance-"));
        assert_eq!(
            exclusive_instance(&dir).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(first);
        let second = exclusive_instance(&dir).unwrap();
        drop(second);
        fs::remove_dir_all(dir).unwrap();
    }
    #[tokio::test]
    async fn idle_or_busy_server_report_guards_graceful_shutdown() {
        let root = std::env::temp_dir().join(format!("volley-busy-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let state = std::sync::Arc::new(crate::AppState {
            repository_root: root.clone(),
            data_root: root.clone(),
            writes_enabled: false,
            analysis_write_lease: None,
            montage: std::sync::Arc::new(crate::montage::MontageManager::new()),
            preparation: std::sync::Arc::new(crate::preparation::PreparationManager::new()),
            preview_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
            touch_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            continuity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            reid_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            identity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            statistics_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            marks_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            quick_reel: std::sync::Arc::new(crate::quick_reel::QuickReelManager::new()),
            inference_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            full_inference: std::sync::Arc::new(crate::inference_full::FullInferenceManager::new()),
        });
        assert!(super::active_job_types(&state).await.is_empty());
        #[cfg(target_os = "linux")]
        {
            use std::time::Duration;
            let common = root.join("snap-common");
            fs::create_dir_all(common.join("refresh-gate")).unwrap();
            let current = common.join("current");
            std::os::unix::fs::symlink("5", &current).unwrap();
            let request = common.join("refresh-gate/request");
            let refresh_gate = Arc::new(ShutdownGate::default());
            let notify = Arc::new(tokio::sync::Notify::new());
            let hold = state.statistics_limit.acquire().await.unwrap();
            let watcher = tokio::spawn(watch_snap_refresh(
                state.clone(),
                refresh_gate.clone(),
                notify.clone(),
                common.clone(),
                current,
                "5".to_owned(),
            ));
            fs::write(&request, "5\n").unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(1200), notify.notified())
                    .await
                    .is_err()
            );
            assert!(refresh_gate.enter().is_some());
            drop(hold);
            tokio::time::timeout(Duration::from_secs(3), notify.notified())
                .await
                .unwrap();
            watcher.await.unwrap();
            assert!(refresh_gate.enter().is_none());
        }
        let hold = state.statistics_limit.acquire().await.unwrap();
        assert_eq!(
            super::active_job_types(&state).await,
            vec!["statistics_processing"]
        );
        let gate = std::sync::Arc::new(ShutdownGate::default());
        let axum::Json(status) = super::rewrite_status(
            axum::extract::State(state.clone()),
            axum::Extension(gate.clone()),
        )
        .await;
        assert!(status.migration_complete);
        assert!(!status.production_ready);
        assert!(!status.shutdown_safe);
        assert_eq!(status.active_jobs, vec!["statistics_processing"]);
        let request = gate.enter().unwrap();
        assert!(
            !try_shutdown(&state, &gate).await,
            "In-flight HTTP request blocks simultaneous SIGTERM"
        );
        drop(request);
        assert!(
            !try_shutdown(&state, &gate).await,
            "Busy CPU worker blocks SIGTERM after HTTP releases"
        );
        drop(hold);
        assert!(try_shutdown(&state, &gate).await);
        assert!(gate.is_draining());
        assert!(
            gate.enter().is_none(),
            "Shutdown barrier rejects new requests after safe confirmation"
        );
        gate.cancel_shutdown();
        let stream_hold = gate.enter().unwrap();
        let status_hold = gate.enter().unwrap();
        let axum::Json(status) = super::rewrite_status(
            axum::extract::State(state.clone()),
            axum::Extension(gate.clone()),
        )
        .await;
        assert!(!status.shutdown_safe);
        assert_eq!(status.active_jobs, vec!["http_responses"]);
        drop(status_hold);
        drop(stream_hold);
        let status_hold = gate.enter().unwrap();
        let axum::Json(status) =
            super::rewrite_status(axum::extract::State(state), axum::Extension(gate.clone())).await;
        assert!(status.shutdown_safe);
        drop(status_hold);
        assert!(gate.enter().is_some());
        fs::remove_dir_all(root).unwrap();
    }
    #[tokio::test]
    async fn streaming_http_body_prevents_shutdown_after_handler_returns() {
        use axum::{body::Body, routing::get, Router};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let gate = Arc::new(ShutdownGate::default());
        let (reader, mut writer) = tokio::io::duplex(1024);
        let pending_reader = Arc::new(std::sync::Mutex::new(Some(reader)));
        let routed_reader = pending_reader.clone();
        let app = Router::new()
            .route(
                "/stream",
                get(move || {
                    let reader = routed_reader.clone();
                    async move {
                        let source = reader.lock().unwrap().take().unwrap();
                        axum::response::Response::new(Body::from_stream(
                            tokio_util::io::ReaderStream::new(source),
                        ))
                    }
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                gate.clone(),
                guard_request,
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
        socket
            .write_all(
                format!(
                    "GET /stream HTTP/1.1\r\nHost: {}\r\nConnection: keep-alive\r\n\r\n",
                    address
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        writer.write_all(b"sample").await.unwrap();
        let mut buffer = [0_u8; 4096];
        let bytes =
            tokio::time::timeout(std::time::Duration::from_secs(3), socket.read(&mut buffer))
                .await
                .unwrap()
                .unwrap();
        assert!(String::from_utf8_lossy(&buffer[..bytes]).contains("200 OK"));
        assert!(
            !gate.begin_shutdown(),
            "Streaming response must keep the request alive after handler return"
        );
        drop(writer);
        drop(socket);
        for _ in 0..40 {
            if gate.inflight() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            gate.begin_shutdown(),
            "Finished stream must release request gate"
        );
        server.abort();
    }

    #[test]
    fn localhost_host_origin_and_fetch_site_gate_prevents_dns_rebinding_and_csrf() {
        use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8875"));
        assert!(validate_local_request(&headers).is_ok());
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:8875"),
        );
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(validate_local_request(&headers).is_ok());
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert_eq!(validate_local_request(&headers), Err(StatusCode::FORBIDDEN));
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-site"));
        assert_eq!(validate_local_request(&headers), Err(StatusCode::FORBIDDEN));
        headers.insert("sec-fetch-site", HeaderValue::from_static("none"));
        assert!(validate_local_request(&headers).is_ok());
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://evil.example"),
        );
        assert_eq!(validate_local_request(&headers), Err(StatusCode::FORBIDDEN));
        headers.remove(header::ORIGIN);
        headers.insert(header::HOST, HeaderValue::from_static("evil.example:8875"));
        assert_eq!(validate_local_request(&headers), Err(StatusCode::FORBIDDEN));
        headers.insert(
            header::HOST,
            HeaderValue::from_static("localhost.evil.example:8875"),
        );
        assert_eq!(validate_local_request(&headers), Err(StatusCode::FORBIDDEN));
        headers.insert(header::HOST, HeaderValue::from_static("localhost:8875"));
        assert!(validate_local_request(&headers).is_ok());
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:0"));
        assert_eq!(validate_local_request(&headers), Err(StatusCode::FORBIDDEN));
        headers.remove(header::HOST);
        assert_eq!(validate_local_request(&headers), Err(StatusCode::FORBIDDEN));
    }
    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_instance_lock() {
        let dir = std::env::temp_dir().join(format!("volley-runtime-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        fs::write(&target, b"DO NOT MODIFY").unwrap();
        let path = lock_path(&dir).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let rejected = exclusive_instance(&dir);
        assert!(rejected.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"DO NOT MODIFY");
        fs::remove_file(path).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
