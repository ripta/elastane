"""CLI entry point for elastane."""

from __future__ import annotations

import argparse
import os
import sys

from elastane.exceptions import ElastaneError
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
    return parser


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


def main() -> None:
    parser = build_parser()
    args = parser.parse_args()

    if args.command is None:
        parser.print_help()
        raise SystemExit(1)

    try:
        if args.command == "init":
            cmd_init(args)
    except KeyboardInterrupt:
        raise SystemExit(130) from None
    except ElastaneError as e:
        print(f"Error: {e}", file=sys.stderr)
        raise SystemExit(1) from None
