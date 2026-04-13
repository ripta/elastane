"""CLI entry point for elastane."""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

from elastane.exceptions import ElastaneError, IngestionError
from elastane.init import run_init, write_init_result


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="elastane", description="Elastane setup tool")
    sub = parser.add_subparsers(dest="command")

    init_parser = sub.add_parser("init", help="Initialize elastane for this project")
    init_parser.add_argument(
        "--agent",
        choices=["claude-code", "cursor"],
        default=None,
        help="Target coding agent (auto-detected if omitted)",
    )
    init_parser.add_argument(
        "--non-interactive",
        action="store_true",
        help="Fail instead of prompting for input",
    )

    ingest_parser = sub.add_parser(
        "ingest-docs", help="Ingest Markdown documents into grafeo-memory"
    )
    ingest_parser.add_argument("directory", help="Directory to scan for Markdown files")
    ingest_parser.add_argument(
        "--full",
        action="store_true",
        help="Reprocess all files, ignoring the ingestion manifest",
    )
    ingest_parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Process files but skip memory storage",
    )

    return parser


def _build_memory_manager(config: object) -> object:
    """Construct a grafeo-memory MemoryManager from the resolved config."""
    from elastane.config import ElastaneConfig

    assert isinstance(config, ElastaneConfig)

    from grafeo_memory import MemoryConfig, MemoryManager, OpenAIEmbedder

    provider = config.embedding.provider
    if provider == "openai":
        import openai

        embedder = OpenAIEmbedder(openai.OpenAI(), model=config.embedding.model)
    elif provider == "mistral":
        from grafeo_memory import MistralEmbedder

        try:
            from mistralai import Mistral

            embedder = MistralEmbedder(Mistral(), model=config.embedding.model)
        except ImportError as e:
            raise IngestionError(
                f"Mistral provider requires the mistralai package: {e}"
            ) from e
    else:
        raise IngestionError(
            f"Unsupported embedding provider {provider!r}. Supported: openai, mistral"
        )

    memory_config = MemoryConfig(db_path=str(config.db_path), user_id=config.user_id)
    return MemoryManager(model=config.llm.model, config=memory_config, embedder=embedder)


def cmd_init(args: argparse.Namespace) -> None:
    result = run_init(
        agent_override=args.agent,
        non_interactive=args.non_interactive,
        environ=dict(os.environ),
    )
    write_init_result(result)

    print(f"\nWrote {result.project_toml_path}")
    if result.user_toml_path:
        print(f"Wrote {result.user_toml_path}")

    print(f"\nAdd this to your {result.agent.value} MCP config:\n")
    print(result.mcp_json)

    for w in result.warnings:
        print(f"\nWarning: {w}", file=sys.stderr)


def cmd_ingest_docs(args: argparse.Namespace) -> None:
    from elastane.config import load_config
    from elastane.ingest import IngestResult, ingest_documents

    directory = Path(args.directory).resolve()
    if not directory.is_dir():
        raise IngestionError(f"Not a directory: {directory}")

    config = load_config()
    memory_manager = _build_memory_manager(config)

    def on_progress(path: Path, idx: int, total: int, chunks: int) -> None:
        print(f"[{idx + 1}/{total}] {path} ({chunks} chunks)")

    result: IngestResult = ingest_documents(
        directory,
        config,
        memory_manager=memory_manager,
        full=args.full,
        dry_run=args.dry_run,
        on_progress=on_progress,
    )

    print(
        f"\nDone: {result.files_processed} files, "
        f"{result.chunks_ingested} chunks, "
        f"{result.files_skipped} skipped"
    )
    if result.errors:
        print(f"{len(result.errors)} error(s):", file=sys.stderr)
        for err in result.errors:
            print(f"  {err}", file=sys.stderr)


def main() -> None:
    parser = build_parser()
    args = parser.parse_args()

    if args.command is None:
        parser.print_help()
        raise SystemExit(1)

    try:
        if args.command == "init":
            cmd_init(args)
        elif args.command == "ingest-docs":
            cmd_ingest_docs(args)
    except KeyboardInterrupt:
        raise SystemExit(130) from None
    except ElastaneError as e:
        print(f"Error: {e}", file=sys.stderr)
        raise SystemExit(1) from None
