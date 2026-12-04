# CutBear quality gate. `make gate` is the check every change must pass.
.PHONY: gate clippy test release

gate: clippy test

clippy:
	cargo clippy --offline --all-targets -- -D warnings

test:
	cargo test --offline

release:
	cargo build --offline --release
