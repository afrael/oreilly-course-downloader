import importlib.resources
import os

def _load(filename: str) -> str:
    ref = importlib.resources.files("oreilly_downloader.core.resources.templates").joinpath(filename)
    return ref.read_text(encoding="utf-8")

ORM_ICONS_CSS_TEMPLATE = _load("orm_icons.css")
LIBRARY_INDEX_HTML_TEMPLATE = _load("library_index.html")
LIBRARY_PLAYER_HTML_TEMPLATE = _load("player.html")
LIBRARY_SERVE_PY_TEMPLATE = _load("library_serve.py.template")
LIBRARY_BAT_LAUNCHER_TEMPLATE = _load("library_launch.bat")
LIBRARY_SH_LAUNCHER_TEMPLATE = _load("library_launch.sh")


def write_library_files(library_dir: str) -> None:
    """Writes the offline library dashboard, media player, server, and launchers into library_dir.

    library_dir is downloads/books. The server also serves the sibling audiobooks/ and courses/ folders.
    """
    os.makedirs(library_dir, exist_ok=True)
    files = {
        "index.html": LIBRARY_INDEX_HTML_TEMPLATE,
        "player.html": LIBRARY_PLAYER_HTML_TEMPLATE,
        "serve_library.py": LIBRARY_SERVE_PY_TEMPLATE,
        "start_library.bat": LIBRARY_BAT_LAUNCHER_TEMPLATE,
        "start_library.sh": LIBRARY_SH_LAUNCHER_TEMPLATE,
    }
    for name, content in files.items():
        with open(os.path.join(library_dir, name), "w", encoding="utf-8") as f:
            f.write(content)
    try:
        os.chmod(os.path.join(library_dir, "start_library.sh"), 0o755)
        os.chmod(os.path.join(library_dir, "serve_library.py"), 0o755)
    except OSError:
        pass


def update_offline_library(output_dir: str) -> None:
    """Writes the offline library into <output_dir>/books, which also lists audiobooks and courses."""
    from .browsers import Logger

    library_dir = os.path.join(output_dir, "books")
    try:
        write_library_files(library_dir)
    except OSError as e:
        Logger.warning(f"Could not update the offline library: {e}")
        return
    Logger.success(f"Offline library updated at: {library_dir}")
    Logger.info(f"Run '{os.path.join(library_dir, 'start_library.bat')}' (Windows) or './start_library.sh' (Mac/Linux) to open it.")
