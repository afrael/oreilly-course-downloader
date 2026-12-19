# Library folder format

The downloader (Python) writes the library. The viewer (`viewer/`, Rust, and the older `serve_library.py`) reads it and writes back only the three JSON files marked below. This file is the contract between them.

## Layout

```text
<downloads>/                         # The folder the viewer opens
├── books/
│   ├── library_state.json           # Viewer writes: tags, bookmarks, preferences, reading list
│   └── data/<book>/
│       ├── <book>.epub
│       └── book/
│           ├── index.html           # The reader page (web_viewer.html); a book without it is skipped
│           ├── *.opf                # Metadata: dc:title, creator, publisher, date, description, subject
│           ├── toc.ncx              # Fallback title and author
│           ├── notes.json           # Viewer writes: the reader's notes
│           └── ...                  # Text, images, styles, fonts
├── audiobooks/<item>/               # .m4a tracks, at any depth
│   ├── cover.jpg                    # Optional
│   └── progress.json                # Viewer writes: playback progress
└── courses/<item>/                  # .mp4 tracks, at any depth
    ├── <track>_transcript.txt       # Optional, beside its track
    ├── cover.jpg                    # Optional
    └── progress.json                # Viewer writes: playback progress
```

- An audiobook or course folder with no `.mp4` or `.m4a` file is skipped.
- Track order is natural order on the relative path (`2 - x` before `10 - x`). A leading `NN - ` is dropped from titles and section names.
- The downloader still writes `index.html`, `player.html`, `serve_library.py` and the launchers into `books/`. The Rust viewer ignores them and serves its own copies, built from the same templates.

## Files the viewer writes

| File | Written by | Shape |
|---|---|---|
| `books/library_state.json` | Library page | Any JSON. Missing reads as `{"version":1,"preferences":{},"reading":[]}` |
| `books/data/<book>/book/notes.json` | Reader page | Any JSON. Missing reads as `[]` |
| `<audiobooks\|courses>/<item>/progress.json` | Player page | A JSON object: `last_track`, `completed` (list of tracks), `positions` (track to seconds), `updated` |

The Rust viewer writes each file to a temporary file that then replaces the target, so a crash never leaves half a file. `serve_library.py` does this only for `progress.json`.

## Covers

Books, in order:

1. `assets/`, `Images/` or `images/` + `cover`/`Cover` + `.png`/`.jpg`/`.jpeg`
2. The OPF item with `properties="cover-image"` (EPUB 3)
3. The OPF item named by `<meta name="cover">` (EPUB 2)
4. An OPF image item named `cover.*`, or with an id starting with `cover`
5. The first image on the cover page

Audiobooks without `cover.jpg` borrow the cover of a book whose title they contain (whole words, longest title wins, titles under 8 characters ignored).
