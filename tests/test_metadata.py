"""Tests for metadata enrichment."""

from __future__ import annotations

from pathlib import Path

from elastane.markdown import Chunk, Frontmatter, parse_markdown
from elastane.metadata import (
    build_metadata_prefix,
    enrich_chunks,
)


class TestBuildMetadataPrefix:
    """Test metadata prefix generation."""

    def test_all_fields_present(self) -> None:
        fm = Frontmatter(raw={"Status": "draft"})
        chunk = Chunk(
            heading_hierarchy=["Design", "Config"],
            heading_level=2,
            content="details",
            index=0,
        )
        prefix = build_metadata_prefix(Path("docs/setup.md"), fm, chunk)
        assert "[Document: docs/setup.md]" in prefix
        assert "[Status: draft]" in prefix
        assert "[Section: Design > Config]" in prefix

    def test_missing_status(self) -> None:
        fm = Frontmatter(raw={})
        chunk = Chunk(heading_hierarchy=["Intro"], heading_level=1, content="text", index=0)
        prefix = build_metadata_prefix(Path("doc.md"), fm, chunk)
        assert "[Status:" not in prefix
        assert "[Section: Intro]" in prefix

    def test_no_heading_hierarchy(self) -> None:
        fm = Frontmatter(raw={"Status": "active"})
        chunk = Chunk(heading_hierarchy=[], heading_level=0, content="preamble", index=0)
        prefix = build_metadata_prefix(Path("doc.md"), fm, chunk)
        assert "[Section:" not in prefix
        assert "[Status: active]" in prefix

    def test_status_case_insensitive(self) -> None:
        fm = Frontmatter(raw={"status": "accepted"})
        chunk = Chunk(heading_hierarchy=[], heading_level=0, content="text", index=0)
        prefix = build_metadata_prefix(Path("doc.md"), fm, chunk)
        assert "[Status: accepted]" in prefix


class TestEnrichChunks:
    """Test the top-level enrichment function."""

    def test_full_document_enrichment(self) -> None:
        doc = (
            "---\n"
            "Status: draft\n"
            "---\n"
            "\n"
            "# Summary\n"
            "\n"
            "Overview text.\n"
            "\n"
            "## Design\n"
            "\n"
            "Design details.\n"
        )
        fm, chunks = parse_markdown(doc)
        enriched = enrich_chunks(Path("docs/setup.md"), fm, chunks)

        assert len(enriched) == 2

        # First chunk
        assert "[Document: docs/setup.md]" in enriched[0].metadata_prefix
        assert "[Status: draft]" in enriched[0].metadata_prefix
        assert "[Section: Summary]" in enriched[0].metadata_prefix
        assert enriched[0].enriched_content.startswith(enriched[0].metadata_prefix)
        assert "Overview text." in enriched[0].enriched_content

        # Second chunk
        assert "[Section: Summary > Design]" in enriched[1].metadata_prefix

    def test_no_frontmatter_defaults(self) -> None:
        doc = "# Title\n\nContent."
        fm, chunks = parse_markdown(doc)
        enriched = enrich_chunks(Path("README.md"), fm, chunks)

        assert len(enriched) == 1
        assert "[Status:" not in enriched[0].metadata_prefix

    def test_enriched_content_structure(self) -> None:
        doc = "# Heading\n\nBody text."
        fm, chunks = parse_markdown(doc)
        enriched = enrich_chunks(Path("doc.md"), fm, chunks)

        # enriched_content = prefix + "\n\n" + content
        prefix = enriched[0].metadata_prefix
        content = enriched[0].original.content
        assert enriched[0].enriched_content == prefix + "\n\n" + content
