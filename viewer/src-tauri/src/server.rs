// The library's HTTP server on 127.0.0.1: the bundled pages, the /api endpoints, the library's
// files (with Range requests, so players can seek), and the JSON files the pages save.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{DefaultBodyLimit, Query, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use tower::ServiceExt;
use tower_http::services::ServeDir;

use crate::library;

// The pages keep reading positions, notes and settings in localStorage, which belongs to the
// origin. The old Python server took the first free port in this range, so taking it the same way
// gives the same origin on each machine.
pub const PORTS: std::ops::RangeInclusive<u16> = 8000..=8020;

const INDEX_HTML: &str = include_str!("../../pages/index.html");
const PLAYER_HTML: &str = include_str!("../../pages/player.html");
const THEMES_CSS: &str = include_str!("../../pages/themes.css");
// The book reader the downloader writes into each book (books/<book>/book/index.html).
const READER_HTML: &str = include_str!("../../../src/oreilly_downloader/core/resources/templates/web_viewer.html");

// The pages name /icon.png as their icon. /favicon.ico is for anything that asks by the
// conventional name. A browser that cached a missing /favicon.ico from the old Python server still
// loads /icon.png, because it's a new URL.
const FAVICON: &[u8] = include_bytes!("../icons/icon.ico");
const ICON_PNG: &[u8] = include_bytes!("../icons/128x128.png");
const BODY_LIMIT: usize = 32 << 20;

// The downloads folder the server reads. The tray menu can switch it while the server runs.
#[derive(Clone)]
pub struct Library(pub Arc<RwLock<PathBuf>>);

impl Library {
    pub fn new(root: PathBuf) -> Self {
        Library(Arc::new(RwLock::new(root)))
    }

    pub fn root(&self) -> PathBuf {
        self.0.read().unwrap().clone()
    }

    pub fn set(&self, root: PathBuf) {
        *self.0.write().unwrap() = root;
    }
}

// app_routes are the ones that need the tray app. They get the same host and origin checks.
pub fn router(lib: Library, app_routes: Router<Library>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route("/index.html", get(|| async { Html(INDEX_HTML) }))
        .route("/player.html", get(|| async { Html(PLAYER_HTML) }))
        .route("/themes.css", get(|| async { ([(header::CONTENT_TYPE, "text/css")], THEMES_CSS) }))
        .route("/favicon.ico", get(|| async { ([(header::CONTENT_TYPE, "image/x-icon")], FAVICON) }))
        .route("/icon.png", get(|| async { ([(header::CONTENT_TYPE, "image/png")], ICON_PNG) }))
        .route("/api/books", get(books))
        .route("/api/media", get(media))
        .route("/api/library_state", get(load_state).post(save_state))
        .merge(app_routes)
        .fallback(files)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn(local_only))
        .layer(middleware::map_response(no_cache))
        .with_state(lib)
}

fn is_local(host: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    matches!(name, "127.0.0.1" | "localhost")
}

// Any page in the browser can send requests to 127.0.0.1. Requests must name this machine as the
// host (which stops DNS rebinding), and writes must come from a local page (which stops other
// sites from saving files).
async fn local_only(req: Request, next: Next) -> Response {
    let headers = req.headers();
    let text = |name| headers.get(name).and_then(|v: &HeaderValue| v.to_str().ok());
    let host_ok = text(header::HOST).is_some_and(is_local);
    let origin_ok = text(header::ORIGIN).is_none_or(|o| o.strip_prefix("http://").is_some_and(is_local));
    let allowed = host_ok && (matches!(*req.method(), Method::GET | Method::HEAD) || origin_ok);
    if !allowed {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

async fn no_cache(mut res: Response) -> Response {
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store, must-revalidate"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(header::EXPIRES, HeaderValue::from_static("0"));
    res
}

pub fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"status": "error", "message": message}))).into_response()
}

fn success() -> Response {
    Json(json!({"status": "success"})).into_response()
}

fn json_body(body: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], body).into_response()
}

// Runs blocking file work off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("library task panicked")
}

