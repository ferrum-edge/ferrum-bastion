# Pure computation module: no providers, no resources. It renders a cloud-config document that
# installs Ferrum Edge from the pinned release binary and runs it under the canonical systemd unit.
terraform {
  required_version = ">= 1.6.0"
}
