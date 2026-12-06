# CutBear quality gate. `make gate` is the check every change must pass.
.PHONY: gate clippy test release install-local

gate: clippy test

clippy:
	cargo clippy --offline --all-targets -- -D warnings

test:
	cargo test --offline

release:
	cargo build --offline --release

# Install this checkout as the per-user CutBear app, then run it from the menu
# or `~/.local/bin/cutbear`. `scripts/install-local.sh --watch` keeps the
# installed copy in step with every new build while testing.
install-local:
	scripts/install-local.sh
