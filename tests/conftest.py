import pytest


@pytest.fixture(autouse=True)
def _no_library_side_effects(monkeypatch):
    """Stops strategy tests from writing library files or thumbnails.

    Strategy tests pass a MagicMock downloader whose output_dir acts like a path,
    so the real post-download hooks would write into ./MagicMock/. The hooks have
    their own tests in test_library_server.py and test_course_cover.py.
    """
    monkeypatch.setattr("oreilly_downloader.core.strategies.update_offline_library", lambda *a, **k: None)
    monkeypatch.setattr("oreilly_downloader.core.strategies.generate_course_cover", lambda *a, **k: None)
