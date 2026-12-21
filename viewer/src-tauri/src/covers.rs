// Course thumbnails: one frame of each course's first video, saved as cover.jpg. The same steps as
// generate_course_cover in the downloader (core/downloader.py), which --rebuild-library runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::library::list_tracks;

const FFMPEG_TIMEOUT: Duration = Duration::from_secs(60);

// ffmpeg from PATH, then the usual install folders. An app started from Finder or at login doesn't
// get the shell's PATH, so Homebrew's folders are checked by name.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let from_path = std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>());
    let fixed: &[&str] = if cfg!(windows) {
        &[r"C:\ffmpeg\bin", r"C:\Program Files\ffmpeg\bin"]
    } else {
        &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
    };
    from_path.chain(fixed.iter().map(PathBuf::from)).map(|dir| dir.join(name)).find(|p| p.is_file())
}

// The course's first video in playlist order. Audio tracks don't count.
fn first_video(course_dir: &Path) -> Option<PathBuf> {
    list_tracks(course_dir).into_iter().find(|t| t.to_lowercase().ends_with(".mp4")).map(|t| course_dir.join(t))
}

// Runs one ffmpeg command with no console window, stopping it after FFMPEG_TIMEOUT.
fn run_hidden(mut cmd: Command) -> bool {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = cmd.spawn() else { return false };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if started.elapsed() < FFMPEG_TIMEOUT => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

// Saves a frame of the first video as cover.jpg. Later timestamps skip black intro frames; short
// videos fall back to earlier ones, because seeking past the end leaves an empty file.
pub fn make_cover(course_dir: &Path, ffmpeg: &Path) -> bool {
    let cover = course_dir.join("cover.jpg");
    if cover.is_file() {
        return true;
    }
    let Some(video) = first_video(course_dir) else { return false };
    for seconds in ["30", "5", "0"] {
        let mut cmd = Command::new(ffmpeg);
        cmd.args(["-y", "-loglevel", "error", "-ss", seconds, "-i"])
            .arg(&video)
            .args(["-frames:v", "1", "-vf", "scale=480:-2", "-q:v", "3"])
            .arg(&cover);
        if !run_hidden(cmd) {
            break;
        }
        if fs::metadata(&cover).is_ok_and(|m| m.len() > 0) {
            return true;
        }
    }
    let _ = fs::remove_file(&cover);
    false
}

// Courses that hold a video but no cover.jpg.
pub fn courses_without_cover(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root.join("courses")) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !p.join("cover.jpg").is_file()).collect();
    dirs.sort();
    dirs.retain(|d| first_video(d).is_some());
    dirs
}

pub struct Rebuilt {
    pub made: usize,
    pub failed: Vec<String>,
}

// Creates the missing course covers. Err when some are missing and ffmpeg isn't there to make them.
pub fn rebuild(root: &Path, ffmpeg: Option<&Path>) -> Result<Rebuilt, String> {
    let missing = courses_without_cover(root);
    if missing.is_empty() {
        return Ok(Rebuilt { made: 0, failed: Vec::new() });
    }
    let Some(ffmpeg) = ffmpeg else {
        return Err(format!("FFmpeg wasn't found, so {} course thumbnail(s) weren't made. Install it, then try again.", missing.len()));
    };
    let mut result = Rebuilt { made: 0, failed: Vec::new() };
    for dir in missing {
        if make_cover(&dir, ffmpeg) {
            result.made += 1;
        } else {
            result.failed.push(dir.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{downloads, write};

    #[test]
    fn first_video_follows_playlist_order_and_skips_audio() {
        let (_tmp, root) = downloads();
        let course = root.join("courses/Course A");
        assert_eq!(first_video(&course), Some(course.join("01 - Intro/01 - Welcome.mp4")));
        assert_eq!(first_video(&root.join("audiobooks/Audio B")), None);
    }

    #[test]
    fn rebuild_skips_courses_with_a_cover_and_needs_ffmpeg_only_for_missing_ones() {
        let (_tmp, root) = downloads();
        write(&root.join("courses/Has Cover/01 - A.mp4"), b"x");
        write(&root.join("courses/Has Cover/cover.jpg"), b"jpg");
        write(&root.join("courses/No Video/notes.txt"), b"x");
        let missing: Vec<_> = courses_without_cover(&root).iter().map(|d| d.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(missing, ["Course A"]);

        let err = rebuild(&root, None).err().unwrap();
        assert!(err.contains("FFmpeg wasn't found") && err.contains("1 course"), "{err}");

        write(&root.join("courses/Course A/cover.jpg"), b"hand-picked");
        let done = rebuild(&root, None).unwrap();
        assert_eq!((done.made, done.failed.len()), (0, 0));
        assert_eq!(fs::read(root.join("courses/Course A/cover.jpg")).unwrap(), b"hand-picked");
    }

    #[test]
    fn rebuild_makes_a_cover_from_a_short_video_and_reports_unreadable_ones() {
        let Some(ffmpeg) = find_ffmpeg() else {
            eprintln!("skipped: ffmpeg isn't installed");
            return;
        };
        let (_tmp, root) = downloads();

        // A 2-second clip: 30 s and 5 s are past its end, so only the 0 s frame works.
        let clip = root.join("courses/Real/01 - Clip.mp4");
        fs::create_dir_all(clip.parent().unwrap()).unwrap();
        let mut cmd = Command::new(&ffmpeg);
        cmd.args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=blue:s=64x48:d=2", "-pix_fmt", "yuv420p"]).arg(&clip);
        assert!(run_hidden(cmd) && clip.is_file());

        // The fixture's Course A holds text files named .mp4, which ffmpeg can't read.
        let done = rebuild(&root, Some(&ffmpeg)).unwrap();
        assert_eq!(done.made, 1);
        assert_eq!(done.failed, ["Course A"]);
        assert!(fs::metadata(root.join("courses/Real/cover.jpg")).unwrap().len() > 0);
        assert!(!root.join("courses/Course A/cover.jpg").exists(), "a failed attempt leaves no empty cover");
    }
}
