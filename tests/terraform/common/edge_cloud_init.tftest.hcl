# Static tests for terraform/modules/common/edge-cloud-init (no providers, no cloud).
# Run from this directory: tofu init -backend=false && tofu test   (or tests/terraform/aws/run.sh)
# Paths passed to file() resolve against this directory (the repository layout is preserved).

variables {
  ferrum_edge_version = "1.0.1"
  binary_sha256 = {
    x86_64  = "42864952129a03bb56ad6310cac76f7bc4e7e9ededf16dae439c8ea86c318cd6"
    aarch64 = "cb30b6188962f6f6936fe9bd49be3105110a1d71189119b1ae09b8a5c2a29a28"
  }
  stack_name  = "demo"
  environment = "prod"
}

run "database_mode_renders_complete_cloud_config" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode         = "database"
    enable_http3 = true
    env = {
      FERRUM_DB_TYPE                  = "postgres"
      FERRUM_FRONTEND_TLS_CERT_SOURCE = "aws://ferrum/edge-tls#tls.crt"
      AWS_REGION                      = "eu-west-1"
    }
    secret_env = {
      FERRUM_ADMIN_JWT_SECRET_AWS = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/admin-jwt-AbCdEf"
      FERRUM_DB_URL_AWS           = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/db-url-AbCdEf"
    }
  }

  assert {
    condition     = startswith(output.user_data, "#cloud-config\n")
    error_message = "user_data must start with #cloud-config"
  }

  assert {
    condition     = base64decode(output.user_data_base64) == output.user_data
    error_message = "user_data_base64 must be base64(user_data)"
  }

  # The unit is embedded byte-for-byte from the canonical vm/systemd/ferrum-edge.service.
  assert {
    condition = base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content
      if f.path == "/etc/systemd/system/ferrum-edge.service"
    ])) == file("../../../vm/systemd/ferrum-edge.service")
    error_message = "embedded unit differs from vm/systemd/ferrum-edge.service"
  }

  # The install script pins the digest per architecture and refuses to install on mismatch.
  assert {
    condition = alltrue([
      for needle in [
        "SHA256_X86_64='42864952129a03bb56ad6310cac76f7bc4e7e9ededf16dae439c8ea86c318cd6'",
        "SHA256_AARCH64='cb30b6188962f6f6936fe9bd49be3105110a1d71189119b1ae09b8a5c2a29a28'",
        "sha256sum -c --status -",
        "if ! verify \"$tmpdir/ferrum-edge\"; then",
        "refusing to install",
        "BINARY_URL_BASE='https://github.com/ferrum-edge/ferrum-edge/releases/download/v1.0.1/'",
        "--proto '=https'",
        "until curl --fail",
        "useradd --system --gid ferrum",
        "groupadd --system --gid 65532 ferrum",
        "useradd --system --uid 65532 --gid ferrum",
        "systemctl enable ferrum-edge.service",
        ] : strcontains(base64decode(one([
          for f in yamldecode(output.user_data).write_files : f.content
          if f.path == "/usr/local/sbin/ferrum-edge-install"
      ])), needle)
    ])
    error_message = "install script is missing the download/verify/install/enable steps"
  }

  # Verification precedes installation in the script (position = length of the text before it).
  assert {
    condition = (
      length(split("if ! verify \"$tmpdir/ferrum-edge\"; then", base64decode(one([for f in yamldecode(output.user_data).write_files : f.content if f.path == "/usr/local/sbin/ferrum-edge-install"])))[0]) <
      length(split("install -m 0755 -o root -g root \"$tmpdir/ferrum-edge\"", base64decode(one([for f in yamldecode(output.user_data).write_files : f.content if f.path == "/usr/local/sbin/ferrum-edge-install"])))[0])
    )
    error_message = "sha256 verification must happen before the binary is installed"
  }

  assert {
    condition     = yamldecode(output.user_data).runcmd == [["/usr/local/sbin/ferrum-edge-install"]]
    error_message = "runcmd must invoke the install script without a shell"
  }

  assert {
    condition = alltrue([
      for line in [
        "FERRUM_MODE=\"database\"",
        "FERRUM_NAMESPACE=\"ferrum\"",
        "FERRUM_ENABLE_HTTP3=\"true\"",
        "FERRUM_DB_TYPE=\"postgres\"",
        "FERRUM_ADMIN_JWT_SECRET_AWS=\"arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/admin-jwt-AbCdEf\"",
        "FERRUM_DB_URL_AWS=\"arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/db-url-AbCdEf\"",
        "AWS_REGION=\"eu-west-1\"",
      ] : strcontains(base64decode(one([for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "${line}\n")
    ])
    error_message = "env file is missing expected settings or references"
  }

  assert {
    condition = (
      one([for f in yamldecode(output.user_data).write_files : f.permissions if f.path == "/etc/ferrum/ferrum-edge.env"]) == "0600" &&
      strcontains(
        base64decode(one([for f in yamldecode(output.user_data).write_files : f.content if f.path == "/usr/local/sbin/ferrum-edge-install"])),
        "chown root:ferrum /etc/ferrum/ferrum-edge.env\nchmod 0640 /etc/ferrum/ferrum-edge.env\n"
      )
    )
    error_message = "env file must be written 0600 and tightened to 0640 root:ferrum"
  }

  assert {
    condition = jsondecode(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/ferrum/bastion.json"
    ]))).stack == "demo"
    error_message = "bastion.json must record the stack"
  }

  assert {
    condition = strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/sysctl.d/90-ferrum-edge.conf"
    ])), "net.core.somaxconn = 4096\n")
    error_message = "sysctl tuning must be written"
  }

  assert {
    condition     = length([for f in yamldecode(output.user_data).write_files : f if f.path == "/etc/ferrum/config.yaml"]) == 0
    error_message = "database mode must not write a resources document"
  }

  assert {
    condition     = output.missing_required_settings == []
    error_message = "database mode with admin JWT, DB URL and DB type must report nothing missing"
  }
}

