.PHONY: help check public

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | \
		awk 'BEGIN {FS = ":.*?## "}; {printf "  %-12s %s\n", $$1, $$2}'

check: ## fmt, clippy, test, deny, semver, public surfaces, trigger lock
	cargo fmt --check
	RUSTFLAGS="-D warnings" cargo clippy --locked --workspace --all-targets -- -D warnings
	RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --workspace
	RUSTFLAGS="-D warnings" cargo test --locked --workspace
	RUSTFLAGS="-D warnings" cargo test --locked -p wiremux --no-default-features --test request_maps --test stream_maps --test response_maps --test stream_grammar
	RUSTFLAGS="-D warnings" cargo clippy --locked -p wiremux --all-targets --no-default-features --features client -- -D warnings
	RUSTFLAGS="-D warnings" cargo test --locked -p wiremux --no-default-features --features client --lib --test client --test consume_notes --test response_maps
	RUSTFLAGS="-D warnings" cargo check --locked -p wiremux --no-default-features --features cli
	RUSTFLAGS="-D warnings" cargo check --locked -p wiremux --no-default-features --features proxy
	bash scripts/assert-maps-only-deps.sh
	bash scripts/check-cargo-package.sh
	cargo deny check
	python3 scripts/test_workflow_triggers.py
	python3 scripts/test_semver_baseline.py
	bash scripts/check-semver.sh
	python3 scripts/test_semver_lints.py
	python3 scripts/check_model_matrix_literals.py
	python3 scripts/test_package_release_binary.py
	python3 scripts/test_render_release_extras.py
	python3 scripts/test_upload_release_binaries.py
	actionlint
	zizmor --min-severity=high .github/workflows .github/actions
	bash scripts/assert-public.sh

public: ## Check launch surfaces in the tree
	bash scripts/assert-public.sh
