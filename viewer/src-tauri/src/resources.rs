// The PDFs and web links that come with a course. Rebuild library lists them under "resources" in
// the course's course_structure.json, and the library page shows that list.

use std::fs;
use std::path::{Component, Path};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::library::{list_files, list_tracks, media_title, quote, strip_index, write_json};

const KEY: &str = "resources";

fn has_extension(name: &str, extension: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case(extension))
}

fn is_resource(name: &str) -> bool {
    has_extension(name, "pdf") || has_extension(name, "url")
}

// Only web links. A javascript: or file: link from a downloaded file must not reach the page.
fn is_web_link(url: &str) -> bool {
    let url = url.to_ascii_lowercase();
    url.starts_with("https://") || url.starts_with("http://")
}

// The address in a Windows .url shortcut.
fn shortcut_url(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let url = text.lines().find_map(|l| l.trim().strip_prefix("URL="))?.trim().to_string();
    is_web_link(&url).then_some(url)
}

// O'Reilly's event player adds a 13-digit time to the name of each PDF.
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{13}$").expect("static regex"));

fn file_title(file: &str) -> String {
    let stem = Path::new(file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    match TIMESTAMP.replace(&stem, "").trim() {
        "" => stem,
        title => title.to_string(),
    }
}

// The resources found in the folder, in order. An entry already listed for a file keeps its title,
// and an entry that names no file (a link added by hand) stays.
fn collect(course_dir: &Path, listed: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = listed.iter().filter(|r| r["file"].is_null()).cloned().collect();
    for file in list_files(course_dir, is_resource) {
        let title = listed.iter().find(|r| r["file"] == file.as_str()).and_then(|r| r["title"].as_str()).map_or_else(|| file_title(&file), str::to_string);
        if has_extension(&file, "pdf") {
            out.push(json!({"title": title, "file": file}));
        } else if let Some(url) = shortcut_url(&course_dir.join(&file)) {
            out.push(json!({"title": title, "file": file, "url": url}));
        }
    }
    out
}

// A course that has no course_structure.json gets one lesson that holds its videos.
fn one_lesson(course_dir: &Path, tracks: &[String]) -> Map<String, Value> {
    let title = media_title(course_dir);
    let videos: Vec<Value> = match tracks {
        [_] => vec![json!({"title": title, "url": ""})],
        _ => tracks.iter().map(|t| json!({"title": strip_index(&file_title(t)), "url": ""})).collect(),
    };
    Map::from_iter([(format!("Lesson 1: {title}"), json!({"Videos": videos}))])
}

fn update(course_dir: &Path) -> Result<(), String> {
    let tracks = list_tracks(course_dir);
    if tracks.is_empty() {
        return Ok(());
    }
    let target = course_dir.join("course_structure.json");
    let saved = match fs::read(&target) {
        Ok(bytes) => Some(serde_json::from_slice::<Map<String, Value>>(&bytes).map_err(|e| e.to_string())?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let mut structure = saved.clone().unwrap_or_else(|| one_lesson(course_dir, &tracks));
    let found = collect(course_dir, structure.get(KEY).and_then(Value::as_array).map_or(&[], Vec::as_slice));
    if found.is_empty() {
        structure.shift_remove(KEY);
    } else {
        structure.insert(KEY.to_string(), Value::Array(found));
    }
    if saved.as_ref() == Some(&structure) {
        return Ok(());
    }
    write_json(&target, &Value::Object(structure)).map_err(|e| e.to_string())
}

// Updates every course's list. Returns the courses it couldn't update, which keep their file.
pub fn rebuild(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root.join("courses")) else { return Vec::new() };
    let dirs = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir());
    dirs.filter_map(|dir| update(&dir).err().map(|e| format!("{}: {e}", dir.display()))).collect()
}

// What the page shows: a title and an address for each listed resource that can be opened.
pub fn list(item_dir: &Path, folder: &str) -> Vec<Value> {
    let structure: Value = fs::read(item_dir.join("course_structure.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let Some(listed) = structure[KEY].as_array() else { return Vec::new() };
    listed
        .iter()
        .filter_map(|r| {
            let (kind, url) = match (r["url"].as_str(), r["file"].as_str()) {
                (Some(url), _) if is_web_link(url) => ("link", url.to_string()),
                (None, Some(file)) if has_extension(file, "pdf") => {
                    let inside = Path::new(file).components().all(|c| matches!(c, Component::Normal(_)));
                    if !inside || !item_dir.join(file).is_file() {
                        return None;
                    }
                    ("pdf", format!("/{}", quote(&format!("{folder}/{file}"))))
                }
                _ => return None,
            };
            Some(json!({"title": r["title"].as_str().unwrap_or(&url), "kind": kind, "url": url}))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{downloads, write};

    fn read(dir: &Path) -> Value {
        serde_json::from_slice(&fs::read(dir.join("course_structure.json")).unwrap()).unwrap()
    }

    #[test]
    fn rebuild_lists_pdfs_and_links_and_keeps_edits() {
        let (_tmp, root) = downloads();
        let dir = root.join("courses/Course A");
        write(&dir.join("course_structure.json"), r#"{"Chapter 2": {}, "Chapter 10": {}, "Chapter 1": {}}"#);
        write(&dir.join("slides #11797342718200.pdf"), "pdf");
        write(&dir.join("Repo.url"), "[InternetShortcut]\r\nURL=https://example.com/a?b=1\r\n");
        write(&dir.join("Bad.url"), "[InternetShortcut]\nURL=javascript:alert(1)\n");
        assert!(rebuild(&root).is_empty());

        let saved = read(&dir);
        let keys: Vec<_> = saved.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["Chapter 2", "Chapter 10", "Chapter 1", "resources"], "chapters keep their order");
        assert_eq!(
            saved["resources"],
            json!([
                {"title": "Repo", "file": "Repo.url", "url": "https://example.com/a?b=1"},
                {"title": "slides #1", "file": "slides #11797342718200.pdf"},
            ])
        );
        assert_eq!(
            list(&dir, "courses/Course A"),
            [
                json!({"title": "Repo", "kind": "link", "url": "https://example.com/a?b=1"}),
                json!({"title": "slides #1", "kind": "pdf", "url": "/courses/Course%20A/slides%20%2311797342718200.pdf"}),
            ]
        );

        // A new title and a hand-added link stay. A deleted file's entry goes.
        write(
            &dir.join("course_structure.json"),
            r#"{"resources": [{"title": "By hand", "url": "https://example.com"}, {"title": "Code", "file": "Repo.url"}, {"title": "x", "file": "slides #11797342718200.pdf"}], "Chapter 1": {}}"#,
        );
        fs::remove_file(dir.join("slides #11797342718200.pdf")).unwrap();
        assert!(rebuild(&root).is_empty());
        assert_eq!(
            read(&dir)["resources"],
            json!([{"title": "By hand", "url": "https://example.com"}, {"title": "Code", "file": "Repo.url", "url": "https://example.com/a?b=1"}])
        );
    }

    #[test]
    fn rebuild_creates_a_missing_structure_and_leaves_a_broken_one() {
        let (_tmp, root) = downloads();
        write(&root.join("courses/One/on24.mp4"), "x");
        write(&root.join("courses/One/title.txt"), "One: The Talk");
        write(&root.join("courses/Broken/a.mp4"), "x");
        write(&root.join("courses/Broken/course_structure.json"), "{oops");
        write(&root.join("courses/No Video/a.pdf"), "x");
        let problems = rebuild(&root);
        assert!(problems.len() == 1 && problems[0].contains("Broken"), "{problems:?}");
        assert_eq!(read(&root.join("courses/One")), json!({"Lesson 1: One: The Talk": {"Videos": [{"title": "One: The Talk", "url": ""}]}}));
        assert_eq!(fs::read_to_string(root.join("courses/Broken/course_structure.json")).unwrap(), "{oops");
        assert!(!root.join("courses/No Video/course_structure.json").exists());
    }

    #[test]
    fn list_refuses_unsafe_entries() {
        let (_tmp, root) = downloads();
        let dir = root.join("courses/Course A");
        write(&root.join("courses/secret.pdf"), "x");
        write(
            &dir.join("course_structure.json"),
            r#"{"resources": [{"title": "a", "url": "javascript:alert(1)"}, {"title": "b", "file": "../secret.pdf"}, {"title": "c", "file": "gone.pdf"}, 5]}"#,
        );
        assert!(list(&dir, "courses/Course A").is_empty());
    }
}
