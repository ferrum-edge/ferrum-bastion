locals {
  default_binary_url_base = "https://github.com/ferrum-edge/ferrum-edge/releases/download/v{version}/"
  binary_url_base = replace(
    var.binary_url_base == null || var.binary_url_base == "" ? local.default_binary_url_base : var.binary_url_base,
    "{version}",
    var.ferrum_edge_version,
  )

  # Settings this module owns; callers set them through dedicated variables.
  module_owned_keys = ["FERRUM_MODE", "FERRUM_NAMESPACE", "FERRUM_ENABLE_HTTP3", "FERRUM_FILE_CONFIG_PATH"]

  # Secret base names (catalog/products/edge.yaml spec.runtime.secrets, docs/configuration.md) whose
  # values must never be written in clear text into user data or Terraform state.
  secret_base_names = [
    "FERRUM_ADMIN_JWT_SECRET",
    "FERRUM_ADMIN_JWT_VIEWER_SECRET",
    "FERRUM_CP_DP_GRPC_JWT_SECRET",
    "FERRUM_DB_URL",
    "FERRUM_DB_FAILOVER_URLS",
    "FERRUM_DB_READ_REPLICA_URL",
    "FERRUM_BASIC_AUTH_HMAC_SECRET",
    "FERRUM_METRICS_BEARER_TOKEN",
    "FERRUM_PKCS11_PIN",
    "FERRUM_MESH_JWT_SIGNING_KEY_PEM",
    "FERRUM_MESH_REMOTE_DISCOVERY_CREDENTIALS",
  ]
  secret_prefixes = ["FERRUM_PLUGIN_SECRET_", "FERRUM_TRANSCRIPT_SINK_SECRET_"]
  native_suffixes = ["_AWS", "_AZURE", "_GCP", "_VAULT"]

  env_owned_conflicts = [for k in keys(var.env) : k if contains(local.module_owned_keys, k)]
  env_secret_conflicts = [
    for k in keys(var.env) : k
    if contains(local.secret_base_names, k) || anytrue([for p in local.secret_prefixes : startswith(k, p)])
  ]
  env_suffix_conflicts = [for k in keys(var.env) : k if anytrue([for s in local.native_suffixes : endswith(k, s)])]

  # Base variable name of every secret reference (FERRUM_DB_URL_AWS -> FERRUM_DB_URL).
  secret_bases = { for k in keys(var.secret_env) : k => replace(k, "/_(AWS|AZURE|GCP|VAULT)$/", "") }
  # Edge refuses a base variable and a suffixed source for the same key ("Multiple secret sources",
  # docs/cli.md External secret resolution); refuse it at plan time instead of at boot.
  secret_source_conflicts = distinct(concat(
    [for k, b in local.secret_bases : b if contains(keys(var.env), b)],
    [for b in distinct(values(local.secret_bases)) : b if length([for k2, b2 in local.secret_bases : k2 if b2 == b]) > 1],
  ))
  secret_owned_conflicts = [for k, b in local.secret_bases : k if contains(local.module_owned_keys, b)]

  file_mode = var.mode == "file"
  # Minimal valid document from the upstream chart default (charts/ferrum-gateway/values.yaml,
  # file.inlineConfig): all four top-level lists must be present.
  default_resources_yaml = "version: \"1\"\nproxies: []\nconsumers: []\nplugin_configs: []\n"
  resources_document     = var.resources_yaml != "" ? var.resources_yaml : local.default_resources_yaml
  config_path            = "/etc/ferrum/config.yaml"

  module_env = merge(
    {
      FERRUM_MODE      = var.mode
      FERRUM_NAMESPACE = var.namespace
    },
    var.enable_http3 ? { FERRUM_ENABLE_HTTP3 = "true" } : {},
    local.file_mode ? { FERRUM_FILE_CONFIG_PATH = local.config_path } : {},
  )

  # Module-owned keys win; the output preconditions reject any overlap, so merge order is moot.
  effective_env = merge(var.env, var.secret_env, local.module_env)

  # systemd EnvironmentFile: one KEY="value" per line; inside double quotes \ " ` $ are escaped.
  env_file = join("", concat(
    [
      "# Managed by Ferrum Bastion (terraform/modules/common/edge-cloud-init). Do not edit on the host.\n",
      "# Holds settings and secret REFERENCES only (native _AWS/_AZURE/_GCP/_VAULT suffixes); Edge resolves\n",
      "# references at startup with the host identity. Secret values never appear in this file.\n",
    ],
    [
      for k in sort(keys(local.effective_env)) :
      format("%s=\"%s\"\n", k, replace(replace(replace(replace(local.effective_env[k], "\\", "\\\\"), "\"", "\\\""), "`", "\\`"), "$", "\\$"))
    ],
  ))

  # docs/infrastructure_sizing.md "OS-Level Tuning". ip_local_reserved_ports is a Bastion addition:
  # widening the ephemeral range to 1024-65535 would otherwise let outbound sockets take the
  # listener ports before Edge binds them at (re)start.
  sysctl_conf = join("", [
    "# Managed by Ferrum Bastion. Source: ferrum-edge docs/infrastructure_sizing.md (OS-Level Tuning).\n",
    "net.core.somaxconn = 4096\n",
    "net.ipv4.tcp_tw_reuse = 1\n",
    "net.ipv4.ip_local_port_range = 1024 65535\n",
    "net.ipv4.ip_local_reserved_ports = 8000,8443,9000,9443,50051\n",
    "net.core.rmem_max = 16777216\n",
    "net.core.wmem_max = 16777216\n",
  ])

  bastion_json = jsonencode({
    apiVersion  = "bastion.ferrumedge.com/v1alpha1"
    kind        = "HostRecord"
    stack       = var.stack_name
    environment = var.environment
    lockDigest  = var.lock_digest
    ownership   = "managed"
    generator   = "terraform/modules/common/edge-cloud-init"
    products = {
      edge = {
        version       = var.ferrum_edge_version
        installMethod = "binary"
        mode          = var.mode
        namespace     = var.namespace
        binarySha256  = var.binary_sha256
        unit          = "/etc/systemd/system/ferrum-edge.service"
      }
    }
  })

  install_script = templatefile("${path.module}/templates/ferrum-edge-install.sh.tftpl", {
    version        = var.ferrum_edge_version
    url_base       = local.binary_url_base
    sha256_x86_64  = lookup(var.binary_sha256, "x86_64", "")
    sha256_aarch64 = lookup(var.binary_sha256, "aarch64", "")
  })

  # Canonical unit, byte-for-byte copy of vm/systemd/ferrum-edge.service (tests/terraform/common).
  systemd_unit = file("${path.module}/files/ferrum-edge.service")

  # All files are base64-encoded so their bytes survive YAML exactly.
  write_files = concat(
    [
      {
        path        = "/etc/ferrum/ferrum-edge.env"
        owner       = "root:root"
        permissions = "0600" # tightened to 0640 root:ferrum by the install script once the group exists
        encoding    = "b64"
        content     = base64encode(local.env_file)
      },
      {
        path        = "/etc/ferrum/bastion.json"
        owner       = "root:root"
        permissions = "0644"
        encoding    = "b64"
        content     = base64encode("${local.bastion_json}\n")
      },
      {
        path        = "/etc/systemd/system/ferrum-edge.service"
        owner       = "root:root"
        permissions = "0644"
        encoding    = "b64"
        content     = base64encode(local.systemd_unit)
      },
      {
        path        = "/etc/sysctl.d/90-ferrum-edge.conf"
        owner       = "root:root"
        permissions = "0644"
        encoding    = "b64"
        content     = base64encode(local.sysctl_conf)
      },
      {
        path        = "/usr/local/sbin/ferrum-edge-install"
        owner       = "root:root"
        permissions = "0700"
        encoding    = "b64"
        content     = base64encode(local.install_script)
      },
    ],
    local.file_mode ? [
      {
        path        = local.config_path
        owner       = "root:root"
        permissions = "0600" # tightened to 0640 root:ferrum by the install script
        encoding    = "b64"
        content     = base64encode(local.resources_document)
      },
    ] : [],
  )

  cloud_config = {
    write_files = local.write_files
    runcmd      = [["/usr/local/sbin/ferrum-edge-install"]]
  }

  user_data = "#cloud-config\n${yamlencode(local.cloud_config)}"

  # Settings each mode cannot start without (catalog/products/edge.yaml spec.runtime.secrets;
  # docs/cp_dp_mode.md:1055-1103; docs/configuration.md:240-251). Consumers that have no other
  # delivery path for them (for example autoscaled fleets) should fail on a non-empty list.
  required_secret_bases = {
    file     = []
    database = ["FERRUM_ADMIN_JWT_SECRET", "FERRUM_DB_URL"]
    dp       = ["FERRUM_ADMIN_JWT_SECRET", "FERRUM_CP_DP_GRPC_JWT_SECRET"]
  }
  required_env = {
    file     = []
    database = ["FERRUM_DB_TYPE"]
    dp       = ["FERRUM_DP_CP_GRPC_URLS"]
  }
  missing_required_settings = concat(
    [for b in local.required_secret_bases[var.mode] : "${b} (secret_env ${b}_AWS|_AZURE|_GCP|_VAULT)" if !contains(values(local.secret_bases), b)],
    [for k in local.required_env[var.mode] : "${k} (env)" if !contains(keys(var.env), k)],
  )
}
