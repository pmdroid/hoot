.PHONY: bootstrap format format-check lint test check

bootstrap:
	cargo fmt --version
	cargo clippy --version
	cargo build --locked

format:
	cargo fmt --all

format-check:
	cargo fmt --all --check

lint:
	cargo clippy --locked --all-targets --all-features -- -D warnings

test:
	cargo test --locked --all-features

check: format-check lint test