async fn books(State(lib): State<Library>) -> Response {
    let root = lib.root();
    Json(blocking(move || library::list_library(&root)).await).into_response()
}

async fn media(State(lib): State<Library>, Query(query): Query<HashMap<String, String>>) -> Response {
    let root = lib.root();
    let folder = query.get("folder").cloned().unwrap_or_default();
    match blocking(move || library::media_detail(&root, &folder)).await {
        Some(detail) => Json(detail).into_response(),
        None => error(StatusCode::NOT_FOUND, "Unknown media folder"),
    }
}

fn state_file(root: &Path) -> PathBuf {
    root.join("library_state.json")
}

async fn load_state(State(lib): State<Library>) -> Response {
    let body = std::fs::read(state_file(&lib.root())).unwrap_or_else(|_| br#"{"version":1,"preferences":{},"reading":[]}"#.to_vec());
    json_body(body)
}

fn save(target: &Path, body: &[u8], object_only: bool) -> Response {
    let data: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    if object_only && !data.is_object() {
        return error(StatusCode::BAD_REQUEST, "progress must be a JSON object");
    }
    match library::write_json(target, &data) {
        Ok(()) => success(),
        Err(e) => {
            log::warn!("Couldn't save {}: {e}", target.display());
            error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())
        }
    }
}

async fn save_state(State(lib): State<Library>, body: Bytes) -> Response {
    if body.is_empty() {
        return error(StatusCode::BAD_REQUEST, "Invalid endpoint");
    }
    save(&state_file(&lib.root()), &body, false)
}

// A book's notes.json, as books/<book>/book/notes.json. None for any other path.
fn notes_file(root: &Path, path: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let ["books", name, "book", "notes.json"] = parts[..] else { return None };
    if matches!(name, "" | "." | "..") || name.contains(['\\', ':']) {
        return None;
    }
    let book = root.join("books").join(name).join("book");
    book.is_dir().then(|| book.join("notes.json"))
}

// Saves the player's progress.json (POST /<audiobooks|courses>/<item>/progress.json) and a book's
// notes.json. Anything else is refused.
async fn save_file(root: PathBuf, path: String, body: Body) -> Response {
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "Request body is too large");
    };
    let first = path.trim_start_matches('/').split('/').next().unwrap_or("");
    if library::media_kind(first).is_some() {
        if let Some(folder) = path.trim_start_matches('/').strip_suffix("/progress.json") {
            return match library::media_item_dir(&root, folder) {
                Some(dir) => save(&dir.join("progress.json"), &body, true),
                None => error(StatusCode::FORBIDDEN, "Invalid media folder"),
            };
        }
    }
    if !body.is_empty() {
        if let Some(target) = notes_file(&root, &path) {
            return save(&target, &body, false);
        }
    }
    error(StatusCode::BAD_REQUEST, "Invalid endpoint")
}

static PACKAGE_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"let (opfFile|ncxFile) = '([^']*)';").expect("static regex"));

// A book's index.html is the reader as it was when the book downloaded. This returns the current
// reader with that book's OPF and NCX paths, so reader fixes reach books downloaded earlier. None
// when the old page doesn't name both paths; it's then served as it is.
fn current_reader(old_page: &Path) -> Option<String> {
    let old = std::fs::read_to_string(old_page).ok()?;
    let path_of = |name: &str| PACKAGE_PATH.captures_iter(&old).find(|c| &c[1] == name).map(|c| c[2].to_string());
    let (opf, ncx) = (path_of("opfFile")?, path_of("ncxFile")?);
    Some(READER_HTML.replace("__OPF_FILE_PLACEHOLDER__", &opf).replace("__NCX_FILE_PLACEHOLDER__", &ncx))
}

