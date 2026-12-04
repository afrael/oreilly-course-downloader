import http.client
import importlib.resources
import json
import os
import threading
import types

import pytest


def load_server(template="library_serve.py.template"):
    src = (
        importlib.resources.files("oreilly_downloader.core.resources.templates")
        .joinpath(template)
        .read_text(encoding="utf-8")
    )
    module = types.ModuleType(template.split(".")[0])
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


def test_progress_percent_counts_tracks_when_lengths_unknown():
    tracks = dict.fromkeys(["a", "b", "c", "d"], 0)
    assert srv.progress_percent({}, tracks) == 0
    assert srv.progress_percent({"last_track": "a"}, tracks) == 1
    assert srv.progress_percent({"completed": ["a", "b", "gone"]}, tracks) == 50
    assert srv.progress_percent({"completed": list(tracks)}, tracks) == 100
    assert srv.progress_percent({"completed": "corrupt"}, tracks) == 0


def test_progress_percent_weights_by_length_and_position():
    # One 37-minute video watched to 6 seconds from the end, not yet marked completed.
    assert srv.progress_percent({"last_track": "v", "positions": {"v": 2245}}, {"v": 2251.6}) == 99
    tracks = {"a": 100, "b": 300}
    assert srv.progress_percent({"completed": ["a"]}, tracks) == 25
    assert srv.progress_percent({"completed": ["a"], "positions": {"b": 150}}, tracks) == 62
    # Stale or corrupt positions can't push past the track or below zero.
    assert srv.progress_percent({"positions": {"a": 999, "b": -5}, "last_track": "a"}, tracks) == 25
    assert srv.progress_percent({"positions": {"a": "x"}, "last_track": "a"}, tracks) == 1
    # Only an all-completed item reaches 100.
    assert srv.progress_percent({"positions": {"a": 100, "b": 300}}, tracks) == 99
    assert srv.progress_percent({"completed": ["a", "b"]}, tracks) == 100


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


def make_book(root, files, opf=None):
    book = root / "book"
    for rel, content in files.items():
        (book / rel).parent.mkdir(parents=True, exist_ok=True)
        (book / rel).write_text(content, encoding="utf-8")
    if opf is not None:
        (book / "content.opf").write_text(f"<package><manifest>{opf}</manifest></package>", encoding="utf-8")
    return book


def cover_of(book):
    return srv.find_cover(str(book))


def test_find_cover_is_relative_when_library_is_behind_a_link(tmp_path):
    real = tmp_path / "real"
    make_book(real, {"Images/cover0001.jpg": ""},
              '<meta name="cover" content="c"/><item id="c" href="Images/cover0001.jpg" media-type="image/jpeg"/>')
    link = tmp_path / "link"
    try:
        os.symlink(real, link, target_is_directory=True)
    except (OSError, NotImplementedError):
        pytest.skip("symlinks not permitted here")
    assert srv.find_cover(str(link / "book")) == "Images/cover0001.jpg"


def test_find_cover_prefers_legacy_path(tmp_path):
    book = make_book(tmp_path, {"assets/cover.png": "", "images/other.jpg": ""},
                     '<item id="c" href="images/other.jpg" media-type="image/jpeg" properties="cover-image"/>')
    assert cover_of(book) == "assets/cover.png"


def test_find_cover_epub3_cover_image_property(tmp_path):
    book = make_book(tmp_path, {"images/978.jpg": ""},
                     '<item properties="cover-image" href="images/978.jpg" id="x" media-type="image/jpeg"/>')
    assert cover_of(book) == "images/978.jpg"


def test_find_cover_epub2_meta(tmp_path):
    book = make_book(tmp_path, {"Images/cover0001.jpg": ""},
                     '<meta name="cover" content="cov"/><item id="cov" href="Images/cover0001.jpg" media-type="image/jpeg"/>')
    assert cover_of(book) == "Images/cover0001.jpg"


def test_find_cover_uses_cover_named_image_when_meta_id_is_dangling(tmp_path):
    # Leanpub-style: the meta points at a missing id, and the cover page's img path is broken.
    book = make_book(tmp_path, {
        "resources/images/cover.png": "",
        "resources/images/Backcover.png": "",
        "text/cover.xhtml": '<img src="resources/images/cover.png"/>',
    }, '<meta name="cover" content="__missing_id"/>'
       '<item id="back" href="resources/images/Backcover.png" media-type="image/png"/>'
       '<item id="text_cover_xhtml" href="text/cover.xhtml" media-type="application/xhtml+xml"/>'
       '<item id="cover.png" href="resources/images/cover.png" media-type="image/png"/>')
    assert cover_of(book) == "resources/images/cover.png"


