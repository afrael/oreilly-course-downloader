from oreilly_downloader import cli


def test_on24_vtt_saves_transcript(tmp_path, monkeypatch):
    monkeypatch.setattr(cli.VttProcessor, "download_vtt", staticmethod(lambda url: "WEBVTT"))
    monkeypatch.setattr(cli.VttProcessor, "parse_vtt", staticmethod(lambda content: ["caption"]))
    monkeypatch.setattr(cli.VttProcessor, "format_transcript", staticmethod(lambda captions, name: f"{name}: transcript"))

    cli._handle_on24_vtt("https://example.com/event.vtt", "Event", str(tmp_path))

    out = tmp_path / "Event" / "full_transcript.txt"
    assert out.read_text(encoding="utf-8") == "Event: transcript"
