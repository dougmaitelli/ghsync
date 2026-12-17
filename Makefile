.DEFAULT_GOAL := check
.PHONY: fmt fmt-check lint typecheck test build check install hooks

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

lint:
	cargo clippy --locked --all-targets -- -D warnings

typecheck:
	cargo check --locked --all-targets

test:
	cargo test --locked --all-targets

build:
	cargo build --release --locked --bin ghsync

check: fmt-check lint test

install:
	cargo install --path . --locked

hooks:
	@bash -o pipefail -c 'curl -fsSL https://raw.githubusercontent.com/dougmaitelli/gh-actions/latest/install-hooks.sh | sh -s -- "make fmt-check lint"'
