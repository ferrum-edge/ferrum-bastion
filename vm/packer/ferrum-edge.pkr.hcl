# EXPERIMENTAL and UNVALIDATED: Packer was not available when this template was written, so
# `packer init`, `packer validate` and `packer build` have never run against it. Treat it as a
# starting point and validate it before use (docs/STATUS.md tracks its status).
#
# Bakes an Amazon Machine Image with Ferrum Edge installed from the sha256-verified release binary
# and the canonical systemd unit (vm/systemd/ferrum-edge.service). The service is enabled but not
# configured: /etc/ferrum/ferrum-edge.env and the resources document are written at boot (for
# example with vm/cloud-init/ferrum-edge.yaml minus its install script) or by the Ansible bundle,
# whose first site.yml run needs -e bastion_adopt_host=true (the installed unit and binary count as
# an existing installation on a host without an ownership record).
#
#   packer init vm/packer && packer build -var arch=x86_64 vm/packer
packer {
  required_plugins {
    amazon = {
      source  = "github.com/hashicorp/amazon"
      version = ">= 1.3.0"
    }
  }
}

variable "region" {
  type    = string
  default = "eu-west-1"
}

variable "arch" {
  type        = string
  default     = "x86_64"
  description = "x86_64 or aarch64 (selects the release asset, its sha256 and the AMI architecture)."
  validation {
    condition     = contains(["x86_64", "aarch64"], var.arch)
    error_message = "The arch variable must be x86_64 or aarch64."
  }
}

variable "instance_type" {
  type    = string
  default = ""
}

variable "ferrum_edge_version" {
  type    = string
  default = "1.4.0"
}

# catalog/products/edge.yaml (Ferrum Edge 1.4.0, raw executables, glibc >= 2.34).
variable "ferrum_edge_sha256" {
  type = map(string)
  default = {
    x86_64  = "44d03cea153ec9db9d6274de3eb87940c986a3940b72a7656a98f44ed33ac557"
    aarch64 = "577d334ae9dce3418ef204944203804f5521399c424ba6697c18de7b1a1c512f"
  }
}

locals {
  ami_arch      = var.arch == "aarch64" ? "arm64" : "x86_64"
  instance_type = var.instance_type != "" ? var.instance_type : (var.arch == "aarch64" ? "t4g.small" : "t3.small")
  asset_url     = "https://github.com/ferrum-edge/ferrum-edge/releases/download/v${var.ferrum_edge_version}/ferrum-edge-linux-${var.arch}"
  timestamp     = formatdate("YYYYMMDDhhmmss", timestamp())
}

source "amazon-ebs" "ubuntu" {
  region        = var.region
  instance_type = local.instance_type
  ssh_username  = "ubuntu"
  ami_name      = "ferrum-edge-${var.ferrum_edge_version}-${var.arch}-${local.timestamp}"
  source_ami_filter {
    filters = {
      name                = "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-*-server-*"
      architecture        = local.ami_arch
      root-device-type    = "ebs"
      virtualization-type = "hvm"
    }
    owners      = ["099720109477"] # Canonical
    most_recent = true
  }
  tags = {
    "managed-by"          = "ferrum-bastion"
    "ferrum-edge-version" = var.ferrum_edge_version
  }
}

build {
  sources = ["source.amazon-ebs.ubuntu"]

  provisioner "file" {
    source      = "${path.root}/../systemd/ferrum-edge.service"
    destination = "/tmp/ferrum-edge.service"
  }

  provisioner "shell" {
    environment_vars = [
      "ASSET_URL=${local.asset_url}",
      "ASSET_SHA256=${var.ferrum_edge_sha256[var.arch]}",
    ]
    execute_command = "sudo env {{ .Vars }} sh -eu '{{ .Path }}'"
    inline = [
      "curl -fsSL --proto '=https' --retry 5 --max-time 300 -o /tmp/ferrum-edge \"$ASSET_URL\"",
      "echo \"$ASSET_SHA256  /tmp/ferrum-edge\" | sha256sum -c -",
      "getent group ferrum >/dev/null || groupadd --system --gid 65532 ferrum",
      "id -u ferrum >/dev/null 2>&1 || useradd --system --uid 65532 --gid ferrum --home-dir /var/lib/ferrum --no-create-home --shell /usr/sbin/nologin ferrum",
      "install -o root -g root -m 0755 /tmp/ferrum-edge /usr/local/bin/ferrum-edge",
      "install -o root -g root -m 0644 /tmp/ferrum-edge.service /etc/systemd/system/ferrum-edge.service",
      "install -d -o root -g root -m 0755 /etc/ferrum",
      "install -d -o ferrum -g ferrum -m 0750 /var/lib/ferrum",
      "rm -f /tmp/ferrum-edge /tmp/ferrum-edge.service",
      "systemctl daemon-reload",
      "systemctl enable ferrum-edge.service",
    ]
  }
}
