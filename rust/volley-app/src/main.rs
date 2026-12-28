//! Rust-native Studio HTTP application. The replacement is still incomplete.
mod agent_api;
mod analysis_management;
mod analysis_runs;
#[cfg(test)]
mod api_http_tests;
mod browser_lifecycle;
mod catalog;
mod court_detection;
mod court_touch;
mod cpu_rallies;
mod cpu_retrack;
mod cpu_touches;
#[cfg(test)]
mod gpu_poll;
mod history;
mod inference_clip;
mod inference_evidence;
mod inference_full;
mod inference_fusion;
mod inference_native;
mod inference_stream;
mod montage;
mod montage_material;
mod montage_recognition;
mod native_action_review;
mod native_player_highlights;
mod native_player_statistics;
mod native_player_tracks;
mod native_preview_overlay;
mod native_preview_pose;
mod native_rally_evidence;
mod native_rally_marks;
mod native_rally_preview;
mod native_reid_cache;
mod native_report_montage;
mod native_sdvg_montage;
mod playback;
mod playback_fragments;
mod player_catalog;
mod player_continuity;
mod player_identity;
mod player_montage;
mod player_statistics;
mod pose_inference;
mod preparation;
mod project_guard;
mod project_upload;
mod projects;
mod quick_reel;
mod quick_reel_source;
mod rallies;
mod rally_handoff;
mod rally_marks;
mod rally_training_comparison;
mod reid_group_edits;
mod reid_native;
mod reid_npz;
mod runtime;
mod storage;
mod studio_analysis;
mod studio_pipeline;
mod studio_restart;
mod studio_web;
mod touch_annotation;
mod training_samples;
mod versioned_store;
mod video_edits;

use axum::{
    response::Redirect,
    routing::{get, post},
    serve::ListenerExt,
    Router,
};
use std::{env, error::Error, io, net::SocketAddr, path::PathBuf, sync::Arc};

#[derive(Clone)]
struct AppState {
    repository_root: PathBuf,
    data_root: PathBuf,
    writes_enabled: bool,
    analysis_write_lease: Option<Arc<project_guard::ProjectWriteLease>>,
    montage: Arc<montage::MontageManager>,
    preparation: Arc<preparation::PreparationManager>,
    preview_limit: Arc<tokio::sync::Semaphore>,
    touch_limit: Arc<tokio::sync::Semaphore>,
    continuity_limit: Arc<tokio::sync::Semaphore>,
    reid_limit: Arc<tokio::sync::Semaphore>,
    identity_limit: Arc<tokio::sync::Semaphore>,
    statistics_limit: Arc<tokio::sync::Semaphore>,
    marks_limit: Arc<tokio::sync::Semaphore>,
    quick_reel: Arc<quick_reel::QuickReelManager>,
    inference_limit: Arc<tokio::sync::Semaphore>,
    full_inference: Arc<inference_full::FullInferenceManager>,
}