run "file_mode_writes_resources_document" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode           = "file"
    resources_yaml = "version: \"1\"\nproxies: []\nconsumers: []\nplugin_configs: []\n# customer\n"
  }

  assert {
    condition = base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/ferrum/config.yaml"
    ])) == "version: \"1\"\nproxies: []\nconsumers: []\nplugin_configs: []\n# customer\n"
    error_message = "file mode must write resources_yaml verbatim to /etc/ferrum/config.yaml"
  }

  assert {
    condition = strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"
    ])), "FERRUM_FILE_CONFIG_PATH=\"/etc/ferrum/config.yaml\"\n")
    error_message = "file mode must point FERRUM_FILE_CONFIG_PATH at the document"
  }

  assert {
    condition = !strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"
    ])), "FERRUM_ENABLE_HTTP3")
    error_message = "HTTP/3 must be off by default"
  }
}

run "env_values_are_escaped_for_systemd" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode = "file"
    env  = { FERRUM_LOG_LEVEL = "a\"b$c`d\\e" }
  }

  assert {
    condition = strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"
    ])), "FERRUM_LOG_LEVEL=\"a\\\"b\\$c\\`d\\\\e\"\n")
    error_message = "\\ \" ` $ must be escaped inside the double-quoted EnvironmentFile value"
  }
}

run "dp_mode_reports_missing_settings" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode            = "dp"
    binary_url_base = "https://mirror.example.internal/ferrum-edge/{version}/"
  }

  assert {
    condition = output.missing_required_settings == [
      "FERRUM_ADMIN_JWT_SECRET (secret_env FERRUM_ADMIN_JWT_SECRET_AWS|_AZURE|_GCP|_VAULT)",
      "FERRUM_CP_DP_GRPC_JWT_SECRET (secret_env FERRUM_CP_DP_GRPC_JWT_SECRET_AWS|_AZURE|_GCP|_VAULT)",
      "FERRUM_DP_CP_GRPC_URLS (env)",
    ]
    error_message = "dp mode must report its missing required settings"
  }

  assert {
    condition = strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/usr/local/sbin/ferrum-edge-install"
    ])), "BINARY_URL_BASE='https://mirror.example.internal/ferrum-edge/1.0.1/'")
    error_message = "{version} must be substituted in binary_url_base"
  }
}

