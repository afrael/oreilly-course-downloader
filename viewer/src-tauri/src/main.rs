// The offline library as a tray app (Windows) and menu bar app (macOS). It serves the library on
// 127.0.0.1 from inside this process and opens it in the default browser.

// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod covers;
mod library;
mod resources;
mod server;

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, RunEvent, Wry};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_log::{RotationStrategy, Target, TargetKind, TimezoneStrategy};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

const APP_NAME: &str = "Offline Library";
const LOG_NAME: &str = "offline-library";

struct Tray {
    library: server::Library,
    status: MenuItem<Wry>,
    rebuild: MenuItem<Wry>,
    login: CheckMenuItem<Wry>,
    url: Option<String>,
}

const REBUILD_LABEL: &str = "Rebuild library";

// Updates an old layout, lists each course's PDFs and links, and makes missing course thumbnails. The item is disabled while it runs, so it can't start twice.
fn rebuild_library(app: &AppHandle) {
    let tray = app.state::<Tray>();
    if !tray.rebuild.is_enabled().unwrap_or(true) {
        return;
    }
    let _ = tray.rebuild.set_enabled(false);
    let _ = tray.rebuild.set_text("Rebuilding library…");
    let root = tray.library.root();
    let app = app.clone();
    std::thread::spawn(move || {
        log::info!("Rebuilding {}", root.display());
        migrate(&app, &root);
        let problems = resources::rebuild(&root);
        if !problems.is_empty() {
            notify(&app, &format!("Couldn't update the resources of: {}.", problems.join("; ")));
        }
        let message = match covers::rebuild(&root, covers::find_ffmpeg().as_deref()) {
            Err(err) => err,
            Ok(done) if done.made == 0 && done.failed.is_empty() => "Library rebuilt. Every course already has a thumbnail.".to_string(),
            Ok(done) => {
                let mut text = format!("Library rebuilt. Created {} course thumbnail(s).", done.made);
                if !done.failed.is_empty() {
                    text.push_str(&format!(" FFmpeg couldn't read a video in: {}.", done.failed.join(", ")));
                }
                text + " Reload the library page to see them."
            }
        };
        log::info!("{message}");
        let _ = app.notification().builder().title(APP_NAME).body(&message).show();
        let tray = app.state::<Tray>();
        let _ = tray.rebuild.set_text(REBUILD_LABEL);
        let _ = tray.rebuild.set_enabled(true);
    });
}

// Shows a notification and keeps it in the log, since a notification is gone once dismissed.
fn notify(app: &AppHandle, body: &str) {
    log::warn!("{body}");
    let _ = app.notification().builder().title(APP_NAME).body(body).show();
}

fn open_log(app: &AppHandle) {
    let Ok(dir) = app.path().app_log_dir() else { return };
    let file = dir.join(format!("{LOG_NAME}.log"));
    if let Err(err) = app.opener().open_path(file.to_string_lossy(), None::<&str>) {
        notify(app, &format!("Couldn't open the log at {}: {err}", file.display()));
    }
}

fn open_library(app: &AppHandle) {
    match &app.state::<Tray>().url {
        Some(url) => {
            let _ = app.opener().open_url(url, None::<&str>);
        }
        None => notify(app, "The library isn't running: every port from 8000 to 8020 is in use."),
    }
}

// The chosen folder is saved here, one line.
fn saved_choice(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("library-folder.txt"))
}

// The downloads folder holds books/, audiobooks/ and courses/. Choosing one of those works too.
fn normalize(dir: PathBuf) -> PathBuf {
    match dir.parent() {
        Some(parent) if !has_library(&dir) && has_library(parent) => parent.to_path_buf(),
        _ => dir,
    }
}

// Brings an old-layout library up to date and says what it couldn't move.
fn migrate(app: &AppHandle, root: &Path) {
    let problems = library::migrate(root);
    if !problems.is_empty() {
        notify(app, &format!("Couldn't fully update the library layout: {}.", problems.join("; ")));
    }
}

fn has_library(root: &Path) -> bool {
    root.join("books").is_dir() || root.join("audiobooks").is_dir() || root.join("courses").is_dir()
}

// The saved choice, then OREILLY_LIBRARY_DIR, then the repo's downloads/ folder (the app is built
// from the repo on each machine, so that path exists there).
fn initial_root(app: &AppHandle) -> PathBuf {
    let saved = saved_choice(app).and_then(|f| std::fs::read_to_string(f).ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let dir = saved
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("OREILLY_LIBRARY_DIR").map(PathBuf::from))
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("downloads"));
    normalize(dir)
}

fn status_text(root: &Path) -> String {
    let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
    if has_library(root) {
        format!("Library: {name}")
    } else {
        format!("No library in {name}")
    }
}

// Drops done when the picker closes and the choice is saved.
fn choose_folder(app: &AppHandle, done: Option<tokio::sync::oneshot::Sender<()>>) {
    let app = app.clone();
    app.dialog().file().set_title("Choose the downloads folder (it holds books, audiobooks and courses)").pick_folder({
        let app = app.clone();
        move |picked| {
            let _done = done;
            let Some(dir) = picked.and_then(|p| p.into_path().ok()) else { return };
            let root = normalize(dir);
            if !has_library(&root) {
                notify(&app, &format!("{} has no books, audiobooks or courses folder.", root.display()));
                return;
            }
            migrate(&app, &root);
            let saved = saved_choice(&app).and_then(|file| {
                std::fs::create_dir_all(file.parent()?).ok()?;
                std::fs::write(&file, root.to_string_lossy().as_bytes()).ok()
            });
            if saved.is_none() {
                notify(&app, "Couldn't save the folder choice, so it lasts until Quit.");
            }
            let tray = app.state::<Tray>();
            tray.library.set(root.clone());
            let _ = tray.status.set_text(status_text(&root));
            log::info!("Library folder is now {}", root.display());
        }
    });
}

