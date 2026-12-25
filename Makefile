.PHONY: build check lint fmt test migrate statechart doctor web-check desktop-setup desktop-check desktop-dev desktop-build

CARGO := $(shell command -v cargo 2>/dev/null || echo "$$HOME/.cargo/bin/cargo")

build:
	$(CARGO) build --workspace

lint:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --workspace --all-targets -- -D warnings

fmt:
	$(CARGO) fmt --all

test:
	$(CARGO) test --workspace

migrate:
	$(CARGO) run --bin ratm -- migrate upgrade

statechart:
	$(CARGO) run --bin ratm -- statechart --write docs/STATECHART.md

doctor:
	$(CARGO) run --bin ratm -- doctor --e2e --json

web-check:
	cd web && npm run build

desktop-setup:
	cd web && npm install
	cd desktop && npm install

desktop-check:
	$(CARGO) fmt --manifest-path desktop/src-tauri/Cargo.toml -- --check
	$(CARGO) clippy --manifest-path desktop/src-tauri/Cargo.toml --all-targets -- -D warnings

desktop-dev:
	cd desktop && npm run dev

desktop-build:
	cd desktop && npm run build

check: lint test web-check
