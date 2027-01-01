# Ferrum Bastion developer entry points. Every target runs locally and in CI.
# Tools that are not installed are skipped with a notice; set STRICT=1 (CI does) to fail instead.
# Activate a virtualenv with scripts/ci/requirements.txt for the Python-based tools.

SHELL := /usr/bin/env bash
# GNU Make 3.81 (macOS) ignores .SHELLFLAGS: a loop needs its own `|| exit $$?`.
.SHELLFLAGS := -euo pipefail -c
.DEFAULT_GOAL := help

PYTHON ?= python3
CARGO ?= cargo
STRICT ?= 0
CLI_MANIFEST := Cargo.toml

SHELL_SCRIPTS := $(shell git ls-files '*.sh' 2>/dev/null | grep -vE '^(kubernetes/helm/vendor|\.agents|\.claude)/')
TF_ROOTS := $(sort $(dir $(shell git ls-files 'terraform/**/*.tf' 2>/dev/null)))
# Tools that `make check` skips when they are missing.
CHECK_TOOLS := cargo-deny yamllint shellcheck actionlint helm kubectl kubeconform ansible-lint gitleaks checkov tofu trivy cfn-lint
BASTION_CHARTS := $(sort $(wildcard kubernetes/helm/charts/*))

# $(call have,tool): true when installed; otherwise "skip" (false), or exit 6 under STRICT=1.
have = { command -v $(1) >/dev/null 2>&1 || { if [ "$(STRICT)" = "1" ]; then echo "error: $(1) is required" >&2; exit 6; fi; echo "skip: $(1) not installed"; false; }; }

.PHONY: help
help: ## List targets
	@grep -hE '^[a-zA-Z0-9_-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-16s %s\n", $$1, $$2}'

.PHONY: check
check: catalog test-unit cli-test test-release lint security test-terraform ## Every check of CI that needs no containers, with the tools installed here
	@echo; echo "make check: everything that ran has passed."
	@for tool in $(CHECK_TOOLS); do command -v "$$tool" >/dev/null 2>&1 || echo "  SKIPPED: $$tool is not installed; CI runs what needs it (STRICT=1 makes this an error)"; done
	@echo "  Not part of make check, but of CI: test-ansible, e2e-compose, e2e-kind, e2e-cli-compose, e2e-cli-kind and"
	@echo "  e2e-cli-kind-example (Docker), test-ansible-containers (only on a disposable GitHub-hosted runner), and"
	@echo "  zizmor over the workflows. In neither: test-foundry-oidc,"
	@echo "  tests/integration/{alloy,anvil,migration}, gitops/gitforgeops/tests and catalog-online (network)."

.PHONY: catalog
catalog: ## Verify catalog, profiles, examples, vendored charts, generated docs and suite pins
	$(PYTHON) scripts/verify-catalog.py
	$(PYTHON) scripts/gen-docs.py --check
	$(PYTHON) scripts/suite-release.py sync --check
	@if [ -x scripts/verify-vendored-charts.sh ]; then scripts/verify-vendored-charts.sh; fi

.PHONY: docs
docs: ## Regenerate docs/profiles.md, docs/stack-file.md and docs/matrices/ from catalog/, profiles/ and the stack schema
	$(PYTHON) scripts/gen-docs.py

.PHONY: catalog-online
catalog-online: ## Re-resolve every catalog digest and checksum from registries and GitHub (network)
	$(PYTHON) scripts/verify-catalog.py --online

.PHONY: suite-status
suite-status: ## Compare the current suite with the newest published upstream releases (network)
	$(PYTHON) scripts/suite-release.py status

.PHONY: suite-sync
suite-sync: ## Move every pin outside catalog/ to the current suite (scripts/pin-sites.yaml)
	$(PYTHON) scripts/suite-release.py sync

.PHONY: cli-build
cli-build: ## Build the ferrum-bastion CLI (release profile)
	$(CARGO) build --locked --release --manifest-path $(CLI_MANIFEST)

.PHONY: cli-test
cli-test: ## cargo fmt, clippy (deny warnings), test and deny for cli/
	@if [ ! -f $(CLI_MANIFEST) ]; then echo "skip: $(CLI_MANIFEST) not present"; exit 0; fi
	$(CARGO) fmt --manifest-path $(CLI_MANIFEST) --all -- --check
	$(CARGO) clippy --locked --manifest-path $(CLI_MANIFEST) --all-targets -- -D warnings
	$(CARGO) test --locked --manifest-path $(CLI_MANIFEST)
	@if $(call have,cargo-deny); then $(CARGO) deny --manifest-path $(CLI_MANIFEST) check; fi

.PHONY: lint
lint: lint-yaml lint-shell lint-actions lint-helm lint-kubernetes lint-ansible lint-terraform ## All linters

.PHONY: lint-yaml
lint-yaml:
	@if $(call have,yamllint); then yamllint -s -c .yamllint.yaml .; fi

.PHONY: lint-shell
lint-shell:
	@if $(call have,shellcheck) && [ -n "$(SHELL_SCRIPTS)" ]; then shellcheck -x $(SHELL_SCRIPTS); fi

.PHONY: lint-actions
lint-actions: ## actionlint over .github/workflows and the reusable pipeline template (when installed)
	@if $(call have,actionlint); then actionlint .github/workflows/*.yml pipelines/github-actions/bastion-reusable.yml; fi

.PHONY: lint-helm
lint-helm:
	@if $(call have,helm); then \
	  for chart in $(BASTION_CHARTS); do helm lint --strict "$$chart" || exit $$?; done; \
	  for chart in kubernetes/helm/vendor/*/; do helm lint "$$chart" || exit $$?; done; \
	fi

.PHONY: lint-kubernetes
lint-kubernetes: ## helm template every values profile + kustomize + manifests through kubeconform -strict
	@if $(call have,helm) && $(call have,kubectl) && $(call have,kubeconform); then tests/e2e/kubernetes/static.sh; fi

.PHONY: lint-ansible
lint-ansible:
	@if [ -d ansible ] && $(call have,ansible-lint); then cd ansible && ansible-lint --offline --strict; fi

.PHONY: lint-terraform
lint-terraform:
	@if [ -d terraform ] && $(call have,tofu); then \
	  tofu fmt -check -recursive terraform || exit $$?; \
	  for root in $(TF_ROOTS); do \
	    echo "tofu validate $$root"; \
	    ( cd "$$root" && tofu init -backend=false -input=false -no-color >/dev/null && tofu validate -no-color ) || exit $$?; \
	  done; \
	fi

.PHONY: security
security: ## Secret scanning (every file that can be committed) and IaC policy scanning
	@if $(call have,gitleaks); then $(PYTHON) scripts/scan-secrets.py; fi
	@if $(call have,checkov); then checkov --config-file .checkov.yaml -d .; fi
	@# Bastion's own charts. checkov renders each into the default namespace while the templates use
	@# the release namespace (-n), so CKV_K8S_21 is skipped for this Helm scan only.
	@if $(call have,checkov); then checkov -d kubernetes/helm/charts --framework helm --skip-check CKV_K8S_21 --quiet --compact; fi

.PHONY: test-terraform
test-terraform: ## tofu fmt/validate/test (mocked providers) + checkov/trivy/cfn-lint for AWS, Azure, GCP
	@if $(call have,$${TOFU:-tofu}); then \
	  export BASTION_TF_ALLOW_SKIP="$${BASTION_TF_ALLOW_SKIP:-$(if $(filter 1,$(STRICT)),0,1)}"; \
	  for cloud in aws azure gcp; do tests/terraform/$$cloud/run.sh || exit $$?; done; \
	fi

.PHONY: test-unit
test-unit: ## Fast repository invariants, offline helper tests and the suite-release tool's tests (no network, no Docker)
	tests/unit/systemd_unit_parity.sh
	tests/unit/qualification_helpers.sh
	$(PYTHON) -m unittest discover -s tests/unit -p 'test_*.py'

.PHONY: test-release
test-release: cli-build ## Release tooling, packaged archives and the documented installation (no network, no containers)
	$(PYTHON) -m unittest discover -s tests/release -p 'test_*.py'

.PHONY: test-ansible
test-ansible: ## Converge, drift, upgrade and remove against a systemd container (Docker required)
	tests/integration/ansible/run.sh

.PHONY: test-ansible-containers
test-ansible-containers: ## Converge Foundry, Nexus and the Edge container ON THIS MACHINE; refuses outside a GitHub-hosted runner
	tests/integration/ansible/containers.sh

.PHONY: test-foundry-oidc
test-foundry-oidc: ## Sign in through the Foundry chart's oauth2-proxy config with a test OIDC provider (Docker required)
	tests/integration/foundry-oidc/run.sh

.PHONY: e2e-compose
e2e-compose: ## Deploy, verify and destroy a real stack with Docker Compose
	tests/e2e/compose/run.sh

.PHONY: e2e-cli-compose
e2e-cli-compose: ## Drive the ferrum-bastion CLI end to end against real Docker Compose
	tests/e2e/cli/compose.sh

.PHONY: e2e-kind
e2e-kind: ## Deploy, verify and destroy a real stack on a throwaway kind cluster
	tests/e2e/kubernetes/run.sh

.PHONY: e2e-cli-kind
e2e-cli-kind: ## Drive the ferrum-bastion CLI end to end against a throwaway kind cluster
	tests/e2e/cli/kind.sh

.PHONY: e2e-cli-kind-example
e2e-cli-kind-example: ## Deploy examples/kubernetes-evaluation as documented to a throwaway kind cluster
	tests/e2e/cli/kind-example.sh

.PHONY: clean
clean: ## Remove build output and local render/state directories created by tests
	rm -rf target rendered tests/e2e/*/.work
