"""Downloads YouTube videos and playlists into <output_dir>/courses, where the offline library lists them as courses."""
import os
import urllib.parse
from typing import Optional

YOUTUBE_HOSTS = ("youtube.com", "youtu.be")


def is_youtube_url(url: str) -> bool:
    host = (urllib.parse.urlsplit(url).hostname or "").lower()
    return any(host == h or host.endswith("." + h) for h in YOUTUBE_HOSTS)


def build_options(output_dir: str, resolution: str = "best", ffmpeg_path: Optional[str] = None):
    """Returns yt-dlp options, built from the same flags the yt-dlp command line takes.

    A playlist becomes one course folder with numbered videos ("003 - Title.mp4").
    A single video gets a folder of its own. A watch URL that also names a playlist
    downloads only that video. Names are capped at 80 characters, like O'Reilly courses.
    """
    import yt_dlp

    template = os.path.join(
        os.path.abspath(output_dir), "courses",
        "%(playlist_title,title).80s", "%(playlist_index&{:03d} - |)s%(title).80s.%(ext)s",
    )

    # "-t mp4" picks H.264/AAC where it can and remuxes to .mp4, the only video type the library plays.
    # "--ignore-errors" lets a playlist continue past private or removed videos.
    args = ["-t", "mp4", "--no-playlist", "--ignore-errors", "-o", template]
    if resolution != "best":
        args += ["-S", f"res:{resolution.rstrip('p')}"]
    if ffmpeg_path:
        args += ["--ffmpeg-location", ffmpeg_path]
    return yt_dlp.parse_options(args).ydl_opts


def download_youtube(url: str, output_dir: str, resolution: str = "best", ffmpeg_path: Optional[str] = None) -> Optional[str]:
    """Downloads a video or playlist. Returns the course folder, or None when nothing was saved."""
    import yt_dlp

    saved = []
    options = build_options(output_dir, resolution, ffmpeg_path)
    options["post_hooks"] = [saved.append]
    with yt_dlp.YoutubeDL(options) as ydl:
        ydl.download([url])
    return os.path.dirname(saved[0]) if saved else None