run "rejects_secret_values_in_env" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode = "database"
    env  = { FERRUM_DB_URL = "postgres://db.internal:5432/ferrum" } # any value: the key itself is refused
  }

  expect_failures = [output.user_data]
}

run "rejects_conflicting_secret_sources" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode = "database"
    secret_env = {
      FERRUM_DB_URL_AWS = "ferrum/db#url"
      FERRUM_DB_URL_GCP = "projects/p/secrets/db/versions/1"
    }
  }

  expect_failures = [output.user_data]
}

run "rejects_bad_digest" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode          = "file"
    binary_sha256 = { x86_64 = "not-a-digest" }
  }

  expect_failures = [var.binary_sha256]
}

run "rejects_plain_http_download" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode            = "file"
    binary_url_base = "http://mirror.example.internal/"
  }

  expect_failures = [var.binary_url_base]
}

run "rejects_malformed_reference" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode       = "database"
    secret_env = { FERRUM_ADMIN_JWT_SECRET_GCP = "my-secret" }
  }

  expect_failures = [var.secret_env]
}

run "default_ports_are_reserved_without_low_port_sysctl" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode = "file"
  }

  assert {
    condition = strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/sysctl.d/90-ferrum-edge.conf"
    ])), "net.ipv4.ip_local_reserved_ports = 8000,8443,9000,9443\n")
    error_message = "the Edge default listener ports must be reserved"
  }

  assert {
    condition = (
      !strcontains(base64decode(one([for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/sysctl.d/90-ferrum-edge.conf"])), "ip_unprivileged_port_start") &&
      !contains(keys(yamldecode(output.user_data)), "bootcmd") &&
      output.listener_ports.unprivileged_port_start == null
    )
    error_message = "no low-port sysctl when every listener is at or above 1024"
  }
}

run "public_ports_follow_env_and_lower_unprivileged_start" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode = "file"
    env  = { FERRUM_PROXY_HTTP_PORT = "80", FERRUM_PROXY_HTTPS_PORT = "443", FERRUM_ADMIN_HTTPS_PORT = "0" }
  }

  assert {
    condition = strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/sysctl.d/90-ferrum-edge.conf"
      ])), "net.ipv4.ip_local_reserved_ports = 80,443,9000\n") && strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/sysctl.d/90-ferrum-edge.conf"
    ])), "net.ipv4.ip_unprivileged_port_start = 80\n")
    error_message = "reserved ports must follow env (0 = disabled) and the lowest port must be bindable"
  }

  assert {
    condition     = yamldecode(output.user_data).bootcmd == [["sysctl", "-w", "net.ipv4.ip_unprivileged_port_start=80"]]
    error_message = "bootcmd must lower ip_unprivileged_port_start before Edge starts"
  }

  assert {
    condition = (
      output.listener_ports.FERRUM_PROXY_HTTP_PORT == 80 &&
      output.listener_ports.FERRUM_PROXY_HTTPS_PORT == 443 &&
      output.listener_ports.FERRUM_ADMIN_HTTP_PORT == 9000 &&
      output.listener_ports.FERRUM_ADMIN_HTTPS_PORT == 0 &&
      output.listener_ports.unprivileged_port_start == 80
    )
    error_message = "listener_ports must report the effective ports"
  }
}

run "rejects_non_numeric_port" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode = "file"
    env  = { FERRUM_PROXY_HTTPS_PORT = "https" }
  }

  expect_failures = [var.env]
}

run "rejects_backend_credentials_in_env" {
  command = plan

  module {
    source = "../../../terraform/modules/common/edge-cloud-init"
  }

  variables {
    mode = "file"
    env  = { AZURE_CLIENT_SECRET = "placeholder-not-a-secret" }
  }

  expect_failures = [output.user_data]
}
