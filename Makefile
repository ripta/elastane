.PHONY: build build-python build-rust bench-rust fmt fmt-python fmt-rust lint lint-python lint-rust fix fix-python fix-rust test test-python test-rust help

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

build-rust: ## Build Rust workspace
	cargo build --workspace

fmt-rust: ## Format Rust code using rustfmt
	cargo fmt --all

test-rust: ## Run Rust tests
	cargo test --workspace

lint-rust: ## Lint Rust code using clippy
	cargo clippy --workspace -- -D warnings

bench-rust: ## Run Rust benchmarks
	cargo bench --workspace

fix-rust: ## Fix Rust clippy warnings
	cargo clippy --workspace --fix --allow-dirty -- -D warnings

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-20s %s\n", $$1, $$2}'
