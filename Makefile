.PHONY: build fmt lint zero-llm-check test selftest check

CARGO := $(shell command -v cargo 2>/dev/null || echo "$$HOME/.cargo/bin/cargo")

build:
	$(CARGO) build --workspace

fmt:
	$(CARGO) fmt --all

zero-llm-check:
	@if grep -rnE --include='*.rs' --exclude='architecture_invariants.rs' \
		'api\.openai\.com|api\.anthropic\.com|generativelanguage\.googleapis\.com|/v1/chat/completions|/v1/messages|reqwest::' \
		crates/; then \
		echo "ERROR: Forbidden LLM/network reference found in crates/"; \
		exit 1; \
	fi

lint: zero-llm-check
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --workspace --all-targets -- -D warnings

test:
	$(CARGO) test --workspace

selftest:
	@out=$$($(CARGO) run --quiet --bin citeguard -- selftest --json); \
	echo "$$out"; \
	echo "$$out" | grep -q '"verdict": "VERIFIED"'

check: lint test selftest