// Everything else: files under books/, audiobooks/ and courses/. Nothing else in the library folder
// is served.
async fn files(State(lib): State<Library>, req: Request) -> Response {
    let root = lib.root();
    let path = library::unquote(req.uri().path());
    if req.method() == Method::POST {
        return save_file(root, path, req.into_body()).await;
    }
    if path.ends_with("/book/notes.json") && notes_file(&root, &path).is_some_and(|f| !f.exists()) {
        return json_body(b"[]".to_vec());
    }
    let first = path.trim_start_matches('/').split('/').next().unwrap_or("");
    if first != "books" && library::media_kind(first).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let ["books", name, "book", "index.html"] = path.trim_start_matches('/').split('/').collect::<Vec<_>>()[..] {
        if !matches!(name, "" | "." | "..") {
            if let Some(page) = current_reader(&root.join("books").join(name).join("book").join("index.html")) {
                return Html(page).into_response();
            }
        }
    }
    let mut res = ServeDir::new(root).oneshot(req).await.into_response();

    // mime_guess says audio/m4a, which some players reject. The Python server sent audio/mp4.

    if path.to_lowercase().ends_with(".m4a") && res.headers().contains_key(header::CONTENT_TYPE) {
        res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mp4"));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{downloads, write};

    async fn send(lib: &Library, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> (StatusCode, HashMap<String, String>, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(uri).header("host", "127.0.0.1:8000");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = router(lib.clone(), Router::new()).oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string())).collect();
        (status, headers, to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec())
    }

    #[tokio::test]
    async fn range_requests_and_progress_round_trip() {
        let (_tmp, root) = downloads();
        let lib = Library::new(root.clone());
        let url = "/courses/Course%20A/01%20-%20Intro/01%20-%20Welcome.mp4";

        let (status, headers, body) = send(&lib, "GET", url, &[("range", "bytes=2-5")], "").await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(body, b"2345");
        assert_eq!(headers["content-range"], "bytes 2-5/10");
        assert_eq!(headers["content-type"], "video/mp4");

        let (status, _, body) = send(&lib, "GET", url, &[], "").await;
        assert_eq!((status, body.as_slice()), (StatusCode::OK, &b"0123456789"[..]));

        let (status, _, _) = send(&lib, "GET", url, &[("range", "bytes=50-")], "").await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);

        write(&root.join("library_state.json"), "{}");
        for hidden in ["/courses/%2e%2e/library_state.json", "/library_state.json", "/courses/..%5Clibrary_state.json"] {
            let (status, _, _) = send(&lib, "GET", hidden, &[], "").await;
            assert!(status.is_client_error(), "{hidden}: {status}");
        }

        let (_, headers, _) = send(&lib, "GET", "/audiobooks/Audio%20B/01%20-%20Module/01%20-%20Intro/02%20-%20Chapter%201.m4a", &[], "").await;
        assert_eq!(headers["content-type"], "audio/mp4");

        // Doubled slashes still resolve inside the media folder.
        let (status, _, body) = send(&lib, "GET", "//courses//Course%20A/01%20-%20Intro/01%20-%20Welcome.mp4", &[], "").await;
        assert_eq!((status, body.as_slice()), (StatusCode::OK, &b"0123456789"[..]));
        let (status, _, _) = send(&lib, "GET", "/courses", &[], "").await;
        assert!(status.is_client_error() || status.is_redirection(), "{status}");

        let progress = json!({"last_track": "01 - Intro/01 - Welcome.mp4", "completed": ["01 - Intro/01 - Welcome.mp4"]});
        let (status, _, _) = send(&lib, "POST", "/courses/Course%20A/progress.json", &[], &progress.to_string()).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send(&lib, "POST", "/courses/%2e%2e/progress.json", &[], "{}").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _, _) = send(&lib, "POST", "/courses/Course%20A/progress.json", &[], "[1]").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (_, _, body) = send(&lib, "GET", "/api/media?folder=courses%2FCourse%20A", &[], "").await;
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["progress"], progress);

        let (_, _, body) = send(&lib, "GET", "/api/books", &[], "").await;
        let items: Vec<Value> = serde_json::from_slice(&body).unwrap();
        let course = items.iter().find(|i| i["folder"] == "courses/Course A").unwrap();
        assert_eq!(course["progress"], 33);
    }

    #[tokio::test]
    async fn library_state_and_notes_save_and_load() {
        let (_tmp, root) = downloads();
        let lib = Library::new(root.clone());

        let (_, _, body) = send(&lib, "GET", "/api/library_state", &[], "").await;
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["version"], 1);
        let state = json!({"version": 1, "preferences": {"sort": "title"}, "reading": []});
        let (status, _, _) = send(&lib, "POST", "/api/library_state", &[("origin", "http://127.0.0.1:8000")], &state.to_string()).await;
        assert_eq!(status, StatusCode::OK);
        let (_, _, body) = send(&lib, "GET", "/api/library_state", &[], "").await;
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), state);

        write(&root.join("books/B/book/index.html"), "<html>book</html>");
        write(&root.join("books/R/book/index.html"), "<script>let opfFile = 'OEBPS/content.opf';\nlet ncxFile = 'OEBPS/toc.ncx';</script>");
        let notes_url = "/books/B/book/notes.json";
        let (_, _, body) = send(&lib, "GET", notes_url, &[], "").await;
        assert_eq!(body, b"[]");
        let (status, _, _) = send(&lib, "POST", notes_url, &[], r#"[{"text":"hi"}]"#).await;
        assert_eq!(status, StatusCode::OK);
        let (_, _, body) = send(&lib, "GET", notes_url, &[], "").await;
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!([{"text": "hi"}]));
        // A page that doesn't name its package files is served as it is.
        let (_, _, body) = send(&lib, "GET", "/books/B/book/index.html", &[], "").await;
        assert_eq!(body, b"<html>book</html>");
        // A reader page is replaced by the current reader, keeping the book's package paths.
        let (status, headers, body) = send(&lib, "GET", "/books/R/book/index.html?ch=ch01.html", &[], "").await;
        let page = String::from_utf8(body).unwrap();
        assert_eq!(status, StatusCode::OK);
        assert!(headers["content-type"].starts_with("text/html"));
        assert!(page.contains("let opfFile = 'OEBPS/content.opf';") && page.contains("let ncxFile = 'OEBPS/toc.ncx';"));
        assert!(page.contains("Offline Book Reader") && !page.contains("PLACEHOLDER"));
        assert!(page.contains(r#"href="/icon.png""#), "the reader names the app icon");
        assert!(root.join("library_state.json").is_file());

        for bad in ["/books/../book/notes.json", "/books/B/x/book/notes.json", "/books/Missing/book/notes.json", "/data/B/book/notes.json", "/somewhere.json"] {
            let (status, _, _) = send(&lib, "POST", bad, &[], "[]").await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test]
    async fn refuses_foreign_hosts_and_cross_site_writes() {
        let (_tmp, root) = downloads();
        let lib = Library::new(root);
        let req = Request::builder().uri("/api/books").header("host", "evil.example:8000").body(Body::empty()).unwrap();
        assert_eq!(router(lib.clone(), Router::new()).oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
        let (status, _, _) = send(&lib, "POST", "/api/library_state", &[("origin", "https://evil.example")], "{}").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _, _) = send(&lib, "POST", "/api/library_state", &[("origin", "http://localhost:8000")], "{}").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn serves_the_bundled_pages() {
        let (_tmp, root) = downloads();
        let lib = Library::new(root);
        for page in ["/", "/index.html", "/player.html"] {
            let (status, headers, body) = send(&lib, "GET", page, &[], "").await;
            assert_eq!(status, StatusCode::OK, "{page}");
            assert!(String::from_utf8(body).unwrap().contains(r#"<link rel="icon" type="image/png" href="/icon.png">"#), "{page}");
            assert!(headers["content-type"].starts_with("text/html"));
            assert_eq!(headers["cache-control"], "no-cache, no-store, must-revalidate");
        }
        let (status, headers, body) = send(&lib, "GET", "/favicon.ico", &[], "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "image/x-icon");
        assert_eq!(body, FAVICON);
        let (status, headers, body) = send(&lib, "GET", "/icon.png", &[], "").await;
        assert_eq!((status, headers["content-type"].as_str()), (StatusCode::OK, "image/png"));
        assert_eq!(body, ICON_PNG);
    }

    #[tokio::test]
    async fn every_theme_and_font_in_the_pickers_is_defined() {
        let (_tmp, root) = downloads();
        let (status, headers, body) = send(&Library::new(root), "GET", "/themes.css", &[], "").await;
        assert_eq!((status, headers["content-type"].as_str()), (StatusCode::OK, "text/css"));
        let css = String::from_utf8(body).unwrap();
        let picker = INDEX_HTML.split_once(r#"<select id="theme-select""#).unwrap().1.split_once("</select>").unwrap().0;
        let names: Vec<_> = picker.split(r#"<option value=""#).skip(1).map(|o| o.split_once('"').unwrap().0).collect();
        assert_eq!(names, ["dark", "light", "dracula", "catppuccin", "sepia"]);

        // Dark is the :root default. The others must set every colour that dark sets.
        let tokens = |block: &str| -> Vec<String> {
            let body = css.split_once(&format!("{block} {{")).unwrap_or_else(|| panic!("no {block}")).1.split_once('}').unwrap().0;
            body.lines().filter_map(|l| l.trim().split_once(':')).map(|(k, _)| k.to_string()).filter(|k| k != "scrollbar-color").collect()
        };
        for name in &names[1..] {
            assert_eq!(tokens(&format!("[data-theme=\"{name}\"]")), tokens(":root"), "{name}");
        }
        for font in ["system", "serif", "mono"] {
            assert!(INDEX_HTML.contains(&format!("['{font}', ")), "{font}");
            assert_eq!(tokens(&format!("[data-font=\"{font}\"]")), ["--ui-font", "--heading-font"], "{font}");
        }
        for page in [INDEX_HTML, PLAYER_HTML] {
            assert!(page.contains(r#"href="/themes.css""#));
        }
    }

    // The settings screen writes the values that the reader and the player read when they open.
    #[test]
    fn settings_match_the_reader_and_the_player() {
        let options = |key: &str| -> Vec<&str> {
            let line = INDEX_HTML.lines().find(|l| l.contains(&format!("stored('{key}'"))).unwrap_or_else(|| panic!("no {key}"));
            line.split("[['").nth(1).map_or(vec!["small", "medium", "large"], |list| {
                list.split("], ['").map(|o| o.split('\'').next().unwrap()).collect()
            })
        };
        for (key, setter, count) in [
            ("reader-theme", "setReaderTheme", 3),
            ("reader-fontfamily", "setFontFamily", 3),
            ("reader-fontsize-name", "setFontSize", 3),
            ("reader-width-name", "setReaderWidth", 3),
        ] {
            assert!(READER_HTML.contains(&format!("localStorage.getItem('{key}')")), "{key}");
            let values = options(key);
            assert_eq!(values.len(), count, "{key}");
            for value in values {
                assert!(READER_HTML.contains(&format!("onclick=\"{setter}('{value}')\"")), "{key} {value}");
            }
        }
        assert!(INDEX_HTML.contains("stored('player-rate'") && PLAYER_HTML.contains("localStorage.getItem('player-rate')"));
        let rates = INDEX_HTML.split_once("options: ['0.75'").unwrap().1.split_once(']').unwrap().0;
        for rate in format!("'0.75'{rates}").split(", ") {
            assert!(PLAYER_HTML.contains(&format!("<option value=\"{}\">", rate.trim_matches('\''))), "{rate}");
        }
    }

    #[tokio::test]
    async fn app_routes_refuse_other_sites() {
        let (_tmp, root) = downloads();
        let app = router(Library::new(root), Router::new().route("/api/app", get(|| async { "ok" }).post(|| async { "ok" })));
        for (method, host, origin, expected) in [
            ("GET", "localhost:8000", "http://localhost:8000", StatusCode::OK),
            ("POST", "localhost:8000", "http://localhost:8000", StatusCode::OK),
            ("POST", "localhost:8000", "https://evil.example", StatusCode::FORBIDDEN),
            ("GET", "evil.example", "http://localhost:8000", StatusCode::FORBIDDEN),
        ] {
            let req = Request::builder().method(method).uri("/api/app").header("host", host).header("origin", origin).body(Body::empty()).unwrap();
            assert_eq!(app.clone().oneshot(req).await.unwrap().status(), expected, "{method} {host} {origin}");
        }
    }
}
