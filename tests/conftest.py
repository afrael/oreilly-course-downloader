import pytest


@pytest.fixture(autouse=True)
def _no_library_side_effects(monkeypatch):
    """Stops strategy tests from writing thumbnails.

    Strategy tests pass a MagicMock downloader whose output_dir acts like a path,
    so the real post-download hook would write into ./MagicMock/. The hook has
    its own tests in test_course_cover.py.
    """
    monkeypatch.setattr("oreilly_downloader.core.strategies.generate_course_cover", lambda *a, **k: None)


@pytest.fixture(autouse=True)
def _ignore_real_library_layout(monkeypatch):
    """CLI tests use the default ./downloads folder, so the real library's layout mustn't stop them."""
    monkeypatch.setattr("oreilly_downloader.cli._has_old_library_layout", lambda output_dir: False)