#[cfg(test)]
fn app(state: Arc<AppState>) -> Router {
    app_with_gate(state, Arc::new(runtime::ShutdownGate::default()))
}
fn app_with_gate(state: Arc<AppState>, gate: Arc<runtime::ShutdownGate>) -> Router {
    Router::new()
        .route("/", get(|| async { Redirect::temporary("/studio") }))
        // This is not /api/health: do not fool the production UI's API gate
        // into believing this partial Rust rewrite is ready.
        .route("/internal/rewrite-status", get(runtime::rewrite_status))
        .route("/api/agent/v1/capabilities", get(agent_api::capabilities))
        .route("/studio", get(studio_web::index))
        .route(
            "/studio/rust",
            get(|| async { Redirect::permanent("/studio") }),
        )
        .route("/studio/volleyball.svg", get(studio_web::volleyball_svg))
        .route(
            "/studio/volleyball-photo.png",
            get(studio_web::volleyball_photo_png),
        )
        .route("/studio/app.js", get(studio_web::js))
        .route("/studio/hash.js", get(studio_web::hash_js))
        .route("/studio/upload.js", get(studio_web::upload_js))
        .route("/studio/playback.js", get(studio_web::playback_js))
        .route("/studio/fragments.js", get(studio_web::fragments_js))
        .route("/studio/editor.js", get(studio_web::editor_js))
        .route("/studio/tasks.js", get(studio_web::tasks_js))
        .route("/studio/overview.js", get(studio_web::overview_js))
        .route("/studio/chain.js", get(studio_web::chain_js))
        .route("/studio/ui.js", get(studio_web::ui_js))
        .route("/studio/lifecycle.js", get(studio_web::lifecycle_js))
        .route(
            "/api/studio/browser-session",
            post(browser_lifecycle::record),
        )
        .route("/studio/tabs.js", get(studio_web::tabs_js))
        .route("/studio/tracks.js", get(studio_web::tracks_js))
        .route("/studio/stats.js", get(studio_web::stats_js))
        .route(
            "/studio/montage-builder.js",
            get(studio_web::montage_builder_js),
        )
        .route(
            "/studio/video-library.js",
            get(studio_web::video_library_js),
        )
        .route("/studio/quick-reel.js", get(studio_web::quick_reel_js))
        .route("/studio/selection.wasm", get(studio_web::selection_wasm))
        .route("/studio/app.css", get(studio_web::css))
        .route("/api/cpu/native/rallies/runs", get(studio_web::runs))
        .route(
            "/api/cpu/native/rallies/overlays",
            get(native_preview_overlay::get),
        )
        .route("/api/gpu/native/overlays", get(native_preview_overlay::gpu))
        .route(
            "/api/cpu/native/rallies/overlay-player-labels",
            get(native_preview_overlay::player_labels),
        )
        .route(
            "/api/studio/stage-files",
            get(studio_pipeline::stage_files::catalog),
        )
        .route("/api/studio/analysis-overview", get(studio_analysis::get))
        .route(
            "/api/studio/analysis-capabilities",
            get(analysis_management::capabilities),
        )
        .route(
            "/api/studio/analysis-rename",
            post(analysis_management::rename),
        )
        .route(
            "/api/studio/analysis-edit",
            post(analysis_management::change),
        )
        .route(
            "/api/studio/pipeline/forecast",
            post(studio_pipeline::forecast::preview),
        )
        .route("/api/studio/pipeline/start", post(studio_pipeline::start))
        .route(
            "/api/studio/pipeline/start-project",
            post(studio_pipeline::start_project),
        )
        .route("/api/studio/pipeline/status", get(studio_pipeline::status))
        .route("/api/studio/pipeline/log", get(studio_pipeline::log))
        .route(
            "/api/studio/pipeline/history",
            get(studio_pipeline::history).post(studio_pipeline::clear_history),
        )
        .route("/api/studio/pipeline/cancel", post(studio_pipeline::cancel))
        .route("/api/studio/restart", post(studio_restart::restart))
        .route(
            "/api/cpu/native/actions/review",
            post(native_action_review::review),
        )
        .route(
            "/api/cpu/native/rallies/marks",
            get(native_rally_marks::get).post(native_rally_marks::set),
        )
        .route("/api/projects", get(projects::get_projects))
        .route("/api/videos", get(catalog::get_videos))
        .route(
            "/api/project-source/upload",
            post(project_upload::upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/api/video-info", get(catalog::get_video_info))
        .route("/api/project-source/lookup", get(project_upload::lookup))
        .route(
            "/api/project-source/native-pick",
            post(projects::native_pick),
        )
        .route("/api/video-source", get(playback::video_source))
        .route(
            "/api/video-edit",
            get(video_edits::get).post(video_edits::set),
        )
        .route("/api/video-court/detect", post(court_detection::detect))
        .route(
            "/api/training/examples",
            get(training_samples::list).post(training_samples::edit),
        )
        .route(
            "/api/training/rally-comparison",
            get(rally_training_comparison::get),
        )
        .route(
            "/api/training/annotations",
            get(touch_annotation::list).post(touch_annotation::edit),
        )
        .route(
            "/api/training/annotations/catalog",
            get(touch_annotation::catalog),
        )
        .route(
            "/api/training/trajectory/calculate",
            axum::routing::post(touch_annotation::trajectory::calculate),
        )
        .route(
            "/api/training/trajectory/types",
            axum::routing::post(touch_annotation::types::calculate),
        )
        .route(
            "/api/video-primary-preview",
            get(preparation::primary_preview::get),
        )
        .route(
            "/api/video-primary-preview/tasks",
            get(preparation::primary_preview::tasks),
        )
        .route("/api/video-view", get(playback::video_view))
        .route("/api/video-media", get(playback::video_media))
        .route(
            "/api/video-fragment",
            get(playback_fragments::video_fragment),
        )
        .route("/api/video-preview", get(playback::video_preview))
        .route("/api/analysis-resources", get(catalog::get_resources))
        .route("/api/analysis-profiles", get(catalog::get_profiles))
        .route("/api/analysis-history", get(history::get_history))
        .route("/api/analysis-runs", get(analysis_runs::get_runs))
        .route("/api/players/library", get(catalog::get_library))
        .route("/api/players/library/native", post(player_catalog::edit))
        .route(
            "/api/players/library/export",
            get(player_catalog::export_library),
        )
        .route(
            "/api/players/library/import",
            post(player_catalog::import_library)
                .layer(axum::extract::DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route(
            "/api/players/native/tracks/reset-project",
            post(native_player_tracks::reset_project),
        )
        .route(
            "/api/players/native/tracks",
            get(native_player_tracks::read).post(native_player_tracks::edit),
        )
        .route(
            "/api/players/native/track-photo",
            get(native_player_tracks::photo),
        )
        .route(
            "/api/cpu/native/ball-extrema",
            post(native_player_tracks::ball_trajectory),
        )
        .route(
            "/api/montage/native/player-highlights",
            post(native_player_highlights::highlights),
        )
        .route("/api/montage/native/sdvg", post(native_sdvg_montage::sdvg))
        .route(
            "/api/montage/native/sdvg/clip",
            post(native_sdvg_montage::upload)
                .layer(axum::extract::DefaultBodyLimit::max(513 * 1024 * 1024)),
        )
        .route(
            "/api/montage/native/game-report",
            post(native_report_montage::report),
        )
        .route(
            "/api/players/native/statistics",
            post(native_player_statistics::statistics),
        )
        .route(
            "/api/players/native/continuity",
            post(native_player_tracks::native_continuity),
        )
        .route(
            "/api/players/native/reid-review",
            post(native_player_tracks::reid_review),
        )
        .route(
            "/api/players/native/reid-groups",
            post(native_player_tracks::reid_preview),
        )
        .route(
            "/api/players/native/embeddings",
            post(native_player_tracks::embeddings),
        )
        .route(
            "/api/players/native/references",
            post(native_player_tracks::references),
        )
        .route(
            "/api/players/native/references/refresh",
            post(native_player_tracks::refresh_reference_features),
        )
        .route(
            "/api/players/native/references/progress",
            get(native_player_tracks::reference_refresh_progress),
        )
        .route(
            "/api/players/native/reference-photo",
            get(native_player_tracks::reference_photo),
        )
        .route(
            "/api/players/library/photo",
            get(native_player_tracks::library_photo),
        )
        .route("/api/project-create", post(projects::create_project))
        .route("/api/project-update", post(projects::update_project))
        .route("/api/project-delete", post(projects::delete_project))
        .route(
            "/api/montage/native/start",
            post(montage::start_native_montage),
        )
        .route("/api/montage/native/status", get(montage::native_status))
        .route("/api/montage/native/plan", post(rallies::preview_selection))
        .route(
            "/api/montage/native/start-from-rally-candidates",
            post(native_rally_preview::start_manual_montage),
        )
        .route("/api/rallies/native/marks", post(rally_marks::marks))
        .route(
            "/api/quick-reel/native/select",
            post(quick_reel::select_sources),
        )
        .route("/api/quick-reel/native/pick", post(quick_reel::native_pick))
        .route(
            "/api/quick-reel/native/upload",
            post(quick_reel::upload_source).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/api/quick-reel/native/release",
            post(quick_reel::release_sources),
        )
        .route("/api/quick-reel/native/start", post(quick_reel::start))
        .route("/api/quick-reel/native/status", get(quick_reel::status))
        .route("/api/quick-reel/native/cancel", post(quick_reel::cancel))
        .route("/api/quick-reel/native/media", get(quick_reel::media))
        .route(
            "/api/inference/native/preflight",
            post(inference_native::preflight),
        )
        .route(
            "/api/inference/native/clip-preview",
            post(inference_clip::clip_preview),
        )
        .route(
            "/api/inference/native/window-scan",
            post(inference_stream::scan),
        )
        .route(
            "/api/inference/native/evidence/save",
            post(inference_evidence::save),
        )
        .route(
            "/api/inference/native/evidence",
            get(inference_evidence::read),
        )
        .route(
            "/api/inference/native/full/start",
            post(inference_full::start),
        )
        .route(
            "/api/inference/native/full/active",
            get(inference_full::active),
        )
        .route(
            "/api/inference/native/full/status",
            get(inference_full::status),
        )
        .route(
            "/api/inference/native/full/cancel",
            post(inference_full::cancel),
        )
        .route("/api/inference/native/fuse", post(inference_fusion::fuse))
        .route(
            "/api/inference/native/fusion",
            get(inference_fusion::manifest),
        )
        .route(
            "/api/cpu/native/retrack",
            post(cpu_retrack::replay).get(cpu_retrack::status),
        )
        .route(
            "/api/cpu/native/touches",
            post(cpu_touches::run).get(cpu_touches::status),
        )
        .route(
            "/api/cpu/native/rallies",
            post(cpu_rallies::run).get(cpu_rallies::status),
        )
        .route(
            "/api/cpu/native/rallies/preview",
            get(native_rally_preview::preview),
        )
        .route(
            "/api/cpu/native/rallies/timeline",
            get(native_rally_preview::timeline),
        )
        .route(
            "/api/players/statistics/native",
            post(player_statistics::statistics),
        )
        .route(
            "/api/players/identity/native",
            post(player_identity::read_or_edit),
        )
        .route(
            "/api/players/reid-native/preview",
            post(reid_native::preview),
        )
        .route(
            "/api/players/reid-native/groups",
            post(reid_group_edits::group_edits),
        )
        .route(
            "/api/players/continuity-preview",
            post(player_continuity::preview),
        )
        .route(
            "/api/montage/native/start-from-run",
            post(montage::start_native_from_run),
        )
        .route("/api/montage/native/cancel", post(montage::native_cancel))
        .route("/api/montage/native/media", get(montage::native_media))
        .route("/api/montage/native/library", get(montage::native_library))
        .route("/api/montage/native/delete", post(montage::native_delete))
        .route(
            "/api/montage/native/audio",
            post(montage::native_upload_audio)
                .layer(axum::extract::DefaultBodyLimit::max(91 * 1024 * 1024)),
        )
        .route(
            "/api/project-preparation",
            get(preparation::get_preparation),
        )
        .route(
            "/api/project-preparation/retry",
            post(preparation::retry_preparation),
        )
        .route(
            "/api/project-preparation/cancel",
            post(preparation::cancel_preparation),
        )
        .with_state(state)
        .layer(axum::Extension(gate.clone()))
        .layer(axum::middleware::from_fn_with_state(
            gate,
            runtime::guard_request,
        ))
}

/// Refuse OS termination when native jobs or in-flight HTTP work remain.
/// Launcher never escalates to SIGKILL: a later SIGTERM may retry once idle.
async fn shutdown_signal(
    state: Arc<AppState>,
    gate: Arc<runtime::ShutdownGate>,
    shutdown_requested: Arc<tokio::sync::Notify>,
) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            loop {
                tokio::select! {
                    _=tokio::signal::ctrl_c()=>{},
                    _=term.recv()=>{},
                    _=shutdown_requested.notified()=>return,
                }
                if runtime::try_shutdown(&state, &gate).await {
                    return;
                }
            }
        }
    }
    loop {
        tokio::select! {
            _ = shutdown_requested.notified() => return,
            _ = tokio::signal::ctrl_c() => {}
        }

        if runtime::try_shutdown(&state, &gate).await {
            return;
        }
    }
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let executable = env::current_exe()?;
    let bundle = executable
        .parent()
        .filter(|dir| cfg!(windows) && runtime::is_portable_bundle(dir, &executable));
    let root = match (bundle, env::var_os("VOLLEY_REPOSITORY_ROOT")) {
        (Some(dir), _) => dir.to_path_buf(),
        (_, Some(path)) => PathBuf::from(path),
        _ => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
    };
    let root = root.canonicalize()?;
    let packaged = env::var_os("VOLLEY_REPOSITORY_ROOT").is_none()
        || runtime::is_portable_bundle(&root, &executable);
    runtime::require_develop_checkout(&root, packaged)?;
    let isolated =
        storage::writable_data_root(&root, bundle.is_some()).map_err(|(_, message)| {
            io::Error::other(format!("Invalid project data root: {}", message.0))
        })?;
    let (data_root, writes_enabled) = match isolated {
        Some(root) => (root, true),
        None => (root.join("results"), false),
    };
    let _instance_guard = runtime::exclusive_instance(&root)?;
    let addr: SocketAddr = env::var("VOLLEY_RUST_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8875".to_owned())
        .parse()?;
    if !addr.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the development server must bind only to loopback",
        )
        .into());
    }

    // Exclusive port listener: cannot create a second instance on the same port.
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let state = Arc::new(AppState {
        repository_root: root,
        data_root,
        writes_enabled,
        analysis_write_lease: None,
        montage: std::sync::Arc::new(montage::MontageManager::new()),
        preparation: std::sync::Arc::new(preparation::PreparationManager::new()),
        preview_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
        touch_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        continuity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        reid_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        identity_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        statistics_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        marks_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        quick_reel: std::sync::Arc::new(quick_reel::QuickReelManager::new()),
        inference_limit: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        full_inference: std::sync::Arc::new(inference_full::FullInferenceManager::new()),
    });
    analysis_management::recover_projects(&state).map_err(|(_, message)| {
        io::Error::other(format!("Analysis recovery failed: {}", message.0))
    })?;
    if state.writes_enabled {
        quick_reel::recover_completed(&state);
        let cleanup_state = state.clone();
        tokio::task::spawn_blocking(move || {
            projects::cleanup_orphaned_deletions(&cleanup_state);
            analysis_management::cleanup_orphaned_deletions(&cleanup_state);
        });
    }
    println!(
        "Volleyball Studio (development, INCOMPLETE): http://{addr}/internal/rewrite-status (isolated writes={writes_enabled})"
    );
    let gate = Arc::new(runtime::ShutdownGate::default());
    let shutdown_requested = Arc::new(tokio::sync::Notify::new());
    tokio::spawn(browser_lifecycle::watch(
        state.clone(),
        gate.clone(),
        shutdown_requested.clone(),
    ));
    #[cfg(target_os = "linux")]
    if let (Some(common), Some(snap), Ok(revision)) = (
        env::var_os("SNAP_COMMON"),
        env::var_os("SNAP"),
        env::var("SNAP_REVISION"),
    ) {
        let current = PathBuf::from(snap).join("../current");
        tokio::spawn(runtime::watch_snap_refresh(
            state.clone(),
            gate.clone(),
            shutdown_requested.clone(),
            PathBuf::from(common),
            current,
            revision,
        ));
    }
    let router = app_with_gate(state.clone(), gate.clone());
    #[cfg(windows)]
    let router = router.route(
        "/internal/windows-shutdown",
        post({
            let state = state.clone();
            let gate = gate.clone();
            let notify = shutdown_requested.clone();
            move |headers: axum::http::HeaderMap| {
                let state = state.clone();
                let gate = gate.clone();
                let notify = notify.clone();
                async move { runtime::windows_shutdown(headers, state, gate, notify).await }
            }
        }),
    );
    axum::serve(
        runtime::BoundedHttpListener::new(
            listener.tap_io(|socket| {
                #[cfg(target_os = "linux")]
                if let Err(error) = runtime::limit_stalled_http_connection(
                    socket,
                    std::time::Duration::from_secs(120),
                ) {
                    eprintln!("Cannot apply bounded TCP stall timeout: {error}");
                }
                #[cfg(not(target_os = "linux"))]
                let _ = socket;
            }),
            std::time::Duration::from_secs(30),
        ),
        router,
    )
    .with_graceful_shutdown(shutdown_signal(state, gate, shutdown_requested))
    .await?;
    Ok(())
}
