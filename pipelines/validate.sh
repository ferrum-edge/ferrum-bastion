#!/usr/bin/env bash
# Lint the pipeline templates.
#
#   pipelines/validate.sh [--jenkins]
#
# Runs (each tool is optional; a missing tool is reported as SKIP, any finding fails the script):
#   yamllint          every YAML file under pipelines/ (the repository .yamllint.yaml; relaxed fallback below)
#   actionlint        the GitHub workflows, copied into a temporary repository layout so the
#                     caller's `uses: ./.github/workflows/bastion-reusable.yml` resolves (actionlint
#                     also runs shellcheck on `run:` blocks when shellcheck is installed)
#   check-jsonschema  GitHub workflow, GitLab CI and Azure Pipelines schemas bundled with the tool
#   ShellCheck        pipelines/scripts/*.sh and this script
#   --jenkins         also lint the Jenkinsfile with the declarative linter of a throwaway Jenkins
#                     LTS container (pinned digest; downloads the pipeline plugins from the Jenkins
#                     update center at build time, listens on 127.0.0.1:48080, removed afterwards)
set -euo pipefail

JENKINS_IMAGE="docker.io/jenkins/jenkins:lts-jdk21@sha256:161ec15b027ea80911256552191034bf2aaede1aa39dd06ca1fef60d9b585be5"
with_jenkins=false
[[ "${1:-}" == "--jenkins" ]] && with_jenkins=true

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
YAMLLINT_CONFIG='{extends: default, rules: {line-length: {max: 160}, document-start: disable, truthy: {check-keys: false}}}'
failures=0
run() { # run <label> <command...>
  local label="$1"; shift
  if "$@"; then echo "PASS  $label"; else echo "FAIL  $label"; failures=$((failures + 1)); fi
}
have() { command -v "$1" >/dev/null 2>&1; }

mapfile -t yaml_files < <(find "$here" -type f \( -name '*.yml' -o -name '*.yaml' \) | sort)

repo_yamllint="$here/../.yamllint.yaml"
if have yamllint; then
  if [[ -f "$repo_yamllint" ]]; then
    run "yamllint -c .yamllint.yaml (${#yaml_files[@]} files)" yamllint -s -c "$repo_yamllint" "${yaml_files[@]}"
  else
    run "yamllint relaxed (${#yaml_files[@]} files)" yamllint -s -d "$YAMLLINT_CONFIG" "${yaml_files[@]}"
  fi
else echo "SKIP  yamllint not installed"; fi

if have actionlint; then
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  mkdir -p "$tmp/.github/workflows"
  cp "$here/github-actions/"*.yml "$tmp/.github/workflows/"
  lint_actions() { (cd "$tmp" && git init -q && actionlint .github/workflows/*.yml); }
  run "actionlint github-actions/*.yml" lint_actions
else echo "SKIP  actionlint not installed"; fi

if have check-jsonschema; then
  run "check-jsonschema vendor.github-workflows" check-jsonschema --builtin-schema vendor.github-workflows "$here/github-actions/"*.yml
  run "check-jsonschema vendor.gitlab-ci" check-jsonschema --builtin-schema vendor.gitlab-ci "$here/gitlab-ci/.gitlab-ci.yml"
  run "check-jsonschema vendor.azure-pipelines" check-jsonschema --regex-variant python --builtin-schema vendor.azure-pipelines "$here/azure-devops/azure-pipelines.yml"
else echo "SKIP  check-jsonschema not installed"; fi

if have shellcheck; then
  run "shellcheck scripts/*.sh validate.sh" shellcheck "$here/scripts/"*.sh "$here/validate.sh"
else echo "SKIP  shellcheck not installed"; fi

lint_jenkinsfile() {
  local name=bastion-jenkins-lint jar cookies crumb result
  printf 'FROM %s\nENV JAVA_OPTS=-Djenkins.install.runSetupWizard=false\nRUN jenkins-plugin-cli --plugins pipeline-model-definition docker-workflow credentials-binding\n' \
    "$JENKINS_IMAGE" | docker build -q -t "$name:local" - >/dev/null || return 1
  docker run -d --rm --name "$name" -p 127.0.0.1:48080:8080 "$name:local" >/dev/null || return 1
  jar="$(mktemp -d)"; cookies="$jar/cookies"
  for _ in $(seq 1 60); do
    curl -fs -o /dev/null http://127.0.0.1:48080/login && break
    sleep 3
  done
  crumb="$(curl -fs -c "$cookies" http://127.0.0.1:48080/crumbIssuer/api/json | jq -r '.crumbRequestField + ":" + .crumb')"
  result="$(curl -fs -b "$cookies" -H "$crumb" -X POST --form-string "jenkinsfile=$(cat "$here/jenkins/Jenkinsfile")" \
    http://127.0.0.1:48080/pipeline-model-converter/validate)"
  docker rm -f "$name" >/dev/null; docker rmi "$name:local" >/dev/null; rm -rf "$jar"
  echo "$result"
  [[ "$result" == "Jenkinsfile successfully validated." ]]
}
if $with_jenkins; then
  if have docker && have jq; then run "Jenkins declarative linter jenkins/Jenkinsfile" lint_jenkinsfile
  else echo "SKIP  --jenkins needs docker and jq"; fi
else echo "SKIP  Jenkinsfile (pass --jenkins to lint it in a throwaway Jenkins container)"; fi

if [[ $failures -gt 0 ]]; then echo "$failures check(s) failed" >&2; exit 1; fi
echo "all available checks passed"
