from types import SimpleNamespace

import pytest

from oreilly_downloader.core.strategies import course_title


@pytest.mark.parametrize("tab, chapters, expected", [
    ("Chapter 1 - Designing Data-Intensive Applications, 2nd Edition [Audiobook]", ["Chapter 1", "Chapter 10"],
     "Designing Data-Intensive Applications, 2nd Edition"),
    ("Chapter 1. The rise of AI agents - AI Agents in Action, Second Edition [Audiobook]",
     ["AI Agents in Action, Second Edition", "Chapter 1. The rise of AI agents"], "AI Agents in Action, Second Edition"),
    ("A - B - Course [Video]", ["A", "A - B"], "Course"),
    # A dash in the course's own title stays.
    ("MCP for Leaders - Architecting Context-Driven AI [Video]", ["Introduction"], "MCP for Leaders - Architecting Context-Driven AI"),
    ("Managing Up", ["Managing Up", ""], "Managing Up"),
    ("", ["Chapter 1"], "OReilly Extracted Item"),
])
def test_course_title_drops_the_chapter(tab, chapters, expected):
    context = SimpleNamespace(scraper=SimpleNamespace(course_title=tab), driver=None)
    structure = {"Module": {"Videos": [{"title": c, "url": ""} for c in chapters]}}
    assert course_title(context, structure) == expected
