.PHONY: check
check:
	nix fmt -- --ci
	$(MAKE) check-server-features
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
	cargo test -p rusuna-server --no-default-features --features axum,soap --test countryinfo --test pokeapi --test rest_only
	cargo clippy --workspace --all-targets --features rusuna-http-tests/events -- -D warnings
	cargo clippy --all-targets --manifest-path bench/Cargo.toml -- -D warnings
	leanfran --lang rust sync
	lake -d .leanfran/rust/workspace build LeanRustEmbed --wfail
	leankeel --output text source check-source --config leankeel.toml --paths .leanfran/rust/workspace/LeanRustGen/Embed
	test -d .leanfran/rust/workspace/LeanRustGen/Embed && ! grep -rnE '(^|[[:space:]])partial[[:space:]]+def([[:space:]]|$$)' .leanfran/rust/workspace/LeanRustGen/Embed
	git diff --exit-code -- .leanfran leanfran.manifest.json
	test -z "$$(git ls-files --others --exclude-standard -- .leanfran leanfran.manifest.json)"
	tools/with-postgres.sh tests/fixtures/schema.sql tests/fixtures/seed.sql -- cargo test --workspace --features rusuna-http-tests/events

.PHONY: check-server-features
check-server-features:
	for features in "" graphql rest soap axum axum,rest postgres events graphql,events postgres,graphql,axum,events postgres,axum,events,soap; do \
	  cargo check -p rusuna-server --no-default-features --features "$$features" || exit $$?; \
	done

.PHONY: audit
audit:
	leanfran --lang rust sync
	lake -d audit build --wfail

.PHONY: deny
deny:
	cargo deny check
	cargo deny --manifest-path bench/Cargo.toml check

.PHONY: bench-compile
bench-compile:
	cargo run --release --manifest-path bench/Cargo.toml --bin compile

.PHONY: bench
bench:
	tools/with-postgres.sh tests/fixtures/schema.sql bench/seed.sql -- cargo run --release --manifest-path bench/Cargo.toml --bin rusuna-bench

.PHONY: survey
survey:
	leanfran --lang rust sync
	lake -d audit build Survey

.PHONY: format
format:
	nix fmt
