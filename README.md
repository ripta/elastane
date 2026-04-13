# elastane

A Hybrid RAG system built on [grafeo-memory](https://grafeo.dev). Elastane
provides a setup wizard and configuration layer for integrating grafeo-memory
as an MCP server in your coding agent.

## Quick start

```sh
uvx elastane init
```

The wizard walks through model selection, embedding configuration, and database
setup, then outputs the MCP JSON fragment for your agent.

See [docs/getting-started.md](docs/getting-started.md) for directory layout,
commands, and troubleshooting.
