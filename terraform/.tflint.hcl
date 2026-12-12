# TFLint configuration for terraform/ (modules and blueprints).
#
# TFLint is not part of `make lint`. It runs where it is installed, for example in CI:
#   tflint --chdir=terraform --config="$PWD/terraform/.tflint.hcl" --init
#   tflint --chdir=terraform --config="$PWD/terraform/.tflint.hcl" --recursive
# Rulesets are pinned. Release tags were checked on GitHub (terraform-linters) on 2026-12-06,
# with TFLint v0.66.0 current at the time. Bump them deliberately.

config {
  # Modules are linted as called from the blueprints, and also on their own through --recursive.
  call_module_type = "local"
  force            = false
}

plugin "terraform" {
  enabled = true
  preset  = "recommended"
  source  = "github.com/terraform-linters/tflint-ruleset-terraform"
  version = "0.17.0"
}

plugin "aws" {
  enabled = true
  source  = "github.com/terraform-linters/tflint-ruleset-aws"
  version = "0.50.0"
  # Deep checking calls AWS APIs; it stays off so linting never needs credentials.
  deep_check = false
}

plugin "azurerm" {
  enabled = true
  source  = "github.com/terraform-linters/tflint-ruleset-azurerm"
  version = "0.33.0"
}

plugin "google" {
  enabled = true
  source  = "github.com/terraform-linters/tflint-ruleset-google"
  version = "0.41.0"
}

# Every variable and output is documented, and types are explicit.
rule "terraform_documented_variables" {
  enabled = true
}

rule "terraform_documented_outputs" {
  enabled = true
}

rule "terraform_typed_variables" {
  enabled = true
}

rule "terraform_naming_convention" {
  enabled = true
  format  = "snake_case"
}

# versions.tf in every root and module declares required_version and required_providers.
rule "terraform_required_version" {
  enabled = true
}

rule "terraform_required_providers" {
  enabled = true
}

# Blueprints call modules through relative paths only (the render keeps the layout), so the
# registry-pinning rule does not apply. Left enabled to catch any future registry source.
rule "terraform_module_pinned_source" {
  enabled = true
}

rule "terraform_standard_module_structure" {
  # The dns module keeps its few variables and outputs in main.tf on purpose.
  enabled = false
}
