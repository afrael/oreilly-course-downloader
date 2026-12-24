# Library folder format

The downloader (Python) writes the library. The viewer (`viewer/`, Rust) reads it and writes back only the JSON files marked below. This file is the contract between them.

## Layout

```text
<downloads>/                         # The folder the viewer opens
├── library_state.json               # Viewer writes: tags, bookmarks, preferences, reading list
├── books/<book>/
│   ├── <book>.epub
│   └── book/
│       ├── index.html               # The reader page (web_viewer.html); a book without it is skipped
│       ├── *.opf                    # Metadata: dc:title, creator, publisher, date, description, subject
│       ├── toc.ncx                  # Fallback title and author
│       ├── notes.json               # Viewer writes: the reader's notes
│       └── ...                      # Text, images, styles, fonts
├── audiobooks/<item>/               # .m4a tracks, at any depth
│   ├── title.txt                    # Optional: the original title
│   ├── cover.jpg                    # Optional
│   └── progress.json                # Viewer writes: playback progress
└── courses/<item>/                  # .mp4 tracks, at any depth
    ├── <track>_transcript.txt       # Optional, beside its track
    ├── title.txt                    # Optional: the original title
    ├── course_structure.json        # Modules, lessons and videos. Rebuild library adds "resources"
    ├── *.pdf, *.url                 # Optional: resources, at any depth
    ├── cover.jpg                    # Optional
    └── progress.json                # Viewer writes: playback progress
```

- An audiobook or course folder with no `.mp4` or `.m4a` file is skipped.
- An audiobook or course is titled by the first line of its `title.txt` (UTF-8), or by its folder name without one. The folder name replaces characters like `:` and is cut at 80 characters. The downloader never overwrites a `title.txt`, so you can edit it.
- Track order is natural order on the relative path (`2 - x` before `10 - x`). A leading `NN - ` is dropped from titles and section names.
- The viewer serves only `books/`, `audiobooks/` and `courses/`, plus its own pages (`viewer/pages/`) and `/api/`.
- For a book's `index.html`, the viewer serves the current reader (`web_viewer.html`) with the OPF and NCX paths named in that file, so reader fixes reach books downloaded earlier. A page that names neither is served as it is.
- An item's notes and progress stay in its own folder, so copying or deleting an item takes them along, and a sync conflict costs one item, not the whole library.

## Old layout

Older versions kept books in `books/data/<book>/` and the state in `books/library_state.json`, beside copies of `index.html`, `player.html`, `serve_library.py` and `start_library.*`. On start, and when you choose a folder, the viewer moves each book to `books/<book>` and the state file to the root. It also rewrites reading-list keys from `data/<book>` to `books/<book>`. It skips a book whose new folder already exists and says so. The downloader refuses to run while `books/data/` exists, because it would miss those books and download them again. The leftover page, server and launcher copies can be deleted.

## Files the viewer writes

| File | Written by | Shape |
|---|---|---|
| `library_state.json` | Library page | Any JSON. Missing reads as `{"version":1,"preferences":{},"reading":[]}` |
| `books/<book>/book/notes.json` | Reader page | Any JSON. Missing reads as `[]` |
| `<audiobooks\|courses>/<item>/progress.json` | Player page | A JSON object: `last_track`, `completed` (list of tracks), `positions` (track to seconds), `updated` |
| `courses/<item>/course_structure.json` | Rebuild library | Adds `resources`. A missing file is created with one lesson that holds the videos |

The viewer writes each file to a temporary file that then replaces the target, so a crash never leaves half a file.

## Resources

`resources` in `course_structure.json` is a list, shown in the library's drawer:

- A PDF is `{"title", "file"}`, with `file` relative to the course folder.
- A link is `{"title", "url"}`, plus `file` when it comes from a `.url` shortcut. Only `http` and `https` links are used.

Rebuild library adds new files and drops entries whose file is gone. It keeps edited titles, and links without a `file`. The downloader keeps the list when it writes the file again.

## Covers

Books, in order:

1. `assets/`, `Images/` or `images/` + `cover`/`Cover` + `.png`/`.jpg`/`.jpeg`
2. The OPF item with `properties="cover-image"` (EPUB 3)
3. The OPF item named by `<meta name="cover">` (EPUB 2)
4. An OPF image item named `cover.*`, or with an id starting with `cover`
5. The first image on the cover page

Audiobooks without `cover.jpg` borrow the cover of a book whose title they contain (whole words, longest title wins, titles under 8 characters ignored).