def test_find_cover_reads_cover_page_relative_to_page(tmp_path):
    book = make_book(tmp_path, {
        "xhtml/cover.xhtml": '<html><body><img role="doc-cover" src="../images/front.jpg"/></body></html>',
        "images/front.jpg": "",
    }, '<item id="html-cover-page" href="xhtml/cover.xhtml" media-type="application/xhtml+xml"/>')
    assert cover_of(book) == "images/front.jpg"


def test_find_cover_without_opf_uses_cover_page(tmp_path):
    book = make_book(tmp_path, {"cover.html": '<img src="graphics/9780.jpg">', "graphics/9780.jpg": ""})
    assert cover_of(book) == "graphics/9780.jpg"


def test_find_cover_ignores_missing_and_escaping_hrefs(tmp_path):
    (tmp_path / "secret.jpg").write_text("", encoding="utf-8")
    book = make_book(tmp_path, {"cover.html": '<img src="../../secret.jpg">'},
                     '<item properties="cover-image" href="nope.jpg" media-type="image/jpeg"/>')
    assert srv.find_cover(str(book)) is None


def test_find_cover_rescans_when_book_folder_changes(tmp_path):
    book = make_book(tmp_path, {"images/other.jpg": ""})
    assert cover_of(book) is None
    (book / "assets").mkdir()
    (book / "assets" / "cover.png").write_text("", encoding="utf-8")
    # Bump the folder mtime explicitly, since coarse filesystem clocks can repeat a timestamp.
    st = os.stat(book)
    os.utime(book, ns=(st.st_atime_ns, st.st_mtime_ns + 10**9))
    assert cover_of(book) == "assets/cover.png"


def test_borrow_book_covers_matches_longest_whole_title():
    books = [
        {"type": "book", "folder": "data/AI Engineering", "title": "AI Engineering", "cover_url": "/ai-eng.png"},
        {"type": "book", "folder": "data/AI Agents in Action", "title": "AI Agents in Action", "cover_url": "/agents.png"},
        {"type": "book", "folder": "data/Designing Data-Intensive Applications, 2nd Edition",
         "title": "Designing Data-Intensive Applications", "cover_url": "/ddia.png"},
        {"type": "book", "folder": "data/AI", "title": "AI", "cover_url": "/too-short.png"},
    ]
    items = [
        {"type": "audiobook", "title": "Chapter 4 - AI Engineering", "cover_url": ""},
        {"type": "audiobook", "title": "Chapter 1. The rise of AI agents - AI Agents in Action, Second Edition", "cover_url": ""},
        {"type": "audiobook", "title": "Chapter 1 - Designing Data-Intensive Applications, 2nd Edition", "cover_url": ""},
        {"type": "audiobook", "title": "AI Systems Performance Engineering", "cover_url": ""},
        {"type": "audiobook", "title": "Has Own", "cover_url": "/own.jpg"},
        {"type": "course", "title": "AI Engineering", "cover_url": ""},
    ]
    covers = [i["cover_url"] for i in srv.borrow_book_covers(items, books)]
    assert covers == ["/ai-eng.png", "/agents.png", "/ddia.png", "", "/own.jpg", ""]


def test_scan_media_reports_cover_jpg(downloads):
    (downloads / "courses" / "Course A" / "cover.jpg").write_bytes(b"jpg")
    items = {i["folder"]: i for i in srv.scan_media(str(downloads / "books"))}
    assert items["courses/Course A"]["cover_url"] == "/courses/Course%20A/cover.jpg"
    assert items["audiobooks/Audio B"]["cover_url"] == ""


def box(kind, payload):
    return (8 + len(payload)).to_bytes(4, "big") + kind + payload


