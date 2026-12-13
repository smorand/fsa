.PHONY: test-mobile clean-stale sync build release install uninstall test test-e2e-full lint lint-fix format format-check typecheck security check run run-dev clean help

## sync: Fetch dependencies and build the workspace
sync:
	cargo fetch
	cargo build --workspace

## build: Release build of the whole workspace (delegates to build.sh, unmodified)
build:
	./build.sh

## release: Alias for build
release: build

## install: Build the release binary and copy it to BINDIR (default ~/.local/bin); idempotent
# SKIP_BUILD=1 and FSA_BIN=<path> let a test install an existing binary (SPEC-0119 DEC-008).
BINDIR ?= $(HOME)/.local/bin
FSA_BIN ?= target/release/fsa
FSA_FEATURES ?= all-backends
install:
	@if [ -z "$(SKIP_BUILD)" ]; then cargo build --release -p fsa $(if $(FSA_FEATURES),--features $(FSA_FEATURES)) || exit 1; fi; \
	mkdir -p "$(BINDIR)" || exit 1; \
	new="$(BINDIR)/fsa.new"; \
	if install -m 0755 "$(FSA_BIN)" "$$new" && mv -f "$$new" "$(BINDIR)/fsa"; then :; \
	else rm -f "$$new"; echo "error: cannot install $(FSA_BIN) to $(BINDIR)/fsa" >&2; exit 1; fi; \
	if [ "$$(uname -s)" = Darwin ]; then codesign --force -s - "$(BINDIR)/fsa" || echo "warning: codesign failed for $(BINDIR)/fsa" >&2; fi; \
	echo "installed $(BINDIR)/fsa"

## uninstall: Remove BINDIR/fsa only, never the data folder or the key file
uninstall:
	@if [ -d "$(BINDIR)/fsa" ]; then echo "error: $(BINDIR)/fsa is a folder, not the installed program" >&2; exit 1; \
	elif [ -e "$(BINDIR)/fsa" ] || [ -L "$(BINDIR)/fsa" ]; then rm -f "$(BINDIR)/fsa" && echo "removed $(BINDIR)/fsa"; \
	else echo "nothing to remove: $(BINDIR)/fsa"; fi

## test: Full test suite (delegates to test.sh, unmodified)
test:
	./test.sh

## test-e2e-full: Full-stack e2e (clone/write/push/pull) against a REAL PostgreSQL + MinIO
# Mandatory infra, never skipped: set MCPFS_TEST_PG_DSN and FSA_MINIO_SECRET_KEY first.
# See crates/core/tests/full_stack_e2e.rs's module docs for the full env var list.
test-e2e-full:
	cargo test -p fsa-core --all-features --test full_stack_e2e -- --ignored --nocapture

## test-mobile: No horizontal scroll at 360, 390 and 768 px on every screen (SPEC-0134, opt in, needs Chrome)
# Builds the debug binary (it embeds the css and js), starts a throwaway server in a temp
# directory, measures each screen in headless Chrome, exits 1 on any overflow. Prints
# "skipped: Chrome not found" and exits 0 when Chrome is missing. Not part of `make check`.
test-mobile:
	cargo build -p fsa
	python3 scripts/mobile_check.py

## lint: Clippy, deny warnings
lint:
	cargo clippy --all-targets --all-features -- -D warnings

## lint-fix: Apply clippy's automatic fixes
lint-fix:
	cargo clippy --fix --allow-dirty --allow-staged --all-targets --all-features

## format: Format the workspace with rustfmt
format:
	cargo fmt --all

## format-check: Check formatting without modifying files
format-check:
	cargo fmt --all -- --check

## typecheck: Fast compile check, no codegen
typecheck:
	cargo check --workspace --all-targets

## security: Dependency advisory and license gate
security:
	cargo audit
	cargo deny check

## check: Full quality gate (format-check, lint, typecheck, security, test)
check: clean-stale format-check lint typecheck security test

## run: Build and start fsa from source (ARGS='serve --port 5003'); sources .env when present
run:
	@set -a; if [ -f .env ]; then . ./.env; fi; set +a; \
	cargo run -p fsa -- $(ARGS)

## run-dev: Alias for run
run-dev: run

## clean: Remove build artifacts
clean:
	cargo clean

## clean-stale: Drop build artifacts unused for STALE_DAYS days (default 2), keeps the warm cache
# Every feature set and branch switch leaves its own hashed artifacts in target/;
# without a sweep they reached 186 GB and filled the disk (BL-0129). Needs
# `cargo install cargo-sweep`; skipped with a notice when it is missing.
STALE_DAYS ?= 2
clean-stale:
	@if cargo sweep --version >/dev/null 2>&1; then cargo sweep --time $(STALE_DAYS); \
	else echo "cargo-sweep not installed: cargo install cargo-sweep (target/ is not pruned)"; fi

## help: Show this help message
help:
	@grep -E '^## [a-zA-Z_-]+:' $(MAKEFILE_LIST) | sed 's/^## /  /'

# ── VPS deployment (nginx, Let's Encrypt and the data folder are handled by vps-deploy) ──
VPS_HOST ?= root@31.97.54.67
VPS_MANAGEMENT_DIR ?= /app/vps-management
VPS_APP_NAME ?= fsa
VPS_ENDPOINT ?= fsa.scm-platform.org:5002
VPS_GIT_ORG ?= smorand
VPS_GIT_REPO ?= fsa

## deploy-vps: Tag and push, then deploy that tag on the VPS (needs TAG=vX.Y.Z)
deploy-vps:
	@if [ -z "$(TAG)" ]; then echo "usage: make deploy-vps TAG=vX.Y.Z"; exit 1; fi
	@git rev-parse "$(TAG)" >/dev/null 2>&1 || { git tag -a "$(TAG)" -m "$(TAG)" && git push origin "$(TAG)"; }
	@git push origin main "$(TAG)" 2>/dev/null || true
	ssh -o ServerAliveInterval=30 -o ServerAliveCountMax=40 $(VPS_HOST) "mkdir -p /app/data/$(VPS_APP_NAME) && chown 10001:10001 /app/data/$(VPS_APP_NAME) && \
		{ [ -f /app/data/$(VPS_APP_NAME)/.env ] || printf 'FSA_KEY_FILE=/data/key\n' > /app/data/$(VPS_APP_NAME)/.env; } && \
		cd $(VPS_MANAGEMENT_DIR) && \
		./scripts/vps-undeploy.sh $(VPS_APP_NAME) 2>/dev/null; \
		APP_VERSION=$(TAG) ./scripts/vps-deploy.sh $(VPS_GIT_ORG)/$(VPS_GIT_REPO)@$(TAG) prod $(VPS_ENDPOINT) ./environments-none && \
		cd /app/services/$(VPS_APP_NAME) && \
		APP_VERSION=$(TAG) docker compose -f docker-compose.prod.yml up -d --build"

## undeploy-vps: Remove the service from the VPS, keeps /app/data/fsa
undeploy-vps:
	ssh $(VPS_HOST) "cd $(VPS_MANAGEMENT_DIR) && ./scripts/vps-undeploy.sh $(VPS_APP_NAME)"
