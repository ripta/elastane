"""Tests for document ingestion pipeline."""

from __future__ import annotations

import os
from pathlib import Path
from unittest.mock import MagicMock, patch

from elastane.config import DatabaseConfig, ElastaneConfig, EmbeddingConfig, LlmConfig
from elastane.ingest import (
    discover_documents,
    filter_changed,
    hash_file,
    ingest_documents,
    load_manifest,
    save_manifest,
    sort_by_date,
)


def _make_config(tmp_path: Path) -> ElastaneConfig:
    return ElastaneConfig(
        project_slug="test-project",
        llm=LlmConfig(model="openai:gpt-4o-mini"),
        embedding=EmbeddingConfig(provider="openai", model="text-embedding-3-small"),
        database=DatabaseConfig(base_dir=tmp_path),
        user_id="test-user",
    )


class TestManifest:
    def test_load_missing_file(self, tmp_path: Path) -> None:
        assert load_manifest(tmp_path / "missing.json") == {}

    def test_save_and_load(self, tmp_path: Path) -> None:
        path = tmp_path / "manifest.json"
        data = {"file.md": "abc123"}
        save_manifest(path, data)
        assert load_manifest(path) == data

    def test_save_creates_parent_dirs(self, tmp_path: Path) -> None:
        path = tmp_path / "sub" / "dir" / "manifest.json"
        save_manifest(path, {"a": "b"})
        assert load_manifest(path) == {"a": "b"}

    def test_load_corrupt_json(self, tmp_path: Path) -> None:
        path = tmp_path / "bad.json"
        path.write_text("not json")
        assert load_manifest(path) == {}


class TestHashFile:
    def test_deterministic(self, tmp_path: Path) -> None:
        f = tmp_path / "test.md"
        f.write_text("hello world")
        h1 = hash_file(f)
        h2 = hash_file(f)
        assert h1 == h2
        assert len(h1) == 64  # SHA-256 hex

    def test_different_content(self, tmp_path: Path) -> None:
        a = tmp_path / "a.md"
        b = tmp_path / "b.md"
        a.write_text("hello")
        b.write_text("world")
        assert hash_file(a) != hash_file(b)


class TestFilterChanged:
    def test_all_new(self, tmp_path: Path) -> None:
        f = tmp_path / "doc.md"
        f.write_text("content")
        result = filter_changed([f], {})
        assert result == [f]

    def test_unchanged_skipped(self, tmp_path: Path) -> None:
        f = tmp_path / "doc.md"
        f.write_text("content")
        manifest = {str(f): hash_file(f)}
        result = filter_changed([f], manifest)
        assert result == []

    def test_changed_included(self, tmp_path: Path) -> None:
        f = tmp_path / "doc.md"
        f.write_text("original")
        manifest = {str(f): hash_file(f)}
        f.write_text("modified")
        result = filter_changed([f], manifest)
        assert result == [f]


class TestDiscoverDocuments:
    def test_finds_markdown_recursively(self, tmp_path: Path) -> None:
        (tmp_path / "top.md").write_text("a")
        sub = tmp_path / "sub"
        sub.mkdir()
        (sub / "nested.md").write_text("b")
        (tmp_path / "readme.txt").write_text("c")

        result = discover_documents(tmp_path)
        names = [p.name for p in result]
        assert "top.md" in names
        assert "nested.md" in names
        assert "readme.txt" not in names

    def test_empty_directory(self, tmp_path: Path) -> None:
        assert discover_documents(tmp_path) == []


class TestSortByDate:
    def test_sorts_by_frontmatter_created(self, tmp_path: Path) -> None:
        early = tmp_path / "early.md"
        late = tmp_path / "late.md"
        early.write_text("---\nCreated: 2026-01-01\n---\n\nEarly doc.")
        late.write_text("---\nCreated: 2026-06-01\n---\n\nLate doc.")

        result = sort_by_date([late, early])
        assert result == [early, late]

    def test_falls_back_to_mtime(self, tmp_path: Path) -> None:
        a = tmp_path / "a.md"
        b = tmp_path / "b.md"
        a.write_text("# No date\n\nContent.")
        b.write_text("# Also no date\n\nContent.")
        # Set mtimes explicitly
        os.utime(a, (1000, 1000))
        os.utime(b, (2000, 2000))

        result = sort_by_date([b, a])
        assert result == [a, b]


