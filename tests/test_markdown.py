"""Tests for the Markdown parser and heading-based chunker."""

from __future__ import annotations

import pytest

from elastane.markdown import chunk_markdown, extract_frontmatter, parse_markdown


class TestExtractFrontmatter:
    """Test YAML-style frontmatter extraction."""

    def test_valid_frontmatter(self) -> None:
        text = "---\nStatus: draft\nCreated: 2026-04-12\n---\n\n# Title\n\nBody."
        fm, body = extract_frontmatter(text)
        assert fm.raw == {"Status": "draft", "Created": "2026-04-12"}
        assert body.startswith("# Title")

    def test_no_frontmatter(self) -> None:
        text = "# Title\n\nBody text."
        fm, body = extract_frontmatter(text)
        assert fm.raw == {}
        assert body == text

    def test_frontmatter_colon_in_value(self) -> None:
        text = "---\nTitle: foo: bar: baz\n---\n\nContent."
        fm, body = extract_frontmatter(text)
        assert fm.raw == {"Title": "foo: bar: baz"}
        assert body == "Content."

    def test_empty_frontmatter_block(self) -> None:
        text = "---\n---\n\nContent."
        fm, body = extract_frontmatter(text)
        assert fm.raw == {}
        assert body == "Content."

    def test_no_closing_delimiter(self) -> None:
        text = "---\nkey: value\nno closing"
        fm, body = extract_frontmatter(text)
        assert fm.raw == {}
        assert body == text

    def test_strips_single_leading_blank_line(self) -> None:
        text = "---\nkey: val\n---\n\nContent here."
        _, body = extract_frontmatter(text)
        assert body == "Content here."

    def test_preserves_content_when_no_blank_after_delim(self) -> None:
        text = "---\nkey: val\n---\nContent here."
        _, body = extract_frontmatter(text)
        assert body == "Content here."


class TestChunkMarkdown:
    """Test heading-based chunking."""

    def test_single_heading(self) -> None:
        text = "# Title\n\nSome content here."
        chunks = chunk_markdown(text)
        assert len(chunks) == 1
        assert chunks[0].heading_hierarchy == ["Title"]
        assert chunks[0].heading_level == 1
        assert "Some content here." in chunks[0].content

    def test_multi_level_hierarchy(self) -> None:
        text = "# H1\n\nIntro.\n\n## H2\n\nDetails.\n\n### H3\n\nDeep details."
        chunks = chunk_markdown(text)
        assert len(chunks) == 3
        assert chunks[0].heading_hierarchy == ["H1"]
        assert chunks[1].heading_hierarchy == ["H1", "H2"]
        assert chunks[2].heading_hierarchy == ["H1", "H2", "H3"]

    def test_same_level_resets_stack(self) -> None:
        text = "## A\n\nContent A.\n\n## B\n\nContent B."
        chunks = chunk_markdown(text)
        assert len(chunks) == 2
        assert chunks[0].heading_hierarchy == ["A"]
        assert chunks[1].heading_hierarchy == ["B"]

    def test_higher_level_pops_stack(self) -> None:
        text = "# H1\n\nA.\n\n## H2\n\nB.\n\n# H1b\n\nC."
        chunks = chunk_markdown(text)
        assert len(chunks) == 3
        assert chunks[2].heading_hierarchy == ["H1b"]
        assert chunks[2].heading_level == 1

    def test_no_headings(self) -> None:
        text = "Just plain text\nwith multiple lines."
        chunks = chunk_markdown(text)
        assert len(chunks) == 1
        assert chunks[0].heading_level == 0
        assert chunks[0].heading_hierarchy == []

    def test_preamble_before_first_heading(self) -> None:
        text = "Preamble text.\n\n# First Heading\n\nContent."
        chunks = chunk_markdown(text)
        assert len(chunks) == 2
        assert chunks[0].heading_level == 0
        assert chunks[0].heading_hierarchy == []
        assert "Preamble" in chunks[0].content
        assert chunks[1].heading_hierarchy == ["First Heading"]

    def test_adjacent_headings_empty_sections(self) -> None:
        text = "# A\n## B\n\nOnly B has content."
        chunks = chunk_markdown(text)
        # A has no content, so only B is emitted
        assert len(chunks) == 1
        assert chunks[0].heading_hierarchy == ["A", "B"]

    def test_chunk_index_sequential(self) -> None:
        text = "# A\n\nA.\n\n# B\n\nB.\n\n# C\n\nC."
        chunks = chunk_markdown(text)
        assert [c.index for c in chunks] == [0, 1, 2]


