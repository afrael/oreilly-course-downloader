// The library's folder layout and what the pages read from it: book metadata and covers, the
// audiobook and course scan, and playback progress. Ported from library_serve.py.template.
//
// `root` is the downloads folder: library_state.json, books/<book>/book/, audiobooks/<item>/ and
// courses/<item>/. docs/library-format.md describes it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use regex::Regex;
use serde_json::{json, Map, Value};

pub const MEDIA_KINDS: [(&str, &str); 2] = [("audiobooks", "audiobook"), ("courses", "course")];

pub fn media_kind(prefix: &str) -> Option<&'static str> {
    MEDIA_KINDS.iter().find(|(p, _)| *p == prefix).map(|(_, kind)| *kind)
}

fn is_media(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".mp4") || lower.ends_with(".m4a")
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

// Keyword rules for O'Reilly's topic list, in the library page's category order.
// ponytail: keyword matching misses titles with no telling word; the drawer override covers those.
const CATEGORY_KEYWORDS: [(&str, &str); 11] = [
    ("Cloud Computing", r"cloud|aws|amazon web services|azure|gcp|google cloud|serverless"),
    ("Data Engineering", r"sql|nosql|databases?|postgres(?:ql)?|mysql|mongodb|redis|data engineer(?:ing)?|databricks|spark|kafka|etl|data pipelines?|data warehouses?|data lakes?|data-intensive|snowflake|dbt|airflow"),
    ("Data Science", r"data science|data scientists?|statistics|pandas|data analysis|data analytics|data visualization|tableau|power bi|excel"),
    ("AI & ML", r"ai|artificial intelligence|machine learning|deep learning|llms?|genai|generative|agents?|agentic|rag|neural networks?|nlp|gpt|chatgpt|claude|prompts?|prompting|mcp|langchain|pytorch|tensorflow|evals"),
    ("Programming Languages", r"python|java|javascript|typescript|golang|rust|ruby|kotlin|swift|scala|php|haskell|programming|coding"),
    ("Software Architecture", r"architecture|architects?|system design|microservices?|distributed systems?|domain-driven|event-driven|design patterns|c4 model|togaf|software engineering|software engineers?|clean code|refactoring"),
    ("IT/Ops", r"devops|kubernetes|docker|linux|sre|site reliability|terraform|ansible|networking|observability|monitoring|ci/cd|sysadmin|comptia|ccna"),
    ("Security", r"security|cybersecurity|hacking|hackers?|penetration testing|pentesting|cryptography|malware|zero trust|owasp|cissp"),
    ("Design", r"ux|ui|user experience|user interface|figma|graphic design|web design|typography|design thinking"),
    ("Business", r"invest(?:ing|ors?|ments?)?|stocks?|trading|traders?|options|finance|financial|markets?|etfs?|project management|product management|marketing|sales|accounting|economics|entrepreneurs?|startups?"),
    ("Soft Skills", r"communication|communicate|critical thinking|influenc(?:e|ing)|storytelling|leadership|negotiat\w*|presentations?|public speaking|careers?|productivity|introduce yourself|confidence|listening"),
];

static CATEGORY_PATTERNS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    CATEGORY_KEYWORDS.iter().map(|(cat, kw)| (*cat, re(&format!(r"(?i)\b(?:{kw})\b")))).collect()
});

// The category whose keywords match best, or "" when none match. A title hit counts ten
// description hits. Ties go to the category listed first.
pub fn guess_category(title: &str, description: &str) -> &'static str {
    let mut best = ("", 0);
    for (cat, pattern) in CATEGORY_PATTERNS.iter() {
        let score = 10 * pattern.find_iter(title).count() + pattern.find_iter(description).count();
        if score > best.1 {
            best = (cat, score);
        }
    }
    best.0
}

// Percent-encodes like Python's urllib.parse.quote: keeps letters, digits, "_.-~" and "/".
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// Natural order: "2 - Early" before "10 - Deep". Text and number parts alternate, starting with
// text, so two keys always compare like with like.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Text(String),
    Num(usize, String),
}

static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"\d+"));

fn natural_key(text: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut last = 0;
    for m in DIGITS.find_iter(text) {
        parts.push(Part::Text(text[last..m.start()].to_lowercase()));
        let digits = m.as_str().trim_start_matches('0');
        parts.push(Part::Num(digits.len(), digits.to_string()));
        last = m.end();
    }
    parts.push(Part::Text(text[last..].to_lowercase()));
    parts
}

static INDEX_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"^\d+\s*-\s*"));

pub(crate) fn strip_index(name: &str) -> String {
    INDEX_PREFIX.replace(name, "").into_owned()
}

// A .mp4/.m4a file's length in seconds from its "mvhd" header, or 0 if it can't be read. Walks the
// top-level boxes to "moov" (seeking past "mdat"), then moov's children to "mvhd".
pub fn mp4_duration(path: &Path) -> f64 {
    read_mvhd(path).unwrap_or(0.0)
}

fn read_mvhd(path: &Path) -> Option<f64> {
    let mut f = fs::File::open(path).ok()?;
    let (mut pos, mut limit) = (0u64, f.metadata().ok()?.len());
    let mut buf = [0u8; 12];
    while pos + 8 <= limit {
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut buf[..8]).ok()?;
        let mut size = u32::from_be_bytes(buf[..4].try_into().ok()?) as u64;
        let kind: [u8; 4] = buf[4..8].try_into().ok()?;
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut buf[..8]).ok()?;
            size = u64::from_be_bytes(buf[..8].try_into().ok()?);
            header = 16;
        } else if size == 0 {
            size = limit - pos;
        }
        if size < header {
            break;
        }
        if &kind == b"moov" {
            limit = pos.saturating_add(size);
            pos += header;
            continue;
        }
        if &kind == b"mvhd" {
            f.read_exact(&mut buf[..4]).ok()?;
            let (timescale, duration) = if buf[0] == 1 {
                f.seek(SeekFrom::Current(16)).ok()?;
                f.read_exact(&mut buf[..12]).ok()?;
                (u32::from_be_bytes(buf[..4].try_into().ok()?), u64::from_be_bytes(buf[4..12].try_into().ok()?))
            } else {
                f.seek(SeekFrom::Current(8)).ok()?;
                f.read_exact(&mut buf[..8]).ok()?;
                (u32::from_be_bytes(buf[..4].try_into().ok()?), u32::from_be_bytes(buf[4..8].try_into().ok()?) as u64)
            };
            return Some(if timescale == 0 { 0.0 } else { duration as f64 / timescale as f64 });
        }
        pos = pos.saturating_add(size);
    }
    None
}

