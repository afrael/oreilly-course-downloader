import json
import os
from unittest.mock import patch

import pytest
import yt_dlp

from oreilly_downloader.core.youtube import build_options, download_youtube, is_youtube_url


@pytest.mark.parametrize("url, expected", [
    ("https://www.youtube.com/watch?v=abc", True),
    ("https://youtube.com/playlist?list=PL1", True),
    ("https://m.youtube.com/watch?v=abc", True),
    ("https://youtu.be/abc", True),
    ("https://learning.oreilly.com/videos/x/123/", False),
    ("https://notyoutube.com/watch?v=abc", False),
    ("not a url", False),
])
def test_is_youtube_url(url, expected):
    assert is_youtube_url(url) is expected


def saved_path(tmp_path, info, **kwargs):
    ydl = yt_dlp.YoutubeDL(build_options(str(tmp_path), **kwargs))
    path = ydl.prepare_filename({"id": "x", "ext": "mp4", **info})  # pyright: ignore[reportArgumentType]
    return os.path.relpath(path, tmp_path)


def test_playlist_videos_share_a_numbered_course_folder(tmp_path):
    info = {"title": "Lesson 3", "playlist_title": "My Course", "playlist_index": 3}
    assert saved_path(tmp_path, info) == os.path.join("courses", "My Course", "003 - Lesson 3.mp4")


def test_single_video_gets_its_own_unnumbered_folder(tmp_path):
    assert saved_path(tmp_path, {"title": "Solo"}) == os.path.join("courses", "Solo", "Solo.mp4")


def test_long_titles_are_capped_at_80_characters(tmp_path):
    folder, name = os.path.split(os.path.relpath(saved_path(tmp_path, {"title": "x" * 200}), "courses"))
    assert folder == "x" * 80
    assert name == "x" * 80 + ".mp4"


@pytest.mark.parametrize("info, files, expected, videos", [
    ({"title": "Go: Fast | Safe", "webpage_url": "https://y/1"}, ["a.mp4"], "Go: Fast | Safe\n",
     [{"title": "Go: Fast | Safe", "url": "https://y/1"}]),
    ({"title": "List", "entries": [{"title": "One", "webpage_url": "https://y/1"}, None, {"title": "Two", "webpage_url": "https://y/2"}]},
     ["a.mp4", "b.mp4"], "List\n", [{"title": "One", "url": "https://y/1"}, {"title": "Two", "url": "https://y/2"}]),
    (None, ["a.mp4"], None, None),
    ({"title": "Gone"}, [], None, None),
])
def test_download_saves_the_original_title_and_structure(tmp_path, info, files, expected, videos):
    def extract_info(ydl, url):
        for name in files:
            ydl._post_hooks[0](str(tmp_path / name))
        return info

    with patch.object(yt_dlp.YoutubeDL, "extract_info", extract_info):
        assert download_youtube("https://youtu.be/abc", str(tmp_path)) == (str(tmp_path) if files else None)
    title_file = tmp_path / "title.txt"
    assert (title_file.read_text(encoding="utf-8") if title_file.exists() else None) == expected
    structure = tmp_path / "course_structure.json"
    assert structure.exists() == (videos is not None)
    if videos is not None:
        assert json.loads(structure.read_text(encoding="utf-8")) == {f"Lesson 1: {info['title']}": {"Videos": videos}}


def test_options_save_mp4_and_skip_the_rest_of_a_playlist_for_watch_urls(tmp_path):
    opts = dict(build_options(str(tmp_path)))
    assert opts["merge_output_format"] == "mp4"
    assert opts["noplaylist"] is True
    assert opts["ignoreerrors"] is True


def test_resolution_limits_the_format_sort(tmp_path):
    def format_sort(**kwargs):
        return list(build_options(str(tmp_path), **kwargs).get("format_sort") or [])

    assert "res:720" in format_sort(resolution="720p")
    assert not any(s.startswith("res:") for s in format_sort())


@pytest.mark.parametrize("argv", [
    ["oreilly-dl", "https://youtu.be/abc"],
    ["oreilly-dl", "https://example.com/v/1", "--youtube"],
])
def test_cli_routes_youtube_urls_without_starting_a_browser(tmp_path, argv):
    from oreilly_downloader.cli import main

    course_dir = str(tmp_path / "courses" / "Solo")
    with patch("sys.argv", argv + ["-o", str(tmp_path)]), \
         patch("oreilly_downloader.cli.SanityUtils.get_ffmpeg_path", return_value="ffmpeg"), \
         patch("oreilly_downloader.cli.download_youtube", return_value=course_dir) as download, \
         patch("oreilly_downloader.cli.generate_course_cover") as cover, \
         patch("oreilly_downloader.cli.process_course") as oreilly:
        main()
    download.assert_called_once_with(argv[1], str(tmp_path), "best", "ffmpeg")
    cover.assert_called_once_with(course_dir, "ffmpeg")
    oreilly.assert_not_called()


def test_cli_exits_nonzero_when_nothing_downloads(tmp_path):
    from oreilly_downloader.cli import main

    with patch("sys.argv", ["oreilly-dl", "https://youtu.be/gone", "-o", str(tmp_path)]), \
         patch("oreilly_downloader.cli.SanityUtils.get_ffmpeg_path", return_value="ffmpeg"), \
         patch("oreilly_downloader.cli.download_youtube", return_value=None), \
         patch("oreilly_downloader.cli.generate_course_cover") as cover, \
         pytest.raises(SystemExit) as exit_info:
        main()
    assert exit_info.value.code == 1
    cover.assert_not_called()


def test_cli_refuses_an_old_layout_library(tmp_path, monkeypatch):
    # Books in books/data/ would be missed and downloaded again; the Offline Library app moves them.
    from oreilly_downloader.cli import main

    monkeypatch.undo()  # restores the real layout check that conftest stubs out
    (tmp_path / "books" / "data" / "Old Book").mkdir(parents=True)
    with patch("sys.argv", ["oreilly-dl", "https://youtu.be/abc", "-o", str(tmp_path)]), \
         patch("oreilly_downloader.cli.download_youtube") as download, \
         pytest.raises(SystemExit) as exit_info:
        main()
    assert exit_info.value.code == 1
    download.assert_not_called()
