"""Markdown parser and heading-based chunker for document ingestion."""

from __future__ import annotations

import re

from pydantic import BaseModel


class Frontmatter(BaseModel):
    """Parsed YAML-style frontmatter as a string-keyed dict."""

    raw: dict[str, str]


class Chunk(BaseModel):
    """A single content chunk from a Markdown document."""

    heading_hierarchy: list[str]
    heading_level: int
    content: str
    index: int


_FRONTMATTER_DELIM = re.compile(r"^---\s*$")
_HEADING_RE = re.compile(r"^(#{1,6})\s+(.+)$")
_FENCE_RE = re.compile(r"^(`{3,}|~{3,})")


def extract_frontmatter(text: str) -> tuple[Frontmatter, str]:
    """Extract YAML-style frontmatter from markdown text.

    Return the parsed frontmatter and the remaining content after the closing delimiter.
    """
    lines = text.split("\n")
    if not lines or not _FRONTMATTER_DELIM.match(lines[0]):
        return Frontmatter(raw={}), text

    raw: dict[str, str] = {}
    for i, line in enumerate(lines[1:], start=1):
        if _FRONTMATTER_DELIM.match(line):
            remainder = "\n".join(lines[i + 1 :])
            # Strip single leading blank line after frontmatter
            if remainder.startswith("\n"):
                remainder = remainder[1:]
            return Frontmatter(raw=raw), remainder
        if ":" in line:
            key, _, value = line.partition(":")
            key = key.strip()
            value = value.strip()
            if key:
                raw[key] = value

    # No closing delimiter found — treat entire text as content, no frontmatter
    return Frontmatter(raw={}), text


def _estimate_tokens(text: str) -> int:
    """Estimate token count using word count approximation."""
    return len(text.split())


def _build_heading_prefix(hierarchy: list[str], levels: list[int]) -> str:
    """Build a heading context string to prepend to sub-chunks."""
    parts = []
    for heading, level in zip(hierarchy, levels, strict=True):
        parts.append(f"{'#' * level} {heading}")
    return "\n\n".join(parts) + "\n\n" if parts else ""


def _split_oversized(
    content: str,
    heading_hierarchy: list[str],
    heading_levels: list[int],
    max_tokens: int,
) -> list[str]:
    """Split content that exceeds max_tokens at paragraph boundaries.

    Prepend heading context to each sub-chunk.
    """
    if _estimate_tokens(content) <= max_tokens:
        return [content]

    paragraphs = re.split(r"\n\n+", content)
    if len(paragraphs) <= 1:
        # No paragraph boundaries to split on — return as-is
        return [content]

    heading_prefix = _build_heading_prefix(heading_hierarchy, heading_levels)
    prefix_tokens = _estimate_tokens(heading_prefix)

    chunks: list[str] = []
    current_paragraphs: list[str] = []
    current_tokens = 0

    for para in paragraphs:
        para_tokens = _estimate_tokens(para)
        # Check if adding this paragraph would exceed the limit
        # (account for heading prefix tokens on subsequent chunks)
        effective_limit = max_tokens if not chunks else max_tokens - prefix_tokens
        if current_paragraphs and current_tokens + para_tokens > effective_limit:
            chunks.append("\n\n".join(current_paragraphs))
            current_paragraphs = [para]
            current_tokens = para_tokens
        else:
            current_paragraphs.append(para)
            current_tokens += para_tokens

    if current_paragraphs:
        chunks.append("\n\n".join(current_paragraphs))

    # Prepend heading context to all sub-chunks after the first
    for i in range(1, len(chunks)):
        chunks[i] = heading_prefix + chunks[i]

    return chunks


def chunk_markdown(text: str, *, max_tokens: int = 800) -> list[Chunk]:
    """Split markdown text into heading-based chunks.

    Code-fenced regions are treated as content; ``#`` inside fences is not a heading.
    Chunks exceeding *max_tokens* words are further split at paragraph boundaries.
    """
    lines = text.split("\n")
    in_fence = False
    fence_pattern: str | None = None

    # Accumulated state
    heading_stack: list[tuple[str, int]] = []  # (heading_text, level)
    current_lines: list[str] = []
    chunks: list[Chunk] = []

    def _emit() -> None:
        """Emit the current accumulated content as one or more chunks."""
        content = "\n".join(current_lines).strip()
        if not content:
            return

        hierarchy = [h for h, _ in heading_stack]
        levels = [lv for _, lv in heading_stack]
        level = heading_stack[-1][1] if heading_stack else 0

        sub_contents = _split_oversized(content, hierarchy, levels, max_tokens)
        for sub in sub_contents:
            chunks.append(
                Chunk(
                    heading_hierarchy=list(hierarchy),
                    heading_level=level,
                    content=sub,
                    index=len(chunks),
                )
            )

    for line in lines:
        # Track fenced code blocks
        fence_match = _FENCE_RE.match(line)
        if fence_match:
            marker = fence_match.group(1)
            if not in_fence:
                in_fence = True
                fence_pattern = marker[0]
                current_lines.append(line)
                continue
            elif line.startswith(fence_pattern) and line.strip().rstrip(fence_pattern[0]) == "":
                in_fence = False
                fence_pattern = None
                current_lines.append(line)
                continue

        if in_fence:
            current_lines.append(line)
            continue

        # Check for heading
        heading_match = _HEADING_RE.match(line)
        if heading_match:
            # Emit previous chunk
            _emit()
            current_lines = []

            level = len(heading_match.group(1))
            heading_text = heading_match.group(2).strip()

            # Update heading stack: pop headings at same or lower level
            while heading_stack and heading_stack[-1][1] >= level:
                heading_stack.pop()
            heading_stack.append((heading_text, level))
        else:
            current_lines.append(line)

    # Emit final chunk
    _emit()
    return chunks


def parse_markdown(text: str, *, max_tokens: int = 800) -> tuple[Frontmatter, list[Chunk]]:
    """Parse markdown text into frontmatter and heading-based chunks."""
    frontmatter, body = extract_frontmatter(text)
    chunks = chunk_markdown(body, max_tokens=max_tokens)
    return frontmatter, chunks
