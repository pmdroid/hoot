.PHONY: bootstrap format format-check lint test check test-db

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

test-db:
	@test -n "$$DATABASE_URL" || (echo "Set DATABASE_URL to a disposable PostgreSQL server" >&2; exit 1)
	cargo test --locked --all-features -- --ignored
