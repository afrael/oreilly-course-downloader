import http.client
import importlib.resources
import json
import threading
import types

import pytest


def load_server():
    src = (
        importlib.resources.files("oreilly_downloader.core.resources.templates")
        .joinpath("library_serve.py.template")
        .read_text(encoding="utf-8")
    )
    module = types.ModuleType("library_serve")
    exec(compile(src, "library_serve.py", "exec"), module.__dict__)
    return module


srv = load_server()


@pytest.fixture
def downloads(tmp_path):
    """Mirrors the real layout: books/ is the library root, media folders are its siblings."""
    (tmp_path / "books").mkdir()
    course = tmp_path / "courses" / "Course A"
    for rel in [
        "01 - Intro/01 - Welcome.mp4",
        "02 - Lesson 1/01 - Part/10 - Deep.mp4",
        "02 - Lesson 1/01 - Part/2 - Early.mp4",
    ]:
        (course / rel).parent.mkdir(parents=True, exist_ok=True)
        (course / rel).write_bytes(b"0123456789")
    (course / "01 - Intro/01 - Welcome_transcript.txt").write_text("[00:01] hi", encoding="utf-8")
    book = tmp_path / "audiobooks" / "Audio B" / "01 - Module" / "01 - Intro"
    book.mkdir(parents=True)
    (book / "02 - Chapter 1.m4a").write_bytes(b"x")
    empty = tmp_path / "audiobooks" / "Empty"
    empty.mkdir()
    (empty / "course_structure.json").write_text("{}", encoding="utf-8")
    return tmp_path


def test_scan_media_skips_empty_folders_and_counts_tracks(downloads):
    items = {i["folder"]: i for i in srv.scan_media(str(downloads / "books"))}
    assert set(items) == {"courses/Course A", "audiobooks/Audio B"}
    assert items["courses/Course A"]["type"] == "course"
    assert items["courses/Course A"]["track_count"] == 3
    assert items["audiobooks/Audio B"]["type"] == "audiobook"


def test_media_detail_orders_naturally_across_nesting_depths(downloads):
    detail = srv.media_detail(str(downloads / "books"), "courses/Course A")
    assert [t["title"] for t in detail["tracks"]] == ["Welcome", "Early", "Deep"]
    assert detail["tracks"][1]["section"] == "Lesson 1 / Part"
    assert detail["tracks"][0]["transcript_url"] == "/courses/Course%20A/01%20-%20Intro/01%20-%20Welcome_transcript.txt"
    assert detail["tracks"][1]["transcript_url"] is None


def test_progress_percent():
    tracks = ["a", "b", "c", "d"]
    assert srv.progress_percent({}, tracks) == 0
    assert srv.progress_percent({"last_track": "a"}, tracks) == 1
    assert srv.progress_percent({"completed": ["a", "b", "gone"]}, tracks) == 50
    assert srv.progress_percent({"completed": tracks}, tracks) == 100
    assert srv.progress_percent({"completed": "corrupt"}, tracks) == 0


@pytest.mark.parametrize(
    "header, expected",
    [
        ("bytes=0-", (0, 99)),
        ("bytes=10-19", (10, 19)),
        ("bytes=90-500", (90, 99)),
        ("bytes=-30", (70, 99)),
        ("bytes=-500", (0, 99)),
        ("bytes=5-1", None),
        ("bytes=0-1,5-6", None),
        ("items=0-1", None),
        ("bytes=-", None),
    ],
)
def test_parse_range(header, expected):
    assert srv.parse_range(header, 100) == expected


@pytest.mark.parametrize("header", ["bytes=100-", "bytes=-0"])
def test_parse_range_unsatisfiable(header):
    with pytest.raises(ValueError):
        srv.parse_range(header, 100)


def test_resolve_media_path_confines_to_media_folder(downloads):
    root = str(downloads / "books")
    assert srv.resolve_media_path("/data/x/book/index.html", root) is None
    assert srv.resolve_media_path("/courses-evil/x", root) is None
    assert srv.resolve_media_path("/courses/Course%20A/x.mp4", root).endswith("x.mp4")
    for bad in ["/courses/../books/library_state.json", "/courses/%2e%2e/%2e%2e/secret"]:
        with pytest.raises(PermissionError):
            srv.resolve_media_path(bad, root)


@pytest.mark.parametrize(
    "folder",
    ["courses", "courses/", "courses/..", "courses/a/b", "data/x", "courses/Missing", "courses/C:..", "courses/D:"],
)
def test_media_item_dir_rejects_bad_folders(downloads, folder):
    with pytest.raises((PermissionError, FileNotFoundError)):
        srv.media_item_dir(str(downloads / "books"), folder)


@pytest.fixture
def server(downloads, monkeypatch):
    monkeypatch.chdir(downloads / "books")
    httpd = srv.OReillyLibraryHTTPServer(("127.0.0.1", 0), srv.OReillyLibraryRequestHandler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    yield httpd.server_address[1]
    httpd.shutdown()
    httpd.server_close()


def request(port, method, path, headers=None, body=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    conn.request(method, path, body=body, headers=headers or {})
    resp = conn.getresponse()
    data = resp.read()
    conn.close()
    return resp, data


def test_http_range_and_progress_round_trip(server):
    url = "/courses/Course%20A/01%20-%20Intro/01%20-%20Welcome.mp4"

    resp, data = request(server, "GET", url, {"Range": "bytes=2-5"})
    assert resp.status == 206
    assert data == b"2345"
    assert resp.getheader("Content-Range") == "bytes 2-5/10"
    assert resp.getheader("Content-Type") == "video/mp4"

    resp, data = request(server, "GET", url)
    assert resp.status == 200 and data == b"0123456789"

    resp, _ = request(server, "GET", url, {"Range": "bytes=50-"})
    assert resp.status == 416

    resp, _ = request(server, "GET", "/courses/%2e%2e/books/library_state.json")
    assert resp.status == 403

    progress = {"last_track": "01 - Intro/01 - Welcome.mp4", "completed": ["01 - Intro/01 - Welcome.mp4"]}
    resp, _ = request(server, "POST", "/courses/Course A/progress.json".replace(" ", "%20"), body=json.dumps(progress))
    assert resp.status == 200
    resp, _ = request(server, "POST", "/courses/%2e%2e/progress.json", body="{}")
    assert resp.status == 403

    resp, data = request(server, "GET", "/api/media?folder=courses%2FCourse%20A")
    assert json.loads(data)["progress"] == progress

    resp, data = request(server, "GET", "/api/books")
    items = {i["folder"]: i for i in json.loads(data)}
    assert items["courses/Course A"]["progress"] == 33