fn starts_at_login(app: &AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

fn set_start_at_login(app: &AppHandle, on: bool) {
    if on != starts_at_login(app) {
        let autostart = app.autolaunch();
        if let Err(err) = if on { autostart.enable() } else { autostart.disable() } {
            notify(app, &format!("Couldn't change Start at login: {err}"));
        }
    }
    let _ = app.state::<Tray>().login.set_checked(starts_at_login(app));
}

fn app_info(app: &AppHandle, library: &server::Library) -> Response {
    Json(json!({"folder": library.root().display().to_string(), "startAtLogin": starts_at_login(app)})).into_response()
}

// The settings screen's side of the tray menu. A page can only ask for the folder picker. It can't
// name a folder, so it can't make the server read from anywhere the user didn't pick.
async fn app_action(app: AppHandle, library: server::Library, request: Value) -> Response {
    match (request["action"].as_str(), request["on"].as_bool()) {
        (Some("start-at-login"), Some(on)) => set_start_at_login(&app, on),
        (Some("choose-folder"), _) => {
            let (done, closed) = tokio::sync::oneshot::channel();
            choose_folder(&app, Some(done));
            let _ = closed.await;
        }
        (Some("rebuild"), _) => rebuild_library(&app),
        (Some("open-log"), _) => open_log(&app),
        _ => return server::error(StatusCode::BAD_REQUEST, "Unknown action"),
    }
    app_info(&app, &library)
}

fn app_routes(app: &AppHandle) -> Router<server::Library> {
    let (reader, writer) = (app.clone(), app.clone());
    Router::new().route(
        "/api/app",
        get(move |State(library): State<server::Library>| async move { app_info(&reader, &library) })
            .post(move |State(library): State<server::Library>, Json(request): Json<Value>| app_action(writer, library, request)),
    )
}

// Binds the first free port now, so a failure shows in the menu right away, then serves on Tauri's
// runtime. Returns the library's URL.
fn start_server(app: &AppHandle, library: server::Library) -> Option<String> {
    let bound = server::PORTS.clone().find_map(|port| {
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).ok()?;
        listener.set_nonblocking(true).ok()?;
        Some((listener, port))
    });
    let Some((listener, port)) = bound else {
        notify(app, "Couldn't start the library: every port from 8000 to 8020 is in use.");
        return None;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => axum::serve(listener, server::router(library, app_routes(&app))).await,
            Err(err) => Err(err),
        };
        if let Err(err) = result {
            notify(&app, &format!("The library server stopped: {err}. Restart the app."));
        }
    });
    Some(format!("http://127.0.0.1:{port}/"))
}

fn tray_icon() -> tauri::Result<Image<'static>> {
    // macOS draws the template icon in the menu bar's color (icon_templated); Windows shows the
    // color icon.

    if cfg!(target_os = "macos") {
        Image::from_bytes(include_bytes!("../icons/tray-template.png"))
    } else {
        Image::from_bytes(include_bytes!("../icons/32x32.png"))
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| open_library(app)))
        .plugin(tauri_plugin_autostart::Builder::new().app_name(APP_NAME).args(["--autostart"]).build())
        .plugin(
            tauri_plugin_log::Builder::new()
                .clear_targets()
                .target(Target::new(TargetKind::LogDir { file_name: Some(LOG_NAME.into()) }))
                .level(log::LevelFilter::Warn)
                .level_for("offline_library", log::LevelFilter::Info)
                .timezone_strategy(TimezoneStrategy::UseLocal)
                .max_file_size(1_000_000)
                .rotation_strategy(RotationStrategy::KeepOne)
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let root = initial_root(app.handle());
            migrate(app.handle(), &root);
            let library = server::Library::new(root.clone());
            let url = start_server(app.handle(), library.clone());
            let status_line = if url.is_some() { status_text(&root) } else { "No free port from 8000 to 8020".to_string() };
            if let Some(url) = &url {
                log::info!("Serving {} at {url}", root.display());
            }
            let status = MenuItem::with_id(app, "status", status_line, false, None::<&str>)?;
            let login = CheckMenuItem::with_id(app, "login", "Start at login", true, starts_at_login(app.handle()), None::<&str>)?;
            let rebuild = MenuItem::with_id(app, "rebuild", REBUILD_LABEL, true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &status,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "open", "Open library", true, None::<&str>)?,
                    &MenuItem::with_id(app, "folder", "Choose library folder…", true, None::<&str>)?,
                    &rebuild,
                    &MenuItem::with_id(app, "log", "Open log", true, None::<&str>)?,
                    &PredefinedMenuItem::separator(app)?,
                    &login,
                    &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
                ],
            )?;
            let serving = url.is_some();
            app.manage(Tray { library, status, rebuild, login, url });

            TrayIconBuilder::with_id("main")
                .tooltip(APP_NAME)
                .icon_templated(tray_icon()?)
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(move |app, event| match event.id().as_ref() {
                    "open" => open_library(app),
                    "folder" => choose_folder(app, None),
                    "log" => open_log(app),
                    "rebuild" => rebuild_library(app),
                    "login" => set_start_at_login(app, !starts_at_login(app)),

                    // Saves write through temporary files, so stopping mid-request can't tear one.

                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;

            // A start at login stays in the tray. Starting it by hand opens the library.

            if serving && !std::env::args().any(|a| a == "--autostart") {
                open_library(app.handle());
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the tray app")
        // Only Quit (app.exit) ends the app.
        .run(|_app, event| {
            if let RunEvent::ExitRequested { code: None, api, .. } = event {
                api.prevent_exit();
            }
        });
}