type FileKey = (PathBuf, SystemTime, u64);

// ponytail: grows by one entry per changed file for the app's lifetime; prune it if that matters.
static DURATIONS: LazyLock<Mutex<HashMap<FileKey, f64>>> = LazyLock::new(Default::default);

// mp4_duration, reused until the file's size or mtime changes (for example, a download finishes).
fn cached_duration(path: &Path) -> f64 {
    let Ok(meta) = fs::metadata(path) else { return 0.0 };
    let key = (path.to_path_buf(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len());
    if let Some(d) = DURATIONS.lock().unwrap().get(&key) {
        return *d;
    }
    #[cfg(test)]
    tests::DURATION_READS.lock().unwrap().push(path.to_path_buf());
    let d = mp4_duration(path);
    DURATIONS.lock().unwrap().insert(key, d);
    d
}

// Media files under item_dir as "/"-separated relative paths, in natural order. Like os.walk, it
// doesn't descend into linked folders.
pub(crate) fn list_tracks(item_dir: &Path) -> Vec<String> {
    list_files(item_dir, is_media)
}

pub(crate) fn list_files(item_dir: &Path, wanted: fn(&str) -> bool) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, wanted: fn(&str) -> bool, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else { continue };
            let child = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&entry.path(), &child, wanted, out);
            } else if wanted(&name) {
                out.push(child);
            }
        }
    }
    let mut tracks = Vec::new();
    walk(item_dir, "", wanted, &mut tracks);
    tracks.sort_by_cached_key(|t| natural_key(t));
    tracks
}

