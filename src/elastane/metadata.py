"""Metadata enrichment and document type detection for ingestion."""

from __future__ import annotations

from pathlib import Path

from pydantic import BaseModel

from elastane.markdown import Chunk, Frontmatter


def _frontmatter_get(frontmatter: Frontmatter, key: str) -> str | None:
    """Case-insensitive lookup in frontmatter raw dict."""
    for k, v in frontmatter.raw.items():
        if k.lower() == key.lower():
            return v
    return None


def _format_section(hierarchy: list[str]) -> str:
    """Format a heading hierarchy as a ``>``-separated section string."""
    return " > ".join(hierarchy)


def build_metadata_prefix(
    path: Path,
    frontmatter: Frontmatter,
    chunk: Chunk,
) -> str:
    """Build the structured metadata prefix for a chunk.

    The prefix includes document path, optional status, and optional section.
    """
    lines = [
        f"[Document: {path}]",
    ]

    status = _frontmatter_get(frontmatter, "status")
    if status:
        lines.append(f"[Status: {status}]")

    if chunk.heading_hierarchy:
        lines.append(f"[Section: {_format_section(chunk.heading_hierarchy)}]")

    return "\n".join(lines)


class EnrichedChunk(BaseModel):
    """A chunk with metadata prefix applied."""

    original: Chunk
    metadata_prefix: str
    enriched_content: str


def enrich_chunks(
    path: Path,
    frontmatter: Frontmatter,
    chunks: list[Chunk],
) -> list[EnrichedChunk]:
    """Enrich parsed chunks with metadata prefixes."""
    result: list[EnrichedChunk] = []
    for chunk in chunks:
        prefix = build_metadata_prefix(path, frontmatter, chunk)
        result.append(
            EnrichedChunk(
                original=chunk,
                metadata_prefix=prefix,
                enriched_content=prefix + "\n\n" + chunk.content,
            )
        )
    return result
