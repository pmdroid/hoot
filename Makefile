.PHONY: bootstrap ts-tools format format-check lint lint-ts test check test-db test-ui

# TypeScript and JavaScript sources checked by Oxfmt and Oxlint. New plugins
# under plugins/ are covered without changes here. Ignore files and
# .oxfmtrc.json/.oxlintrc.json exclude dependencies, build output and reports.
TS_SOURCES := '{ui,packages/sdk,plugins}/**/*.{ts,tsx,mts,cts,js,mjs,cjs}'
# Files Prettier formatted before Oxfmt replaced it.
FORMAT_EXTRA := ui/package.json ui/tsconfig.json
OXFMT := node_modules/.bin/oxfmt
OXLINT := node_modules/.bin/oxlint

bootstrap:
	bun --version
	npm ci --ignore-scripts --no-audit --no-fund
	npm --prefix ui ci --ignore-scripts --no-audit --no-fund
	npm --prefix packages/sdk ci --ignore-scripts --no-audit --no-fund
	cargo fmt --version
	cargo clippy --version
	cargo build --locked

ts-tools:
	@test -x $(OXFMT) -a -x $(OXLINT) || \
		(echo "Oxfmt and Oxlint are missing. Run make bootstrap or npm ci in the repository root." >&2; exit 1)

format: ts-tools
	$(OXFMT) --write $(TS_SOURCES) $(FORMAT_EXTRA)
	cargo fmt --all

format-check: ts-tools
	@$(OXFMT) --check $(TS_SOURCES) $(FORMAT_EXTRA) || \
		(echo "Formatting check failed for the files above. Run make format to fix them." >&2; exit 1)
	cargo fmt --all --check

lint-ts: ts-tools
	@$(OXLINT) --deny-warnings ui packages/sdk plugins || \
		(echo "Oxlint found problems above. Fix them, or run $(OXLINT) --fix ui packages/sdk plugins for safe fixes." >&2; exit 1)

lint: lint-ts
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