class TestIngestDocuments:
    def _write_doc(self, path: Path, content: str) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)

    def test_full_pipeline(self, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(
            docs / "intro.md",
            "---\nStatus: draft\n---\n\n# Introduction\n\nHello world.\n",
        )

        config = _make_config(tmp_path)
        mm = MagicMock()
        mm.add.return_value = []

        result = ingest_documents(docs, config, memory_manager=mm, rate_limit=0)
        assert result.files_processed == 1
        assert result.chunks_ingested == 1
        assert result.files_skipped == 0
        assert result.errors == []
        mm.add.assert_called_once()
        call_text = mm.add.call_args[0][0]
        assert "[Document: intro.md]" in call_text
        assert "[Status: draft]" in call_text
        assert "Hello world." in call_text
        assert mm.add.call_args[1]["user_id"] == "test-user"

    def test_incremental_skips_unchanged(self, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(docs / "a.md", "# Title\n\nContent.")

        config = _make_config(tmp_path)
        mm = MagicMock()
        mm.add.return_value = []

        # First run processes the file
        r1 = ingest_documents(docs, config, memory_manager=mm, rate_limit=0)
        assert r1.files_processed == 1

        # Second run skips unchanged
        mm.reset_mock()
        r2 = ingest_documents(docs, config, memory_manager=mm, rate_limit=0)
        assert r2.files_processed == 0
        assert r2.files_skipped == 1
        mm.add.assert_not_called()

    def test_full_reprocesses_all(self, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(docs / "a.md", "# Title\n\nContent.")

        config = _make_config(tmp_path)
        mm = MagicMock()
        mm.add.return_value = []

        # First run
        ingest_documents(docs, config, memory_manager=mm, rate_limit=0)

        # Second run with full=True reprocesses
        mm.reset_mock()
        r2 = ingest_documents(docs, config, memory_manager=mm, full=True, rate_limit=0)
        assert r2.files_processed == 1
        mm.add.assert_called_once()

    def test_dry_run_skips_add(self, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(docs / "a.md", "# Title\n\nContent.")

        config = _make_config(tmp_path)
        mm = MagicMock()

        result = ingest_documents(docs, config, memory_manager=mm, dry_run=True, rate_limit=0)
        assert result.files_processed == 1
        assert result.chunks_ingested == 1
        mm.add.assert_not_called()

    def test_dry_run_does_not_save_manifest(self, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(docs / "a.md", "# Title\n\nContent.")

        config = _make_config(tmp_path)
        mm = MagicMock()

        ingest_documents(docs, config, memory_manager=mm, dry_run=True, rate_limit=0)
        manifest_file = tmp_path / f"{config.project_slug}.ingest-manifest.json"
        assert not manifest_file.exists()

    def test_error_continues_to_next_file(self, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(docs / "bad.md", "# Bad\n\nContent.")
        self._write_doc(docs / "good.md", "# Good\n\nContent.")

        config = _make_config(tmp_path)
        mm = MagicMock()
        mm.add.side_effect = [RuntimeError("LLM error"), []]

        result = ingest_documents(docs, config, memory_manager=mm, rate_limit=0)
        assert result.files_processed == 1
        assert len(result.errors) == 1
        assert "bad.md" in result.errors[0]

    def test_multiple_chunks(self, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(
            docs / "multi.md",
            "# First\n\nContent one.\n\n# Second\n\nContent two.\n",
        )

        config = _make_config(tmp_path)
        mm = MagicMock()
        mm.add.return_value = []

        result = ingest_documents(docs, config, memory_manager=mm, rate_limit=0)
        assert result.chunks_ingested == 2
        assert mm.add.call_count == 2

    def test_progress_callback(self, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(docs / "a.md", "# Title\n\nContent.")

        config = _make_config(tmp_path)
        mm = MagicMock()
        mm.add.return_value = []

        progress_calls: list[tuple] = []

        def on_progress(f: Path, idx: int, total: int, chunks: int) -> None:
            progress_calls.append((f, idx, total, chunks))

        ingest_documents(docs, config, memory_manager=mm, rate_limit=0, on_progress=on_progress)
        assert len(progress_calls) == 1
        assert progress_calls[0][2] == 1  # total
        assert progress_calls[0][3] == 1  # chunks

    @patch("elastane.ingest.time.sleep")
    def test_rate_limiting(self, mock_sleep: MagicMock, tmp_path: Path) -> None:
        docs = tmp_path / "docs"
        docs.mkdir()
        self._write_doc(
            docs / "multi.md",
            "# First\n\nContent one.\n\n# Second\n\nContent two.\n\n# Third\n\nContent three.\n",
        )

        config = _make_config(tmp_path)
        mm = MagicMock()
        mm.add.return_value = []

        ingest_documents(docs, config, memory_manager=mm, rate_limit=0.05)
        # Sleep between chunks, not after the last one: 3 chunks = 2 sleeps
        assert mock_sleep.call_count == 2
        mock_sleep.assert_called_with(0.05)