fn read_progress(item_dir: &Path) -> Map<String, Value> {
    fs::read_to_string(item_dir.join("progress.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

// The title.txt the downloader saves, else the folder name. A folder name can't hold characters
// like ":" and is cut at 80 characters.
pub(crate) fn media_title(item_dir: &Path) -> String {
    let saved = fs::read_to_string(item_dir.join("title.txt")).unwrap_or_default();
    match saved.trim_start_matches('\u{feff}').lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(title) => title.to_string(),
        None => item_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

// Percent watched, weighted by each track's length. Completed tracks count in full, other tracks up
// to their saved position. Only an all-completed item reaches 100. Falls back to counting tracks when
// no length is known.
pub fn progress_percent(progress: &Map<String, Value>, durations: &[(String, f64)]) -> i64 {
    let names: HashSet<&str> = durations.iter().map(|(t, _)| t.as_str()).collect();
    let done: HashSet<&str> = match progress.get("completed") {
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).filter(|t| names.contains(t)).collect(),
        _ => HashSet::new(),
    };
    if done.len() == names.len() {
        return 100;
    }
    let positions = progress.get("positions").and_then(Value::as_object);
    let total: f64 = durations.iter().map(|(_, d)| d).sum();
    let mut percent = if total > 0.0 {
        let watched: f64 = durations
            .iter()
            .map(|(track, length)| {
                if done.contains(track.as_str()) {
                    return *length;
                }
                let pos = positions.and_then(|p| p.get(track)).and_then(Value::as_f64).unwrap_or(0.0);
                pos.max(0.0).min(*length)
            })
            .sum();
        (watched * 100.0 / total) as i64
    } else {
        (done.len() * 100 / names.len()) as i64
    };
    percent = percent.min(99);
    if percent == 0 && (!done.is_empty() || progress.get("last_track").is_some_and(truthy)) {
        percent = 1;
    }
    percent
}

fn subfolders(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

// Every audiobook and course folder that holds at least one media file.
pub fn scan_media(root: &Path) -> Vec<Value> {
    let mut items = Vec::new();
    for (prefix, kind) in MEDIA_KINDS {
        let mut names = subfolders(&root.join(prefix));
        names.sort_by_key(|n| n.to_lowercase());
        for name in names {
            let item_dir = root.join(prefix).join(&name);
            let tracks = list_tracks(&item_dir);
            if tracks.is_empty() {
                continue;
            }
            let progress = read_progress(&item_dir);
            let title = media_title(&item_dir);
            let durations: Vec<(String, f64)> = tracks.iter().map(|t| (t.clone(), cached_duration(&item_dir.join(t)))).collect();
            let total: f64 = durations.iter().map(|(_, d)| d).sum();
            let noun = if kind == "audiobook" { "chapters" } else { "videos" };
            let cover_url = if item_dir.join("cover.jpg").is_file() { format!("/{}", quote(&format!("{prefix}/{name}/cover.jpg"))) } else { String::new() };
            let last_played = progress.get("updated").filter(|v| truthy(v)).cloned().unwrap_or(json!(0));
            items.push(json!({
                "type": kind,
                "folder": format!("{prefix}/{name}"),
                "title": title,
                "author": "Unknown",
                "publisher": "Unknown",
                "date": "",
                "year": "",
                "description": format!("{} {noun} available offline.", tracks.len()),
                "category": guess_category(&title, ""),
                "cover_url": cover_url,
                "track_count": tracks.len(),
                "duration": total.round_ties_even() as i64,
                "progress": progress_percent(&progress, &durations),
                "last_played": last_played,
                "resources": crate::resources::list(&item_dir, &format!("{prefix}/{name}")),
            }));
        }
    }
    items
}

static NON_ALNUM: LazyLock<Regex> = LazyLock::new(|| re(r"[^a-z0-9]+"));

fn normalize_title(text: &str) -> String {
    NON_ALNUM.replace_all(&text.to_lowercase(), " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

// Gives audiobooks without a cover the cover of the downloaded book whose title they contain.
// Matching is whole-word containment on normalized titles. The longest matching title wins, and
// titles under 8 characters are ignored so short names like "AI" don't match everything.
pub fn borrow_book_covers(items: &mut [Value], books: &[Value]) {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let mut candidates: Vec<(String, String)> = Vec::new();
    for book in books {
        let cover = text(book, "cover_url");
        if cover.is_empty() {
            continue;
        }
        let folder = text(book, "folder");
        let names: HashSet<String> = [text(book, "title"), folder.rsplit('/').next().unwrap_or("").to_string()].into();
        for name in names {
            let norm = normalize_title(&name);
            if norm.len() >= 8 {
                candidates.push((norm, cover.clone()));
            }
        }
    }
    candidates.sort_by_key(|(norm, _)| std::cmp::Reverse(norm.len()));
    for item in items.iter_mut() {
        if text(item, "type") != "audiobook" || !text(item, "cover_url").is_empty() {
            continue;
        }
        let title = format!(" {} ", normalize_title(&text(item, "title")));
        if let Some((_, cover)) = candidates.iter().find(|(norm, _)| title.contains(&format!(" {norm} "))) {
            item["cover_url"] = json!(cover);
        }
    }
}

// Resolves "courses/<name>" or "audiobooks/<name>" to its folder. Rejects anything else.
pub fn media_item_dir(root: &Path, folder: &str) -> Option<PathBuf> {
    let (prefix, name) = folder.split_once('/').unwrap_or((folder, ""));
    media_kind(prefix)?;
    if matches!(name, "" | "." | "..") || name.contains(['/', '\\']) || (cfg!(windows) && name.contains(':')) {
        return None;
    }
    let base = fs::canonicalize(root.join(prefix)).ok()?;
    let path = fs::canonicalize(base.join(name)).ok()?;
    (path.parent() == Some(base.as_path()) && path.is_dir()).then_some(path)
}

// The playlist and saved progress for one audiobook or course.
pub fn media_detail(root: &Path, folder: &str) -> Option<Value> {
    let item_dir = media_item_dir(root, folder)?;
    let tracks: Vec<Value> = list_tracks(&item_dir)
        .into_iter()
        .map(|rel| {
            let stem = rel.rsplit_once('.').map_or(rel.as_str(), |(s, _)| s);
            let transcript = format!("{stem}_transcript.txt");
            let transcript_url = item_dir.join(&transcript).is_file().then(|| format!("/{}", quote(&format!("{folder}/{transcript}"))));
            let sections: Vec<String> = rel.split('/').collect::<Vec<_>>().split_last().map_or(Vec::new(), |(_, dirs)| dirs.iter().map(|d| strip_index(d)).collect());
            json!({
                "file": rel,
                "url": format!("/{}", quote(&format!("{folder}/{rel}"))),
                "title": strip_index(stem.rsplit('/').next().unwrap_or(stem)),
                "section": sections.join(" / "),
                "transcript_url": transcript_url,
            })
        })
        .collect();
    Some(json!({
        "folder": folder,
        "type": media_kind(folder.split('/').next().unwrap_or("")),
        "title": media_title(&item_dir),
        "tracks": tracks,
        "progress": read_progress(&item_dir),
    }))
}

// Well-known cover locations, checked first so books that already had covers keep the same one.
static LEGACY_COVER_PATHS: LazyLock<Vec<String>> = LazyLock::new(|| {
    let mut paths = Vec::new();
    for folder in ["assets", "Images", "images"] {
        for name in ["cover", "Cover"] {
            for ext in ["png", "jpg", "jpeg"] {
                paths.push(format!("{folder}/{name}.{ext}"));
            }
        }
    }
    paths
});

static ATTR: LazyLock<Regex> = LazyLock::new(|| re(r#"([\w:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#));

fn tag_attrs(tag: &str) -> HashMap<String, String> {
    ATTR.captures_iter(tag)
        .map(|c| (c[1].to_lowercase(), c.get(2).or(c.get(3)).map_or("", |m| m.as_str()).to_string()))
        .collect()
}

// Resolves an EPUB href against base_dir. Returns the path only if it's a file inside book_dir,
// which must already be canonical.
fn file_in(book_dir: &Path, base_dir: &Path, href: Option<&str>) -> Option<PathBuf> {
    let href = href.filter(|h| !h.is_empty())?;
    let path = fs::canonicalize(base_dir.join(unquote(href.split('#').next().unwrap_or("")))).ok()?;
    (path.starts_with(book_dir) && path.is_file()).then_some(path)
}

static IMG_TAG: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)<(?:img|image)\b[^>]*>"));
static ITEM_TAG: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)<item\b[^>]*>"));
static META_TAG: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)<meta\b[^>]*>"));

fn read_lossy(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn first_image_in_page(book_dir: &Path, page: &Path) -> Option<PathBuf> {
    let html = read_lossy(page)?;
    IMG_TAG.find_iter(&html).find_map(|tag| {
        let attrs = tag_attrs(tag.as_str());
        let src = ["src", "xlink:href", "href"].iter().find_map(|k| attrs.get(*k).filter(|v| !v.is_empty()));
        file_in(book_dir, page.parent()?, src.map(String::as_str))
    })
}

static COVERS: LazyLock<Mutex<HashMap<(PathBuf, SystemTime), Option<String>>>> = LazyLock::new(Default::default);

// A book's cover image as a "/"-separated path relative to book_dir. Order: legacy well-known
// paths, the OPF cover-image item (EPUB 3), the OPF <meta name="cover"> item (EPUB 2), an image
// named cover.*, then the first image on the cover page. Lookups use the resolved folder, so a
// library behind a symlink or junction still gets relative paths.
pub fn find_cover(book_dir: &Path) -> Option<String> {
    let real_dir = fs::canonicalize(book_dir).ok()?;
    let key = (real_dir.clone(), fs::metadata(&real_dir).ok()?.modified().ok()?);

    // ponytail: keyed on the book folder's mtime only, so a cover swapped inside a subfolder shows
    // after a restart. Key on the OPF and image mtimes if that matters.

    if let Some(hit) = COVERS.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let found = find_cover_path(&real_dir).and_then(|p| {
        let rel = p.strip_prefix(&real_dir).ok()?;
        Some(rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
    });
    COVERS.lock().unwrap().insert(key, found.clone());
    found
}

fn find_cover_path(book_dir: &Path) -> Option<PathBuf> {
    if let Some(found) = LEGACY_COVER_PATHS.iter().find_map(|rel| file_in(book_dir, book_dir, Some(rel))) {
        return Some(found);
    }
    let mut opf_files: Vec<String> = fs::read_dir(book_dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".opf"))
        .collect();
    opf_files.sort();
    let opf = opf_files.first().and_then(|f| read_lossy(&book_dir.join(f))).unwrap_or_default();
    let items: Vec<HashMap<String, String>> = ITEM_TAG.find_iter(&opf).map(|t| tag_attrs(t.as_str())).collect();
    let cover_meta = META_TAG
        .find_iter(&opf)
        .map(|t| tag_attrs(t.as_str()))
        .filter(|a| a.get("name").is_some_and(|n| n.eq_ignore_ascii_case("cover")))
        .last()
        .and_then(|a| a.get("content").cloned());

    let get = |item: &HashMap<String, String>, key: &str| item.get(key).cloned().unwrap_or_default();
    let is_image = |item: &HashMap<String, String>| get(item, "media-type").starts_with("image/");
    let href_in = |item: &HashMap<String, String>| file_in(book_dir, book_dir, item.get("href").map(String::as_str));

    for item in &items {
        if get(item, "properties").split_whitespace().any(|p| p == "cover-image") && is_image(item) {
            if let Some(found) = href_in(item) {
                return Some(found);
            }
        }
    }
    if let Some(id) = &cover_meta {
        if let Some(found) = items.iter().filter(|i| &get(i, "id") == id && is_image(i)).find_map(href_in) {
            return Some(found);
        }
    }

    // Some EPUBs (e.g. Leanpub) declare a cover <meta> id that isn't in the manifest. Fall back to
    // an image item named cover.* or with an id starting with "cover". The exact filename match
    // keeps "Backcover.jpg" from qualifying.

    for item in &items {
        let href = get(item, "href");
        let file = href.rsplit(['/', '\\']).next().unwrap_or("");
        let stem = file.rsplit_once('.').map_or(file, |(s, _)| s).to_lowercase();
        if is_image(item) && (stem == "cover" || get(item, "id").to_lowercase().starts_with("cover")) {
            if let Some(found) = href_in(item) {
                return Some(found);
            }
        }
    }

    let mut pages: Vec<String> = items
        .iter()
        .filter(|i| get(i, "media-type").contains("html") && format!("{}{}", get(i, "id"), get(i, "href")).to_lowercase().contains("cover"))
        .map(|i| get(i, "href"))
        .collect();
    pages.extend(["cover.xhtml", "cover.html", "Cover.xhtml", "xhtml/cover.xhtml"].map(String::from));
    pages.iter().find_map(|href| file_in(book_dir, book_dir, Some(href)).and_then(|page| first_image_in_page(book_dir, &page)))
}

fn first_match(pattern: &Regex, text: &str) -> Option<String> {
    pattern.captures(text).map(|c| c[1].trim().to_string())
}

static DC: LazyLock<HashMap<&str, Regex>> = LazyLock::new(|| {
    ["title", "creator", "publisher", "date", "description", "subject"]
        .into_iter()
        .map(|tag| (tag, re(&format!(r"(?s)<dc:{tag}[^>]*>(.*?)</dc:{tag}>"))))
        .collect()
});
static NCX_TITLE: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<docTitle>\s*<text>(.*?)</text>\s*</docTitle>"));
static NCX_AUTHOR: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<docAuthor>\s*<text>(.*?)</text>\s*</docAuthor>"));
static YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"\d{4}"));
static TAG: LazyLock<Regex> = LazyLock::new(|| re(r"<[^>]*>"));

// Reads text with newlines as "\n", as Python's text mode does, so metadata matches the old server.
fn read_text(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.replace("\r\n", "\n").replace('\r', "\n"))
}

// The first file in dir with this extension, in directory order, or the fallback name.
fn first_with_ext(dir: &Path, ext: &str, fallback: &str) -> PathBuf {
    let found = fs::read_dir(dir).ok().and_then(|entries| {
        entries.flatten().filter_map(|e| e.file_name().into_string().ok()).find(|n| n.ends_with(ext))
    });
    dir.join(found.as_deref().unwrap_or(fallback))
}

// One book's card: metadata from its OPF (or toc.ncx), a guessed category and its cover.
fn book_entry(books_dir: &Path, folder: &str) -> Option<Value> {
    let book_dir = books_dir.join(folder).join("book");
    if !book_dir.join("index.html").exists() {
        return None;
    }
    let (mut title, mut author, mut publisher) = (folder.to_string(), "Unknown".to_string(), "Unknown".to_string());
    let (mut date, mut year) = ("Unknown".to_string(), "Unknown".to_string());
    let mut description = "No description available.".to_string();
    let mut category = "Tech".to_string();

    if let Some(opf) = read_text(&first_with_ext(&book_dir, ".opf", "content.opf")) {
        let dc = |tag: &str| first_match(&DC[tag], &opf);
        title = dc("title").unwrap_or(title);
        author = dc("creator").unwrap_or(author);
        publisher = dc("publisher").unwrap_or(publisher);
        if let Some(d) = dc("date") {
            year = YEAR.find(&d).map_or(year, |m| m.as_str().to_string());
            date = d;
        }
        if let Some(d) = dc("description") {
            description = TAG.replace_all(&d, "").into_owned();
        }
        category = dc("subject").unwrap_or(category);
    }
    if title == folder || author == "Unknown" {
        if let Some(ncx) = read_text(&first_with_ext(&book_dir, ".ncx", "toc.ncx")) {
            if title == folder {
                title = first_match(&NCX_TITLE, &ncx).unwrap_or(title);
            }
            if author == "Unknown" {
                author = first_match(&NCX_AUTHOR, &ncx).unwrap_or(author);
            }
        }
    }
    let guessed = guess_category(&title, &description);
    if !guessed.is_empty() {
        category = guessed.to_string();
    }
    let cover_url = find_cover(&book_dir).map_or(String::new(), |rel| format!("/books/{}/book/{}", quote(folder), quote(&rel)));
    Some(json!({
        "type": "book",
        "folder": format!("books/{folder}"),
        "title": title,
        "author": author,
        "publisher": publisher,
        "date": date,
        "year": year,
        "description": description,
        "category": category,
        "cover_url": cover_url,
    }))
}

// Every book, then every audiobook and course: the library page's whole list.
pub fn list_library(root: &Path) -> Vec<Value> {
    let books_dir = root.join("books");
    let mut books: Vec<Value> = subfolders(&books_dir).iter().filter_map(|f| book_entry(&books_dir, f)).collect();
    let mut media = scan_media(root);
    borrow_book_covers(&mut media, &books);
    books.extend(media);
    books
}

// Moves a library from the old layout (books/data/<book>, books/library_state.json) to the current
// one (books/<book>, library_state.json at the root). Safe to run on every start. Returns what it
// couldn't move.
pub fn migrate(root: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let books = root.join("books");
    let old_data = books.join("data");
    if let Ok(entries) = fs::read_dir(&old_data) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let target = books.join(entry.file_name());
            if target.exists() {
                problems.push(format!("books/{name} already exists, so books/data/{name} wasn't moved"));
            } else if let Err(e) = fs::rename(entry.path(), &target) {
                problems.push(format!("couldn't move books/data/{name}: {e}"));
            }
        }

        // Fails, and keeps the folder, while anything is left in it.

        let _ = fs::remove_dir(&old_data);
    }

    let old_state = books.join("library_state.json");
    let new_state = root.join("library_state.json");
    if old_state.is_file() {
        if new_state.exists() {
            problems.push("library_state.json is in both the library folder and books/, so books/library_state.json wasn't moved".into());
        } else {
            match fs::read_to_string(&old_state).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
                Some(mut state) => {
                    rename_book_keys(&mut state);
                    match write_json(&new_state, &state) {
                        Ok(()) => {
                            let _ = fs::remove_file(&old_state);
                        }
                        Err(e) => problems.push(format!("couldn't write library_state.json: {e}")),
                    }
                }
                None => problems.push("books/library_state.json isn't valid JSON, so it wasn't moved".into()),
            }
        }
    }
    problems
}

