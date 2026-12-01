import shutil
import subprocess

import pytest

from oreilly_downloader.core.downloader import generate_course_cover

FFMPEG = shutil.which("ffmpeg") or "ffmpeg"
pytestmark = pytest.mark.skipif(not shutil.which("ffmpeg"), reason="ffmpeg not installed")


def make_video(path, seconds):
    path.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [FFMPEG, "-y", "-loglevel", "error", "-f", "lavfi", "-i", f"testsrc=duration={seconds}:size=320x180:rate=10", str(path)],
        check=True,
    )


def test_uses_first_video_in_natural_order_even_when_short(tmp_path):
    # "2 - ..." sorts before "10 - ..."; the 3s video forces the fallback past the 30s and 5s seeks.
    make_video(tmp_path / "01 - Intro" / "10 - Later.mp4", 1)
    make_video(tmp_path / "01 - Intro" / "2 - First.mp4", 3)
    cover = generate_course_cover(str(tmp_path), FFMPEG)
    assert cover and (tmp_path / "cover.jpg").stat().st_size > 0


def test_keeps_existing_cover_and_handles_no_videos(tmp_path):
    assert generate_course_cover(str(tmp_path), FFMPEG) is None
    assert not (tmp_path / "cover.jpg").exists()
    (tmp_path / "cover.jpg").write_bytes(b"mine")
    make_video(tmp_path / "01 - a.mp4", 1)
    generate_course_cover(str(tmp_path), FFMPEG)
    assert (tmp_path / "cover.jpg").read_bytes() == b"mine"


def test_missing_ffmpeg_returns_none(tmp_path):
    make_video(tmp_path / "01 - a.mp4", 1)
    assert generate_course_cover(str(tmp_path), str(tmp_path / "no-ffmpeg.exe")) is None
    assert not (tmp_path / "cover.jpg").exists()
