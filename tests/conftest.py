import pytest


@pytest.fixture(autouse=True)
def _no_library_side_effects(monkeypatch):
    """Stops strategy tests from writing thumbnails.

    Strategy tests pass a MagicMock downloader whose output_dir acts like a path,
    so the real post-download hook would write into ./MagicMock/. The hook has
    its own tests in test_course_cover.py.
    """
    monkeypatch.setattr("oreilly_downloader.core.strategies.generate_course_cover", lambda *a, **k: None)
