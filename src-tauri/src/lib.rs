//! Tauri commands: a thin layer between the UI and `watermark-core`.

use base64::Engine as _;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};
use watermark_core::{build_job, build_preview, detect_env, probe, run_job, run_to_completion, Env, JobRegistry, ProbeInfo, Progress, Settings};

#[derive(Default)]
struct AppState {
    registry: Arc<JobRegistry>,
    env: Mutex<Option<Env>>,
}

impl AppState {
    fn env(&self) -> Result<Env, String> {
        self.env.lock().unwrap().clone().ok_or_else(|| "FFmpeg hasn't been found yet.".to_string())
    }
}

/// Run blocking work off the UI thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// Folder next to the app binary, where a bundled FFmpeg would live.
fn bundled_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// Find FFmpeg (optionally at a user-given path) and detect its encoders.
#[tauri::command]
async fn detect_ffmpeg(state: State<'_, AppState>, custom_path: Option<String>) -> Result<Env, String> {
    let env = blocking(move || detect_env(custom_path.as_deref(), bundled_dir().as_deref())).await?;
    *state.env.lock().unwrap() = Some(env.clone());
    Ok(env)
}

#[tauri::command]
async fn probe_video(state: State<'_, AppState>, path: String) -> Result<ProbeInfo, String> {
    let env = state.env()?;
    blocking(move || probe(&env.tools.ffprobe, Path::new(&path))).await
}

fn data_url(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let mime = match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        _ => "image/png",
    };
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

/// Logo thumbnail for the UI.
#[tauri::command]
async fn read_image(path: String) -> Result<String, String> {
    blocking(move || data_url(Path::new(&path))).await
}

static PREVIEW_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Render one frame with the logo applied, exactly as the final encode will.
#[tauri::command]
async fn render_preview(state: State<'_, AppState>, input: String, logo: String, settings: Settings, time: f64) -> Result<String, String> {
    let env = state.env()?;
    blocking(move || {
        let input = PathBuf::from(input);
        let logo = PathBuf::from(logo);
        let info = probe(&env.tools.ffprobe, &input)?;
        let n = PREVIEW_COUNTER.fetch_add(1, Ordering::Relaxed);
        let png = std::env::temp_dir().join(format!("watermark-preview-{}-{n}.png", std::process::id()));
        let args = build_preview(&input, &logo, &settings, &info, time, &png);
        let res = run_to_completion(&env.tools.ffmpeg, &args).and_then(|_| data_url(&png));
        let _ = std::fs::remove_file(&png);
        res
    })
    .await
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobStarted {
    id: String,
    output: String,
    encoder: String,
    notes: Vec<String>,
    command: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobProgress {
    id: String,
    #[serde(flatten)]
    progress: Progress,
}

fn shell_quote(a: &str) -> String {
    if a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=+,@%".contains(c)) {
        a.to_string()
    } else {
        format!("'{}'", a.replace('\'', "'\\''"))
    }
}

/// Watermark one video. Emits `job-started` and `job-progress` events and
/// resolves with the output path when FFmpeg finishes.
#[tauri::command]
async fn start_job(app: AppHandle, state: State<'_, AppState>, id: String, input: String, logo: String, settings: Settings) -> Result<String, String> {
    let env = state.env()?;
    let registry = state.registry.clone();
    blocking(move || {
        let input = PathBuf::from(input);
        let logo = PathBuf::from(logo);
        if !logo.is_file() {
            return Err("The logo file is missing.".into());
        }
        if let Some(dir) = settings.output_dir.as_deref().filter(|d| !d.is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("Can't create the output folder: {e}"))?;
        }
        let info = probe(&env.tools.ffprobe, &input)?;
        let job = build_job(&input, &logo, &settings, &info, &env);
        let command = std::iter::once(env.tools.ffmpeg.to_string_lossy().into_owned())
            .chain(job.args.iter().cloned())
            .map(|a| shell_quote(&a))
            .collect::<Vec<_>>()
            .join(" ");
        let _ = app.emit(
            "job-started",
            JobStarted { id: id.clone(), output: job.output.to_string_lossy().into_owned(), encoder: job.encoder.clone(), notes: job.notes.clone(), command },
        );
        let out = run_job(&registry, &id, &env.tools.ffmpeg, &job, info.duration, |p| {
            let _ = app.emit("job-progress", JobProgress { id: id.clone(), progress: p });
        })?;
        Ok(out.to_string_lossy().into_owned())
    })
    .await
}

#[tauri::command]
fn cancel_job(state: State<'_, AppState>, id: String) -> bool {
    state.registry.cancel(&id)
}

/// Open the folder holding `path` in the file manager.
#[tauri::command]
fn reveal_in_folder(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    let res = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg("-R").arg(&p).spawn()
    } else {
        let dir = p.parent().map(Path::to_path_buf).unwrap_or(p);
        std::process::Command::new("xdg-open").arg(dir).spawn()
    };
    res.map(|_| ()).map_err(|e| format!("Couldn't open the folder: {e}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            detect_ffmpeg,
            probe_video,
            read_image,
            render_preview,
            start_job,
            cancel_job,
            reveal_in_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running the Watermark app");
}