def mp4_bytes(seconds, version=0, timescale=1000):
    """A minimal MP4: ftyp, then mdat, then moov holding mvhd (moov last, as in non-faststart files)."""
    ticks = int(seconds * timescale)
    if version == 1:
        fields = bytes(16) + timescale.to_bytes(4, "big") + ticks.to_bytes(8, "big")
    else:
        fields = bytes(8) + timescale.to_bytes(4, "big") + ticks.to_bytes(4, "big")
    mvhd = box(b"mvhd", bytes([version, 0, 0, 0]) + fields + bytes(80))
    return box(b"ftyp", b"isom" + bytes(4)) + box(b"mdat", bytes(1000)) + box(b"moov", box(b"udta", bytes(4)) + mvhd)


@pytest.mark.parametrize("version", [0, 1])
def test_mp4_duration_reads_mvhd_after_mdat(tmp_path, version):
    path = tmp_path / "a.mp4"
    path.write_bytes(mp4_bytes(125.5, version))
    assert srv.mp4_duration(str(path)) == 125.5


def test_mp4_duration_is_zero_for_unreadable_files(tmp_path):
    path = tmp_path / "bad.mp4"
    path.write_bytes(b"not an mp4")
    assert srv.mp4_duration(str(path)) == 0
    assert srv.mp4_duration(str(tmp_path / "missing.mp4")) == 0


def test_scan_media_totals_track_durations(downloads):
    course = downloads / "courses" / "Timed"
    course.mkdir()
    (course / "01 - A.mp4").write_bytes(mp4_bytes(60))
    (course / "02 - B.mp4").write_bytes(mp4_bytes(90.4))
    items = {i["folder"]: i for i in srv.scan_media(str(downloads / "books"))}
    assert items["courses/Timed"]["duration"] == 150
    assert items["courses/Course A"]["duration"] == 0


def test_scan_media_reuses_durations_until_file_changes(downloads, monkeypatch):
    track = downloads / "courses" / "Timed" / "01 - A.mp4"
    track.parent.mkdir()
    track.write_bytes(mp4_bytes(60))
    reads = []
    real = srv.mp4_duration
    monkeypatch.setattr(srv, "mp4_duration", lambda path: reads.append(path) or real(path))

    def duration():
        return {i["folder"]: i for i in srv.scan_media(str(downloads / "books"))}["courses/Timed"]["duration"]

    assert duration() == 60
    assert duration() == 60
    assert reads.count(str(track)) == 1
    track.write_bytes(mp4_bytes(90) + bytes(10))
    assert duration() == 90


@pytest.mark.parametrize("title, description, expected", [
    ("Redis Essentials- Improving Your Database Performance", "", "Data Engineering"),
    ("Building Event-Driven Microservices, 2nd Edition", "", "Software Architecture"),
    # Business has more title hits (investing, stocks, etfs, markets) than AI & ML (ai).
    ("Smart Investing with AI- Stocks, ETFs, and Markets", "", "Business"),
    # No title keyword, so the description decides.
    ("The Intelligent Reader", "A classic guide to value investing in stocks.", "Business"),
    # A title hit outweighs several description hits.
    ("Learning Python", "Covers security, security policy, and security testing.", "Programming Languages"),
    # Keywords match whole words only: "ai" in "Maintaining" doesn't count.
    ("Maintaining Gardens", "", ""),
])
def test_guess_category(title, description, expected):
    assert srv.guess_category(title, description) == expected


def test_scan_media_guesses_category_from_folder_name(downloads):
    course = downloads / "courses" / "Critical Thinking at Work"
    course.mkdir()
    (course / "01 - Intro.mp4").write_bytes(b"x")
    items = {i["folder"]: i for i in srv.scan_media(str(downloads / "books"))}
    assert items["courses/Critical Thinking at Work"]["category"] == "Soft Skills"
    assert items["courses/Course A"]["category"] == ""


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


@pytest.mark.parametrize("template, handler", [
    ("library_serve.py.template", "OReillyLibraryRequestHandler"),
    ("serve.py.template", "OReillyRequestHandler"),
])
def test_client_disconnect_ends_keep_alive_loop(template, handler, monkeypatch):
    # Without this, handle() retries the dead socket forever and pins a CPU core.
    module = load_server(template)

    def hang_up(_self):
        raise ConnectionResetError

    monkeypatch.setattr(module.http.server.BaseHTTPRequestHandler, "handle_one_request", hang_up)
    cls = getattr(module, handler)
    request = cls.__new__(cls)
    request.close_connection = False
    request.handle_one_request()
    assert request.close_connection
