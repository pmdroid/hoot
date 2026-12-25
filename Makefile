.PHONY: bootstrap ts-tools format format-check-ts format-check lint lint-ts test check test-db test-ui \
	require-database bun-version check-archives test-kvm test-sandbox-qualify \
	test-implementer-kvm

# TypeScript and JavaScript sources checked by Oxfmt and Oxlint. New plugins
# under plugins/ are covered without changes here. Ignore files and
# .oxfmtrc.json/.oxlintrc.json exclude dependencies, build output and reports.
TS_SOURCES := '{ui,packages/sdk,plugins}/**/*.{ts,tsx,mts,cts,js,mjs,cjs}'
# JSON files Oxfmt formats in addition to the sources above.
FORMAT_EXTRA := ui/package.json ui/tsconfig.json
OXFMT := node_modules/.bin/oxfmt
OXLINT := node_modules/.bin/oxlint
# The exact Bun version pinned in mise.toml. Bun minifies the plugin bundles,
# so the digests in src/registry/upgrades.json and the committed .hoot
# archives only match with this version. CI installs the same one.
BUN_VERSION := $(shell sed -n 's/^bun = "\(.*\)"$$/\1/p' mise.toml)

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

# Check mode never writes files. On failure, print each file's required
# change as a unified diff so the problem is visible in closeout and CI logs.
format-check-ts: ts-tools
	@$(OXFMT) --check $(TS_SOURCES) $(FORMAT_EXTRA) || { \
		for file in $$($(OXFMT) --list-different $(TS_SOURCES) $(FORMAT_EXTRA)); do \
			$(OXFMT) --stdin-filepath "$$file" < "$$file" | \
				diff -u --label "$$file" --label "$$file (oxfmt)" "$$file" -; \
		done; \
		echo "Oxfmt check failed for the files above. Run make format to fix them." >&2; exit 1; }

format-check: format-check-ts
	cargo fmt --all --check

lint-ts: ts-tools
	@$(OXLINT) --deny-warnings ui packages/sdk plugins || \
		(echo "Oxlint found problems above. Fix them, or run $(OXLINT) --fix ui packages/sdk plugins for safe fixes." >&2; exit 1)

lint: lint-ts
	npm --prefix ui run typecheck
	cargo clippy --locked --all-targets --all-features -- -D warnings

# A few tests outside the PostgreSQL suite also create test databases, so
# every Rust test run needs a server. Fail before compiling when none is named.
require-database:
	@test -n "$$DATABASE_URL" || \
		(echo "Set DATABASE_URL to a disposable PostgreSQL server, for example DATABASE_URL=postgresql://localhost/hoot_test. The tests create and drop their own databases there. Never use a production server." >&2; exit 1)

# Another Bun version still builds Hoot, but the bundle digest test fails.
# Say why before the test does. This only warns.
bun-version:
	@test "$$(bun --version)" = "$(BUN_VERSION)" || \
		echo "Warning: found Bun $$(bun --version), but mise.toml pins $(BUN_VERSION). The bundle digest test (embedded_upgrade_targets) and make check-archives fail with another version. Do not edit src/registry/upgrades.json to make them pass." >&2

test: require-database bun-version
	bun test packages/sdk plugins
	cargo test --locked --all-features

check: require-database format-check lint test

test-db: require-database
	cargo test --locked --all-features -- --ignored --skip pilot::evals::live_product_scenarios

# Rebuild every committed .hoot archive from its sources and fail when the
# bytes differ. Needs the pinned Bun and npm ci in packages/sdk.
check-archives:
	tests/archives.sh

# The KVM smoke test for disposable sandboxes (docs/sandbox.md). Needs a
# Linux x86-64 host with KVM and the guest from
# scripts/sandbox/build-smoke-guest.sh. Run it as the service account.
test-kvm:
	@test -n "$$HOOT_SANDBOX_GUEST" || \
		(echo "Set HOOT_SANDBOX_GUEST to the directory scripts/sandbox/build-smoke-guest.sh wrote." >&2; exit 1)
	HOOT_SANDBOX_SMOKE=1 cargo test --locked --all-features --lib sandbox::smoke -- --exact --nocapture sandbox::smoke::microvm_boots_offline_and_tears_down

# The scratch workflow on a real KVM host with the real guest image
# (docs/sandbox.md, Qualifying a host). Reads the same HOOT_SANDBOX_*
# variables as Hoot. Run it as the service account.
test-sandbox-qualify:
	@test -n "$$HOOT_SANDBOX_IMAGE" || \
		(echo "Set HOOT_SANDBOX_IMAGE, HOOT_SANDBOX_IMAGE_SHA256 and HOOT_SANDBOX_RUNTIME as for Hoot itself." >&2; exit 1)
	HOOT_SANDBOX_QUALIFY=1 cargo test --locked --all-features -p hoot --lib sandbox::qualify -- --nocapture --test-threads=1

# The background Implementer end to end on a real KVM host with the real
# guest image (docs/sandbox.md, Background Implementer): a chat turn starts a
# job, its VM runs a failing test, a direction and a fix, and a second job is
# stopped mid-command. Needs the same HOOT_SANDBOX_* variables as
# test-sandbox-qualify and a disposable PostgreSQL in DATABASE_URL. Run it as
# the service account.
test-implementer-kvm:
	@test -n "$$HOOT_SANDBOX_IMAGE" || \
		(echo "Set HOOT_SANDBOX_IMAGE, HOOT_SANDBOX_IMAGE_SHA256 and HOOT_SANDBOX_RUNTIME as for Hoot itself." >&2; exit 1)
	@test -n "$$DATABASE_URL" || \
		(echo "Set DATABASE_URL to a disposable PostgreSQL server, for example postgres://postgres@127.0.0.1:55432/postgres. The test creates and drops its own database there. Never use a production server." >&2; exit 1)
	HOOT_SANDBOX_QUALIFY=1 cargo test --locked --all-features -p hoot --lib pilot::implementer::kvm -- --ignored --nocapture --test-threads=1

test-ui:
	npm --prefix ui test

.PHONY: eval-agent
# Real free inference, explicitly opted in. The regular test suite stays offline.
eval-agent: require-database
	@test -n "$$HOOT_EVAL_OPENROUTER_KEY" || (echo "Set the dedicated HOOT_EVAL_OPENROUTER_KEY"; exit 1)
	@test -n "$$HOOT_EVAL_MODEL" || (echo "Set HOOT_EVAL_MODEL to an exact :free model"; exit 1)
	cargo test --locked --all-features --lib pilot::evals::live_product_scenarios -- --ignored --exact --nocapture

.PHONY: eval-agent-all
# Individual suites get independent disposable databases and reports. Continue
# after a failure so a broken feature does not hide regressions in other suites.
eval-agent-all: require-database
	@set -eu; \
		test -n "$$HOOT_EVAL_OPENROUTER_KEY"; \
		test -n "$$HOOT_EVAL_MODEL"; \
		mkdir -p "$${HOOT_EVAL_REPORT_DIR:-/tmp/hoot-agent-evals}"; \
		failed=0; \
		for suite in memory memory_tools conversation work artifacts approvals mcp repository handoff plugin recovery; do \
			HOOT_EVAL_SUITE="$$suite" HOOT_EVAL_REPORT="$${HOOT_EVAL_REPORT_DIR:-/tmp/hoot-agent-evals}/$$suite.json" $(MAKE) eval-agent || failed=1; \
			sleep 4; \
		done; exit $$failed