class TestCodeBlockHandling:
    """Test that # inside code blocks is not treated as a heading."""

    def test_backtick_fence(self) -> None:
        text = (
            "# Real Heading\n\nBefore code.\n\n```\n# Not a heading\ncode here\n```\n\nAfter code."
        )
        chunks = chunk_markdown(text)
        assert len(chunks) == 1
        assert "# Not a heading" in chunks[0].content

    def test_tilde_fence(self) -> None:
        text = "# Real Heading\n\n~~~\n# Also not a heading\n~~~\n\nDone."
        chunks = chunk_markdown(text)
        assert len(chunks) == 1
        assert "# Also not a heading" in chunks[0].content

    def test_fence_with_language(self) -> None:
        text = "# Title\n\n```python\n# comment\ndef foo(): pass\n```\n\nEnd."
        chunks = chunk_markdown(text)
        assert len(chunks) == 1
        assert "# comment" in chunks[0].content

    def test_hash_after_fence_closes(self) -> None:
        text = "# Before\n\n```\ncode\n```\n\n# After\n\nPost-fence content."
        chunks = chunk_markdown(text)
        assert len(chunks) == 2
        assert chunks[0].heading_hierarchy == ["Before"]
        assert chunks[1].heading_hierarchy == ["After"]


class TestOversizedSplitting:
    """Test that oversized chunks are split at paragraph boundaries."""

    def test_split_at_paragraph_boundary(self) -> None:
        # Create two paragraphs, each ~10 words, with max_tokens=12
        para1 = "word " * 10
        para2 = "other " * 10
        text = f"# Heading\n\n{para1.strip()}\n\n{para2.strip()}"
        chunks = chunk_markdown(text, max_tokens=12)
        assert len(chunks) == 2
        assert chunks[0].heading_hierarchy == ["Heading"]
        assert chunks[1].heading_hierarchy == ["Heading"]

    def test_heading_context_prepended_to_sub_chunks(self) -> None:
        para1 = "word " * 10
        para2 = "other " * 10
        text = f"# Top\n\n## Sub\n\n{para1.strip()}\n\n{para2.strip()}"
        chunks = chunk_markdown(text, max_tokens=12)
        assert len(chunks) >= 2
        # Second sub-chunk should have heading context prepended
        assert chunks[1].content.startswith("# Top\n\n## Sub\n\n")

    def test_under_limit_not_split(self) -> None:
        text = "# Short\n\nJust a few words."
        chunks = chunk_markdown(text, max_tokens=800)
        assert len(chunks) == 1

    def test_no_paragraph_breaks_stays_single(self) -> None:
        long_line = "word " * 100
        text = f"# Heading\n\n{long_line.strip()}"
        chunks = chunk_markdown(text, max_tokens=10)
        # Can't split without paragraph boundaries — stays as one chunk
        assert len(chunks) == 1


class TestParseMarkdown:
    """Integration test for the top-level parse_markdown function."""

    def test_full_document(self) -> None:
        doc = (
            "---\n"
            "Status: draft\n"
            "Type: proposal\n"
            "---\n"
            "\n"
            "# Project Setup\n"
            "\n"
            "Introduction paragraph.\n"
            "\n"
            "## Design\n"
            "\n"
            "Design details.\n"
            "\n"
            "```python\n"
            "# This is a code comment, not a heading\n"
            "x = 1\n"
            "```\n"
            "\n"
            "## Implementation\n"
            "\n"
            "Impl details.\n"
        )
        fm, chunks = parse_markdown(doc)
        assert fm.raw == {"Status": "draft", "Type": "proposal"}
        assert len(chunks) == 3
        assert chunks[0].heading_hierarchy == ["Project Setup"]
        assert chunks[1].heading_hierarchy == ["Project Setup", "Design"]
        assert "# This is a code comment" in chunks[1].content
        assert chunks[2].heading_hierarchy == ["Project Setup", "Implementation"]

    def test_document_no_frontmatter(self) -> None:
        doc = "# Just a doc\n\nContent."
        fm, chunks = parse_markdown(doc)
        assert fm.raw == {}
        assert len(chunks) == 1

    @pytest.mark.parametrize(
        ("heading", "expected_level"),
        [
            ("# H1", 1),
            ("## H2", 2),
            ("### H3", 3),
            ("#### H4", 4),
            ("##### H5", 5),
            ("###### H6", 6),
        ],
    )
    def test_all_heading_levels(self, heading: str, expected_level: int) -> None:
        text = f"{heading}\n\nContent."
        _, chunks = parse_markdown(text)
        assert len(chunks) == 1
        assert chunks[0].heading_level == expected_level