// The reading list is [folder, state] pairs. Books moved from data/<book> to books/<book>.
fn rename_book_keys(state: &mut Value) {
    let Some(reading) = state.get_mut("reading").and_then(Value::as_array_mut) else { return };
    for entry in reading {
        if let Some(Value::String(folder)) = entry.get_mut(0) {
            if let Some(rest) = folder.strip_prefix("data/") {
                *folder = format!("books/{rest}");
            }
        }
    }
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

// Writes through a temporary file and swaps it in, so a crash or an overlapping save never leaves
// a torn file.
pub fn write_json(target: &Path, data: &Value) -> std::io::Result<()> {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = target.with_extension(format!("json.{}.{n}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec_pretty(data)?)?;
    fs::rename(&tmp, target).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    // A fresh temp folder per test, removed on drop.
    // Every file cached_duration actually reads, so a test can see the cache at work.
    pub(crate) static DURATION_READS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    pub(crate) struct TempDir(pub(crate) PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!("offline-library-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn write(path: &Path, bytes: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    // Mirrors the real layout: books/ beside the audiobooks/ and courses/ media folders.
    pub(crate) fn downloads() -> (TempDir, PathBuf) {
        let tmp = TempDir::new();
        let root = tmp.0.clone();
        fs::create_dir_all(root.join("books")).unwrap();
        let course = root.join("courses/Course A");
        for rel in ["01 - Intro/01 - Welcome.mp4", "02 - Lesson 1/01 - Part/10 - Deep.mp4", "02 - Lesson 1/01 - Part/2 - Early.mp4"] {
            write(&course.join(rel), b"0123456789");
        }
        write(&course.join("01 - Intro/01 - Welcome_transcript.txt"), "[00:01] hi");
        write(&root.join("audiobooks/Audio B/01 - Module/01 - Intro/02 - Chapter 1.m4a"), b"x");
        write(&root.join("audiobooks/Empty/course_structure.json"), "{}");
        (tmp, root)
    }

    fn by_folder(items: Vec<Value>) -> HashMap<String, Value> {
        items.into_iter().map(|i| (i["folder"].as_str().unwrap().to_string(), i)).collect()
    }

    #[test]
    fn scan_media_skips_empty_folders_and_counts_tracks() {
        let (_tmp, root) = downloads();
        let items = by_folder(scan_media(&root));
        let mut folders: Vec<_> = items.keys().cloned().collect();
        folders.sort();
        assert_eq!(folders, ["audiobooks/Audio B", "courses/Course A"]);
        assert_eq!(items["courses/Course A"]["type"], "course");
        assert_eq!(items["courses/Course A"]["track_count"], 3);
        assert_eq!(items["audiobooks/Audio B"]["type"], "audiobook");
    }

    #[test]
    fn media_detail_orders_naturally_across_nesting_depths() {
        let (_tmp, root) = downloads();
        let detail = media_detail(&root, "courses/Course A").unwrap();
        let titles: Vec<&str> = detail["tracks"].as_array().unwrap().iter().map(|t| t["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Welcome", "Early", "Deep"]);
        assert_eq!(detail["tracks"][1]["section"], "Lesson 1 / Part");
        assert_eq!(detail["tracks"][0]["transcript_url"], "/courses/Course%20A/01%20-%20Intro/01%20-%20Welcome_transcript.txt");
        assert_eq!(detail["tracks"][1]["transcript_url"], Value::Null);
        assert_eq!(detail["type"], "course");
        assert_eq!(detail["title"], "Course A");
    }

    fn progress(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn lengths(pairs: &[(&str, f64)]) -> Vec<(String, f64)> {
        pairs.iter().map(|(t, d)| (t.to_string(), *d)).collect()
    }

    #[test]
    fn progress_percent_counts_tracks_when_lengths_unknown() {
        let tracks = lengths(&[("a", 0.0), ("b", 0.0), ("c", 0.0), ("d", 0.0)]);
        assert_eq!(progress_percent(&progress(json!({})), &tracks), 0);
        assert_eq!(progress_percent(&progress(json!({"last_track": "a"})), &tracks), 1);
        assert_eq!(progress_percent(&progress(json!({"completed": ["a", "b", "gone"]})), &tracks), 50);
        assert_eq!(progress_percent(&progress(json!({"completed": ["a", "b", "c", "d"]})), &tracks), 100);
        assert_eq!(progress_percent(&progress(json!({"completed": "corrupt"})), &tracks), 0);
    }

    #[test]
    fn progress_percent_weights_by_length_and_position() {
        // One 37-minute video watched to 6 seconds from the end, not yet marked completed.
        assert_eq!(progress_percent(&progress(json!({"last_track": "v", "positions": {"v": 2245}})), &lengths(&[("v", 2251.6)])), 99);
        let tracks = lengths(&[("a", 100.0), ("b", 300.0)]);
        assert_eq!(progress_percent(&progress(json!({"completed": ["a"]})), &tracks), 25);
        assert_eq!(progress_percent(&progress(json!({"completed": ["a"], "positions": {"b": 150}})), &tracks), 62);
        // Stale or corrupt positions can't push past the track or below zero.
        assert_eq!(progress_percent(&progress(json!({"positions": {"a": 999, "b": -5}, "last_track": "a"})), &tracks), 25);
        assert_eq!(progress_percent(&progress(json!({"positions": {"a": "x"}, "last_track": "a"})), &tracks), 1);
        // Only an all-completed item reaches 100.
        assert_eq!(progress_percent(&progress(json!({"positions": {"a": 100, "b": 300}})), &tracks), 99);
        assert_eq!(progress_percent(&progress(json!({"completed": ["a", "b"]})), &tracks), 100);
    }

    #[test]
    fn media_item_dir_rejects_bad_folders() {
        let (_tmp, root) = downloads();
        assert!(media_item_dir(&root, "courses/Course A").is_some());
        for bad in ["courses", "courses/", "courses/..", "courses/a/b", "data/x", "courses/Missing", "courses/C:..", "courses/D:", "courses/..\\books"] {
            assert!(media_item_dir(&root, bad).is_none(), "{bad}");
        }
    }

    fn make_book(root: &Path, files: &[(&str, &str)], opf: Option<&str>) -> PathBuf {
        let book = root.join("book");
        fs::create_dir_all(&book).unwrap();
        for (rel, content) in files {
            write(&book.join(rel), content);
        }
        if let Some(opf) = opf {
            write(&book.join("content.opf"), format!("<package><manifest>{opf}</manifest></package>"));
        }
        book
    }

    #[test]
    fn find_cover_is_relative_when_library_is_behind_a_link() {
        let tmp = TempDir::new();
        let real = tmp.0.join("real");
        make_book(&real, &[("Images/cover0001.jpg", "")], Some(r#"<meta name="cover" content="c"/><item id="c" href="Images/cover0001.jpg" media-type="image/jpeg"/>"#));
        let link = tmp.0.join("link");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&real, &link);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&real, &link);
        if linked.is_err() {
            eprintln!("skipped: symlinks not permitted here");
            return;
        }
        assert_eq!(find_cover(&link.join("book")).as_deref(), Some("Images/cover0001.jpg"));
    }

    #[test]
    fn find_cover_prefers_legacy_path() {
        let tmp = TempDir::new();
        let book = make_book(&tmp.0, &[("assets/cover.png", ""), ("images/other.jpg", "")], Some(r#"<item id="c" href="images/other.jpg" media-type="image/jpeg" properties="cover-image"/>"#));
        assert_eq!(find_cover(&book).as_deref(), Some("assets/cover.png"));
    }

    #[test]
    fn find_cover_epub3_cover_image_property() {
        let tmp = TempDir::new();
        let book = make_book(&tmp.0, &[("images/978.jpg", "")], Some(r#"<item properties="cover-image" href="images/978.jpg" id="x" media-type="image/jpeg"/>"#));
        assert_eq!(find_cover(&book).as_deref(), Some("images/978.jpg"));
    }

    #[test]
    fn find_cover_epub2_meta() {
        let tmp = TempDir::new();
        let book = make_book(&tmp.0, &[("Images/cover0001.jpg", "")], Some(r#"<meta name="cover" content="cov"/><item id='cov' href='Images/cover0001.jpg' media-type="image/jpeg"/>"#));
        assert_eq!(find_cover(&book).as_deref(), Some("Images/cover0001.jpg"));
    }

    #[test]
    fn find_cover_uses_cover_named_image_when_meta_id_is_dangling() {
        // Leanpub-style: the meta points at a missing id, and the cover page's img path is broken.
        let tmp = TempDir::new();
        let book = make_book(
            &tmp.0,
            &[("resources/images/cover.png", ""), ("resources/images/Backcover.png", ""), ("text/cover.xhtml", r#"<img src="resources/images/cover.png"/>"#)],
            Some(concat!(
                r#"<meta name="cover" content="__missing_id"/>"#,
                r#"<item id="back" href="resources/images/Backcover.png" media-type="image/png"/>"#,
                r#"<item id="text_cover_xhtml" href="text/cover.xhtml" media-type="application/xhtml+xml"/>"#,
                r#"<item id="cover.png" href="resources/images/cover.png" media-type="image/png"/>"#,
            )),
        );
        assert_eq!(find_cover(&book).as_deref(), Some("resources/images/cover.png"));
    }

    #[test]
    fn find_cover_reads_cover_page_relative_to_page() {
        let tmp = TempDir::new();
        let book = make_book(
            &tmp.0,
            &[("xhtml/cover.xhtml", r#"<html><body><img role="doc-cover" src="../images/front.jpg"/></body></html>"#), ("images/front.jpg", "")],
            Some(r#"<item id="html-cover-page" href="xhtml/cover.xhtml" media-type="application/xhtml+xml"/>"#),
        );
        assert_eq!(find_cover(&book).as_deref(), Some("images/front.jpg"));
    }

    #[test]
    fn find_cover_without_opf_uses_cover_page() {
        let tmp = TempDir::new();
        let book = make_book(&tmp.0, &[("cover.html", r#"<img src="graphics/9780.jpg">"#), ("graphics/9780.jpg", "")], None);
        assert_eq!(find_cover(&book).as_deref(), Some("graphics/9780.jpg"));
    }

    #[test]
    fn find_cover_ignores_missing_and_escaping_hrefs() {
        let tmp = TempDir::new();
        write(&tmp.0.join("secret.jpg"), "");
        let book = make_book(&tmp.0, &[("cover.html", r#"<img src="../../secret.jpg">"#)], Some(r#"<item properties="cover-image" href="nope.jpg" media-type="image/jpeg"/>"#));
        assert_eq!(find_cover(&book), None);
    }

    #[test]
    fn find_cover_rescans_when_book_folder_changes() {
        let tmp = TempDir::new();
        let book = make_book(&tmp.0, &[("images/other.jpg", "")], None);
        assert_eq!(find_cover(&book), None);
        let before = fs::metadata(&book).unwrap().modified().unwrap();
        fs::create_dir(book.join("assets")).unwrap();
        write(&book.join("assets/cover.png"), "");
        // Bump the folder mtime explicitly, since coarse filesystem clocks can repeat a timestamp.
        fs::File::open(&book).and_then(|f| f.set_modified(before + std::time::Duration::from_secs(1))).ok();
        assert_eq!(find_cover(&book).as_deref(), Some("assets/cover.png"));
    }

    #[test]
    fn borrow_book_covers_matches_longest_whole_title() {
        let books = vec![
            json!({"type": "book", "folder": "data/AI Engineering", "title": "AI Engineering", "cover_url": "/ai-eng.png"}),
            json!({"type": "book", "folder": "data/AI Agents in Action", "title": "AI Agents in Action", "cover_url": "/agents.png"}),
            json!({"type": "book", "folder": "data/Designing Data-Intensive Applications, 2nd Edition", "title": "Designing Data-Intensive Applications", "cover_url": "/ddia.png"}),
            json!({"type": "book", "folder": "data/AI", "title": "AI", "cover_url": "/too-short.png"}),
        ];
        let mut items = vec![
            json!({"type": "audiobook", "title": "Chapter 4 - AI Engineering", "cover_url": ""}),
            json!({"type": "audiobook", "title": "Chapter 1. The rise of AI agents - AI Agents in Action, Second Edition", "cover_url": ""}),
            json!({"type": "audiobook", "title": "Chapter 1 - Designing Data-Intensive Applications, 2nd Edition", "cover_url": ""}),
            json!({"type": "audiobook", "title": "AI Systems Performance Engineering", "cover_url": ""}),
            json!({"type": "audiobook", "title": "Has Own", "cover_url": "/own.jpg"}),
            json!({"type": "course", "title": "AI Engineering", "cover_url": ""}),
        ];
        borrow_book_covers(&mut items, &books);
        let covers: Vec<&str> = items.iter().map(|i| i["cover_url"].as_str().unwrap()).collect();
        assert_eq!(covers, ["/ai-eng.png", "/agents.png", "/ddia.png", "", "/own.jpg", ""]);
    }

    #[test]
    fn media_titles_come_from_title_txt_when_it_has_one() {
        let (_tmp, root) = downloads();
        for (saved, expected) in [
            ("\u{feff}Course A: Why <b> & What?\r\nsecond line", "Course A: Why <b> & What?"),
            (" \n", "Course A"),
        ] {
            write(&root.join("courses/Course A/title.txt"), saved);
            assert_eq!(by_folder(scan_media(&root))["courses/Course A"]["title"], expected);
            assert_eq!(media_detail(&root, "courses/Course A").unwrap()["title"], expected);
        }
    }

    #[test]
    fn scan_media_reports_cover_jpg() {
        let (_tmp, root) = downloads();
        write(&root.join("courses/Course A/cover.jpg"), b"jpg");
        let items = by_folder(scan_media(&root));
        assert_eq!(items["courses/Course A"]["cover_url"], "/courses/Course%20A/cover.jpg");
        assert_eq!(items["audiobooks/Audio B"]["cover_url"], "");
    }

    fn mp4_box(kind: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = ((8 + payload.len()) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    // A minimal MP4: ftyp, then mdat, then moov holding mvhd (moov last, as in non-faststart files).
    pub(crate) fn mp4_bytes(seconds: f64, version: u8) -> Vec<u8> {
        let timescale: u32 = 1000;
        let ticks = (seconds * timescale as f64) as u64;
        let mut fields = vec![version, 0, 0, 0];
        if version == 1 {
            fields.extend([0; 16]);
            fields.extend(timescale.to_be_bytes());
            fields.extend(ticks.to_be_bytes());
        } else {
            fields.extend([0; 8]);
            fields.extend(timescale.to_be_bytes());
            fields.extend((ticks as u32).to_be_bytes());
        }
        fields.extend([0; 80]);
        let moov = [mp4_box(b"udta", &[0; 4]), mp4_box(b"mvhd", &fields)].concat();
        [mp4_box(b"ftyp", b"isom\0\0\0\0"), mp4_box(b"mdat", &[0; 1000]), mp4_box(b"moov", &moov)].concat()
    }

    #[test]
    fn mp4_duration_reads_mvhd_after_mdat() {
        let tmp = TempDir::new();
        for version in [0, 1] {
            let path = tmp.0.join(format!("v{version}.mp4"));
            write(&path, mp4_bytes(125.5, version));
            assert_eq!(mp4_duration(&path), 125.5);
        }
    }

    #[test]
    fn mp4_duration_is_zero_for_unreadable_files() {
        let tmp = TempDir::new();
        write(&tmp.0.join("bad.mp4"), b"not an mp4");
        assert_eq!(mp4_duration(&tmp.0.join("bad.mp4")), 0.0);
        assert_eq!(mp4_duration(&tmp.0.join("missing.mp4")), 0.0);
    }

    #[test]
    fn scan_media_totals_durations_and_rereads_changed_files() {
        let (_tmp, root) = downloads();
        write(&root.join("courses/Timed/01 - A.mp4"), mp4_bytes(60.0, 0));
        write(&root.join("courses/Timed/02 - B.mp4"), mp4_bytes(90.4, 0));
        let duration = |root: &Path| by_folder(scan_media(root))["courses/Timed"]["duration"].as_i64().unwrap();
        assert_eq!(duration(&root), 150);
        assert_eq!(by_folder(scan_media(&root))["courses/Course A"]["duration"], 0);
        let reads = || DURATION_READS.lock().unwrap().iter().filter(|p| p.ends_with("Timed/02 - B.mp4")).count();
        assert_eq!(reads(), 1, "the second scan reuses the cached length");
        // A different size changes the cache key, so the new length is read.
        write(&root.join("courses/Timed/02 - B.mp4"), [mp4_bytes(30.0, 0), vec![0; 10]].concat());
        assert_eq!(duration(&root), 90);
        assert_eq!(reads(), 2);
    }

    #[test]
    fn guess_category_scores_title_over_description() {
        let cases = [
            ("Redis Essentials- Improving Your Database Performance", "", "Data Engineering"),
            ("Building Event-Driven Microservices, 2nd Edition", "", "Software Architecture"),
            // Business has more title hits (investing, stocks, etfs, markets) than AI & ML (ai).
            ("Smart Investing with AI- Stocks, ETFs, and Markets", "", "Business"),
            // No title keyword, so the description decides.
            ("The Intelligent Reader", "A classic guide to value investing in stocks.", "Business"),
            // A title hit outweighs several description hits.
            ("Learning Python", "Covers security, security policy, and security testing.", "Programming Languages"),
            // Keywords match whole words only: "ai" in "Maintaining" doesn't count.
            ("Maintaining Gardens", "", ""),
        ];
        for (title, description, expected) in cases {
            assert_eq!(guess_category(title, description), expected, "{title}");
        }
    }

    #[test]
    fn scan_media_guesses_category_from_folder_name() {
        let (_tmp, root) = downloads();
        write(&root.join("courses/Critical Thinking at Work/01 - Intro.mp4"), b"x");
        let items = by_folder(scan_media(&root));
        assert_eq!(items["courses/Critical Thinking at Work"]["category"], "Soft Skills");
        assert_eq!(items["courses/Course A"]["category"], "");
    }

    #[test]
    fn list_library_reads_opf_metadata_and_cover() {
        let (_tmp, root) = downloads();
        let book = root.join("books/Some Book/book");
        write(&book.join("index.html"), "");
        write(&book.join("images/cover.jpg"), "");
        write(
            &book.join("content.opf"),
            concat!(
                "<package><metadata><dc:title>Learning\r\nRust</dc:title>\r\n",
                "<dc:creator>Ann</dc:creator><dc:date>2024-05-01</dc:date>",
                "<dc:description><p>A <b>fast</b> tour.</p></dc:description></metadata></package>",
            ),
        );
        write(&root.join("books/No Index/book/content.opf"), "");
        let items = by_folder(list_library(&root));
        let entry = &items["books/Some Book"];
        // CRLF reads as "\n", as in Python's text mode.
        assert_eq!(entry["title"], "Learning\nRust");
        assert_eq!(entry["author"], "Ann");
        assert_eq!(entry["publisher"], "Unknown");
        assert_eq!(entry["year"], "2024");
        assert_eq!(entry["description"], "A fast tour.");
        assert_eq!(entry["category"], "Programming Languages");
        assert_eq!(entry["cover_url"], "/books/Some%20Book/book/images/cover.jpg");
        assert!(!items.contains_key("books/No Index"));
        assert!(items.contains_key("courses/Course A"));
    }

    #[test]
    fn migrate_moves_books_and_state_once() {
        let (_tmp, root) = downloads();
        write(&root.join("books/data/Old Book/book/index.html"), "");
        write(&root.join("books/data/Clash/book/index.html"), "old");
        write(&root.join("books/Clash/book/index.html"), "new");
        let state = json!({"version": 1, "preferences": {"theme": "dark"}, "reading": [
            ["data/Old Book", {"bookmarked": true}], ["courses/Course A", {"progress": 5}], ["data/x/y", {}]
        ]});
        write(&root.join("books/library_state.json"), state.to_string());

        let problems = migrate(&root);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("Clash"));
        assert!(root.join("books/Old Book/book/index.html").is_file());
        assert!(root.join("books/data/Clash").is_dir(), "a clash stays put");
        assert_eq!(fs::read_to_string(root.join("books/Clash/book/index.html")).unwrap(), "new");
        assert!(!root.join("books/library_state.json").exists());
        let moved: Value = serde_json::from_str(&fs::read_to_string(root.join("library_state.json")).unwrap()).unwrap();
        assert_eq!(moved["preferences"], state["preferences"]);
        assert_eq!(moved["reading"][0][0], "books/Old Book");
        assert_eq!(moved["reading"][1][0], "courses/Course A");
        assert_eq!(moved["reading"][2][0], "books/x/y");

        // Once the clash is cleared, a second run finishes and removes books/data.
        fs::remove_dir_all(root.join("books/Clash")).unwrap();
        assert!(migrate(&root).is_empty());
        assert!(!root.join("books/data").exists());
        assert!(migrate(&root).is_empty());
    }

    #[test]
    fn migrate_keeps_both_state_files_when_both_exist() {
        let (_tmp, root) = downloads();
        write(&root.join("books/library_state.json"), "{}");
        write(&root.join("library_state.json"), r#"{"version":1}"#);
        assert_eq!(migrate(&root).len(), 1);
        assert!(root.join("books/library_state.json").exists());
        assert_eq!(fs::read_to_string(root.join("library_state.json")).unwrap(), r#"{"version":1}"#);
    }

    #[test]
    fn natural_key_and_quote_match_python() {
        let mut names = vec!["10 - b", "2 - a", "02 - c", "x"];
        names.sort_by_key(|n| natural_key(n));
        assert_eq!(names, ["2 - a", "02 - c", "10 - b", "x"]);
        assert_eq!(quote("a b/ü&c"), "a%20b/%C3%BC%26c");
        assert_eq!(unquote("a%20b/%C3%BC%2"), "a b/ü%2");
    }
}
