.PHONY: bootstrap format format-check lint test check test-db test-ui

bootstrap:
	bun --version
	npm --prefix ui ci --ignore-scripts --no-audit --no-fund
	npm --prefix packages/sdk ci --ignore-scripts --no-audit --no-fund
	cargo fmt --version
	cargo clippy --version
	cargo build --locked

format:
	npm --prefix ui run format
	cargo fmt --all

format-check:
	npm --prefix ui run format-check
	cargo fmt --all --check

lint:
	npm --prefix ui run typecheck
	cargo clippy --locked --all-targets --all-features -- -D warnings

test:
	bun test packages/sdk plugins
	cargo test --locked --all-features

check: format-check lint test

test-db:
	@test -n "$$DATABASE_URL" || (echo "Set DATABASE_URL to a disposable PostgreSQL server" >&2; exit 1)
	cargo test --locked --all-features -- --ignored

test-ui:
	npm --prefix ui test
