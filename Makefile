.PHONY: fmt lint fix test build build-rust test-rust lint-rust

build: build-python build-rust ## Build all components

fmt: fmt-python fmt-rust ## Format all code

lint: lint-python lint-rust ## Lint all code

fix: fix-python fix-rust ## Fix linting issues in all code

test: test-python test-rust ## Run tests for all components

fmt-python: ## Format Python code using ruff
	uv run ruff format .

lint-python: ## Lint Python code using ruff
	uv run ruff check .

fix-python: ## Fix linting issues in Python code using ruff
	uv run ruff check --fix .

test-python: ## Run Python tests using pytest
	uv run pytest

build-python: ## Build Python package
	uv build

build-rust:
	@echo "Rust workspace not yet configured"

test-rust:
	@echo "Rust workspace not yet configured"

lint-rust:
	@echo "Rust workspace not yet configured"

fix-rust:
	@echo "Rust workspace not yet configured"

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-20s %s\n", $$1, $$2}'
