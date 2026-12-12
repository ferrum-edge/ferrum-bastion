# Ferrum Edge fleet on an Azure Linux Virtual Machine Scale Set behind a Standard Load Balancer.
#
# Ferrum settings used here (upstream ferrum-edge v1.0.1, docs/configuration.md unless noted):
#   FERRUM_PROXY_HTTP_PORT (:127), FERRUM_PROXY_HTTPS_PORT (:128)     - listener ports
#   FERRUM_ADMIN_BIND_ADDRESS (:178, default 127.0.0.1)                - admin exposure
#   FERRUM_ADMIN_ALLOWED_CIDRS (:179; must include 127.0.0.1/32 for the local probe,
#                               facts: src/admin/mod.rs:1120-1131)
#   FERRUM_DB_TYPE (:240), FERRUM_DB_TLS_MODE (:372)                   - database mode
#   <NAME>_FILE suffix (docs/cli.md:163, FEATURES.md:347-352)          - secret delivery
#   FERRUM_ENABLE_HTTP3 (:1021, docs/http3.md:32-50) is set by the common cloud-init module.
# Health endpoints: GET /health (readiness) and /live on the admin listener (catalog edge.yaml).

locals {
  # ---- Key Vault references -----------------------------------------------------------------
  # /subscriptions/<sub>/resourceGroups/<rg>/providers/Microsoft.KeyVault/vaults/<name>
  key_vault_parts = var.key_vault_id == null ? [] : split("/", var.key_vault_id)
  key_vault_name  = length(local.key_vault_parts) == 9 ? local.key_vault_parts[8] : null
  key_vault_rg    = length(local.key_vault_parts) == 9 ? local.key_vault_parts[4] : null
  key_vault_uri   = try(trimsuffix(data.azurerm_key_vault.this[0].vault_uri, "/"), null)

  # Edge's own reference grammar: https://<vault>/secrets/<name>[/<version>]
  # (docs/configuration.md:29). Used by the fetch helper and exported for the record.
  secret_references = {
    for env_name, ref in var.edge_secrets : env_name => "${local.key_vault_uri}/secrets/${ref}"
  }
  secret_names = toset([for ref in values(var.edge_secrets) : split("/", ref)[0]])

  secret_dir = "/run/ferrum-secrets"
  secret_file_env = {
    for env_name in keys(var.edge_secrets) : "${env_name}_FILE" => "${local.secret_dir}/${env_name}"
  }

  # ---- Edge environment ---------------------------------------------------------------------
  admin_exposed = length(var.admin_ingress_cidrs) > 0

  edge_env = merge(
    var.edge_env,
    {
      # Port 0 disables a listener (docs/configuration.md:12-13).
      FERRUM_PROXY_HTTP_PORT  = var.enable_http_listener ? tostring(var.http_port) : "0"
      FERRUM_PROXY_HTTPS_PORT = var.enable_https_listener ? tostring(var.https_port) : "0"
    },
    local.admin_exposed ? {
      FERRUM_ADMIN_BIND_ADDRESS  = "0.0.0.0"
      FERRUM_ADMIN_ALLOWED_CIDRS = join(",", concat(["127.0.0.1/32"], var.admin_ingress_cidrs))
    } : {},
    var.mode == "database" ? {
      FERRUM_DB_TYPE     = var.database_type
      FERRUM_DB_TLS_MODE = var.database_tls_mode
    } : {},
    local.secret_file_env,
  )

  all_setting_names = concat(keys(var.edge_env), keys(var.edge_secrets))
  has_frontend_tls = (
    length([for k in local.all_setting_names : k if can(regex("^FERRUM_FRONTEND_TLS_CERT_(PATH|SOURCE)$", k))]) > 0 &&
    length([for k in local.all_setting_names : k if can(regex("^FERRUM_FRONTEND_TLS_KEY_(PATH|SOURCE)$", k))]) > 0
  )

  # ---- Listeners: only enabled ones get an LB rule, an NSG port and a gateway endpoint --------
  proxy_tcp_ports = concat(
    var.enable_http_listener ? [var.http_port] : [],
    var.enable_https_listener ? [var.https_port] : [],
  )
  http3_enabled = var.enable_http3 && var.enable_https_listener

  # ---- Host additions (merged into the common cloud-init document) ---------------------------
  low_port_floor = length(local.proxy_tcp_ports) > 0 ? min(local.proxy_tcp_ports...) : 1024
  needs_low_port = local.low_port_floor < 1024

  helper_config = {
    identity_client_id = local.identity_client_id
    resource           = var.key_vault_token_resource
    output_dir         = local.secret_dir
    group              = "ferrum"
    secrets            = [for env_name in sort(keys(var.edge_secrets)) : { env = env_name, url = local.secret_references[env_name] }]
  }

  azure_write_files = concat(
    local.needs_low_port ? [{
      path        = "/etc/sysctl.d/60-ferrum-edge-ports.conf"
      owner       = "root:root"
      permissions = "0644"
      content     = "# Lets the unprivileged ferrum user bind the public proxy ports directly.\nnet.ipv4.ip_unprivileged_port_start = ${local.low_port_floor}\n"
    }] : [],
    length(var.edge_secrets) > 0 ? [
      {
        path        = "/usr/local/libexec/ferrum-edge-azure-secrets"
        owner       = "root:root"
        permissions = "0755"
        content     = file("${path.module}/files/ferrum-edge-azure-secrets.py")
      },
      {
        path        = "/etc/ferrum/azure-secrets.json"
        owner       = "root:root"
        permissions = "0644"
        content     = jsonencode(local.helper_config)
      },
      {
        path        = "/etc/systemd/system/ferrum-edge-azure-secrets.service"
        owner       = "root:root"
        permissions = "0644"
        content     = file("${path.module}/files/ferrum-edge-azure-secrets.service")
      },
      {
        path        = "/etc/systemd/system/ferrum-edge.service.d/10-azure-secrets.conf"
        owner       = "root:root"
        permissions = "0644"
        content     = file("${path.module}/files/10-azure-secrets.conf")
      },
    ] : [],
  )

  azure_cloud_config = merge(
    local.needs_low_port ? {
      # bootcmd runs on every boot before write_files and before Edge starts.
      bootcmd = [["sysctl", "-w", "net.ipv4.ip_unprivileged_port_start=${local.low_port_floor}"]]
    } : {},
    length(local.azure_write_files) > 0 ? { write_files = local.azure_write_files } : {},
  )

  lb_frontend_name = "edge-frontend"
  lb_address       = var.load_balancer_type == "public" ? azurerm_public_ip.lb[0].ip_address : azurerm_lb.edge.frontend_ip_configuration[0].private_ip_address
}

# ---------------------------------------------------------------------------------------------
# Key Vault lookup (vault URI and authorization model)
# ---------------------------------------------------------------------------------------------

data "azurerm_key_vault" "this" {
  count = var.key_vault_id == null ? 0 : 1

  name                = local.key_vault_name
  resource_group_name = local.key_vault_rg

  lifecycle {
    postcondition {
      condition     = self.rbac_authorization_enabled
      error_message = "The Key Vault must use the Azure RBAC authorization model; role assignments have no effect on an access-policy vault."
    }
  }
}

# ---------------------------------------------------------------------------------------------
# Identity and least-privilege Key Vault access
# ---------------------------------------------------------------------------------------------

resource "azurerm_user_assigned_identity" "edge" {
  count = var.existing_user_assigned_identity_id == null ? 1 : 0

  name                = "${var.name_prefix}-edge"
  resource_group_name = var.resource_group_name
  location            = var.location
  tags                = var.tags
}

data "azurerm_user_assigned_identity" "existing" {
  count = var.existing_user_assigned_identity_id == null ? 0 : 1

  name                = split("/", var.existing_user_assigned_identity_id)[8]
  resource_group_name = split("/", var.existing_user_assigned_identity_id)[4]
}

locals {
  identity_id           = var.existing_user_assigned_identity_id == null ? azurerm_user_assigned_identity.edge[0].id : var.existing_user_assigned_identity_id
  identity_principal_id = var.existing_user_assigned_identity_id == null ? azurerm_user_assigned_identity.edge[0].principal_id : data.azurerm_user_assigned_identity.existing[0].principal_id
  identity_client_id    = var.existing_user_assigned_identity_id == null ? azurerm_user_assigned_identity.edge[0].client_id : data.azurerm_user_assigned_identity.existing[0].client_id
}

# One assignment per declared secret: the identity can read exactly the secrets Edge needs.
resource "azurerm_role_assignment" "secret" {
  for_each = var.create_role_assignments && var.key_vault_access_scope == "secret" ? local.secret_names : toset([])

  scope                = "${var.key_vault_id}/secrets/${each.value}"
  role_definition_name = "Key Vault Secrets User"
  principal_id         = local.identity_principal_id
  principal_type       = "ServicePrincipal"
  description          = "Ferrum Edge fleet ${var.name_prefix}: read ${each.value}"
}

resource "azurerm_role_assignment" "vault" {
  count = var.create_role_assignments && var.key_vault_access_scope == "vault" && length(var.edge_secrets) > 0 ? 1 : 0

  scope                = var.key_vault_id
  role_definition_name = "Key Vault Secrets User"
  principal_id         = local.identity_principal_id
  principal_type       = "ServicePrincipal"
  description          = "Ferrum Edge fleet ${var.name_prefix}: read secrets"
}

# ---------------------------------------------------------------------------------------------
# Network security group (attached to the scale set NICs, never to a shared subnet)
# ---------------------------------------------------------------------------------------------

resource "azurerm_network_security_group" "edge" {
  name                = "${var.name_prefix}-edge"
  resource_group_name = var.resource_group_name
  location            = var.location
  tags                = var.tags
}

resource "azurerm_network_security_rule" "proxy_tcp" {
  count = length(local.proxy_tcp_ports) > 0 ? 1 : 0

  name                        = "allow-ferrum-proxy-tcp"
  description                 = "Clients to the enabled Edge HTTP/HTTPS listeners (load-balanced traffic keeps the client source IP)."
  network_security_group_name = azurerm_network_security_group.edge.name
  resource_group_name         = var.resource_group_name
  priority                    = var.nsg_priority_base
  direction                   = "Inbound"
  access                      = "Allow"
  protocol                    = "Tcp"
  source_address_prefixes     = var.proxy_ingress_cidrs
  source_port_range           = "*"
  destination_address_prefix  = "*"
  destination_port_ranges     = [for p in local.proxy_tcp_ports : tostring(p)]
}

# The rules below gained count with enable_http_listener/enable_https_listener; keep existing state.
moved {
  from = azurerm_network_security_rule.proxy_tcp
  to   = azurerm_network_security_rule.proxy_tcp[0]
}

moved {
  from = azurerm_lb_rule.http
  to   = azurerm_lb_rule.http[0]
}

moved {
  from = azurerm_lb_rule.https
  to   = azurerm_lb_rule.https[0]
}

resource "azurerm_network_security_rule" "proxy_udp" {
  count = local.http3_enabled ? 1 : 0

  name                        = "allow-ferrum-http3-udp"
  description                 = "Clients to the Edge HTTP/3 (QUIC) listener on the HTTPS port."
  network_security_group_name = azurerm_network_security_group.edge.name
  resource_group_name         = var.resource_group_name
  priority                    = var.nsg_priority_base + 10
  direction                   = "Inbound"
  access                      = "Allow"
  protocol                    = "Udp"
  source_address_prefixes     = var.proxy_ingress_cidrs
  source_port_range           = "*"
  destination_address_prefix  = "*"
  destination_port_range      = tostring(var.https_port)
}

resource "azurerm_network_security_rule" "admin" {
  count = local.admin_exposed ? 1 : 0

  name                        = "allow-ferrum-admin"
  description                 = "Operators to the Edge admin API (prefer admin TLS on 9443)."
  network_security_group_name = azurerm_network_security_group.edge.name
  resource_group_name         = var.resource_group_name
  priority                    = var.nsg_priority_base + 20
  direction                   = "Inbound"
  access                      = "Allow"
  protocol                    = "Tcp"
  source_address_prefixes     = var.admin_ingress_cidrs
  source_port_range           = "*"
  destination_address_prefix  = "*"
  destination_port_ranges     = [for p in var.admin_ports : tostring(p)]
}

resource "azurerm_network_security_rule" "ssh" {
  count = length(var.ssh_ingress_cidrs) > 0 ? 1 : 0

  name                        = "allow-ssh"
  network_security_group_name = azurerm_network_security_group.edge.name
  resource_group_name         = var.resource_group_name
  priority                    = var.nsg_priority_base + 30
  direction                   = "Inbound"
  access                      = "Allow"
  protocol                    = "Tcp"
  source_address_prefixes     = var.ssh_ingress_cidrs
  source_port_range           = "*"
  destination_address_prefix  = "*"
  destination_port_range      = "22"
}

# Explicit denies: Azure's default AllowVnetInBound (priority 65000) would otherwise let every
# host in the virtual network reach the admin and SSH ports.
resource "azurerm_network_security_rule" "deny_admin" {
  name                        = "deny-ferrum-admin"
  network_security_group_name = azurerm_network_security_group.edge.name
  resource_group_name         = var.resource_group_name
  priority                    = var.nsg_priority_base + 1000
  direction                   = "Inbound"
  access                      = "Deny"
  protocol                    = "*"
  source_address_prefix       = "*"
  source_port_range           = "*"
  destination_address_prefix  = "*"
  destination_port_ranges     = [for p in var.admin_ports : tostring(p)]
}

resource "azurerm_network_security_rule" "deny_ssh" {
  name                        = "deny-ssh"
  network_security_group_name = azurerm_network_security_group.edge.name
  resource_group_name         = var.resource_group_name
  priority                    = var.nsg_priority_base + 1010
  direction                   = "Inbound"
  access                      = "Deny"
  protocol                    = "Tcp"
  source_address_prefix       = "*"
  source_port_range           = "*"
  destination_address_prefix  = "*"
  destination_port_range      = "22"
}

# ---------------------------------------------------------------------------------------------
# Standard Load Balancer: TCP HTTP/HTTPS, plus UDP on the HTTPS port only for HTTP/3
# ---------------------------------------------------------------------------------------------

resource "azurerm_public_ip" "lb" {
  count = var.load_balancer_type == "public" ? 1 : 0

  name                = "${var.name_prefix}-edge-lb"
  resource_group_name = var.resource_group_name
  location            = var.location
  allocation_method   = "Static"
  sku                 = "Standard"
  zones               = length(var.zones) > 0 ? var.zones : null
  tags                = var.tags
}

resource "azurerm_lb" "edge" {
  name                = "${var.name_prefix}-edge"
  resource_group_name = var.resource_group_name
  location            = var.location
  sku                 = "Standard"
  tags                = var.tags

  frontend_ip_configuration {
    name                          = local.lb_frontend_name
    public_ip_address_id          = var.load_balancer_type == "public" ? azurerm_public_ip.lb[0].id : null
    subnet_id                     = var.load_balancer_type == "internal" ? var.subnet_id : null
    private_ip_address_allocation = var.load_balancer_type == "internal" ? (var.internal_frontend_ip == null ? "Dynamic" : "Static") : null
    private_ip_address            = var.load_balancer_type == "internal" ? var.internal_frontend_ip : null
    zones                         = var.load_balancer_type == "internal" && length(var.zones) > 0 ? var.zones : null
  }
}

resource "azurerm_lb_backend_address_pool" "edge" {
  name            = "edge"
  loadbalancer_id = azurerm_lb.edge.id
}

# The LB probe comes from 168.63.129.16 and cannot reach the loopback-only admin API, so it
# checks that a proxy listener accepts connections (HTTP when enabled, otherwise HTTPS). Readiness (/health) is enforced
# in-guest by the Application Health extension, which drives rolling upgrades and repairs.
resource "azurerm_lb_probe" "proxy" {
  name                = "edge-proxy-tcp"
  loadbalancer_id     = azurerm_lb.edge.id
  protocol            = "Tcp"
  port                = var.enable_http_listener ? var.http_port : var.https_port
  interval_in_seconds = 5
  number_of_probes    = 2
}

resource "azurerm_lb_rule" "http" {
  count = var.enable_http_listener ? 1 : 0

  name                           = "edge-http-tcp"
  loadbalancer_id                = azurerm_lb.edge.id
  frontend_ip_configuration_name = local.lb_frontend_name
  backend_address_pool_ids       = [azurerm_lb_backend_address_pool.edge.id]
  probe_id                       = azurerm_lb_probe.proxy.id
  protocol                       = "Tcp"
  frontend_port                  = var.http_port
  backend_port                   = var.http_port
  floating_ip_enabled            = false
  disable_outbound_snat          = true
  tcp_reset_enabled              = true
  idle_timeout_in_minutes        = 4
}

resource "azurerm_lb_rule" "https" {
  count = var.enable_https_listener ? 1 : 0

  name                           = "edge-https-tcp"
  loadbalancer_id                = azurerm_lb.edge.id
  frontend_ip_configuration_name = local.lb_frontend_name
  backend_address_pool_ids       = [azurerm_lb_backend_address_pool.edge.id]
  probe_id                       = azurerm_lb_probe.proxy.id
  protocol                       = "Tcp"
  frontend_port                  = var.https_port
  backend_port                   = var.https_port
  floating_ip_enabled            = false
  disable_outbound_snat          = true
  tcp_reset_enabled              = true
  idle_timeout_in_minutes        = 4
}

# Standard LB accepts a UDP rule on the same frontend IP and port as the TCP rule.
# SourceIP affinity keeps a client's QUIC flows on one instance across source-port rebinding;
# QUIC connection migration to a new client IP is not preserved across instances.
resource "azurerm_lb_rule" "http3" {
  count = local.http3_enabled ? 1 : 0

  name                           = "edge-http3-udp"
  loadbalancer_id                = azurerm_lb.edge.id
  frontend_ip_configuration_name = local.lb_frontend_name
  backend_address_pool_ids       = [azurerm_lb_backend_address_pool.edge.id]
  probe_id                       = azurerm_lb_probe.proxy.id
  protocol                       = "Udp"
  frontend_port                  = var.https_port
  backend_port                   = var.https_port
  floating_ip_enabled            = false
  disable_outbound_snat          = true
  load_distribution              = "SourceIP"
  idle_timeout_in_minutes        = 4
}

# ---------------------------------------------------------------------------------------------
# Cloud-init: common Edge install (shared with AWS) + Azure host additions
# ---------------------------------------------------------------------------------------------

module "cloud_init" {
  source = "../../common/edge-cloud-init"

  ferrum_edge_version = var.ferrum_edge_version
  binary_url_base     = var.ferrum_edge_binary_url_base
  binary_sha256       = var.ferrum_edge_binary_sha256
  mode                = var.mode
  namespace           = var.namespace
  env                 = local.edge_env
  # Edge v1.0.1 cannot resolve _AZURE references with a managed identity (see files/
  # ferrum-edge-azure-secrets.py); secrets arrive as _FILE paths in env instead.
  secret_env     = {}
  resources_yaml = var.resources_yaml
  enable_http3   = local.http3_enabled
  stack_name     = var.stack_name
  environment    = var.environment
}

data "cloudinit_config" "edge" {
  gzip          = false
  base64_encode = true

  part {
    filename     = "ferrum-edge.cfg"
    content_type = "text/cloud-config"
    content      = module.cloud_init.user_data
  }

  dynamic "part" {
    for_each = length(local.azure_cloud_config) > 0 ? [1] : []
    content {
      filename     = "ferrum-edge-azure.cfg"
      content_type = "text/cloud-config"
      merge_type   = "list(append)+dict(no_replace,recurse_list)+str()"
      content      = "#cloud-config\n${yamlencode(local.azure_cloud_config)}"
    }
  }
}

# ---------------------------------------------------------------------------------------------
# Scale set
# ---------------------------------------------------------------------------------------------

resource "azurerm_linux_virtual_machine_scale_set" "edge" {
  #checkov:skip=CKV_AZURE_97:Encryption at host needs the Microsoft.Compute/EncryptionAtHost feature registered per subscription, so it is opt-in (encryption_at_host_enabled). Managed disks are always encrypted at rest (platform keys, or disk_encryption_set_id for CMK), and Edge secrets live only on tmpfs (/run/ferrum-secrets), never on the temp disk or cache.
  name                = "${var.name_prefix}-edge"
  resource_group_name = var.resource_group_name
  location            = var.location
  sku                 = var.vm_sku
  instances           = var.instance_count
  zones               = length(var.zones) > 0 ? var.zones : null
  zone_balance        = length(var.zones) > 1
  overprovision       = false
  tags                = var.tags

  admin_username                  = var.admin_username
  disable_password_authentication = true

  admin_ssh_key {
    username   = var.admin_username
    public_key = var.admin_ssh_public_key
  }

  custom_data = data.cloudinit_config.edge.rendered

  source_image_reference {
    publisher = var.source_image.publisher
    offer     = var.source_image.offer
    sku       = var.source_image.sku
    version   = var.source_image.version
  }

  os_disk {
    caching                = "ReadWrite"
    storage_account_type   = var.os_disk_storage_account_type
    disk_size_gb           = var.os_disk_size_gb
    disk_encryption_set_id = var.disk_encryption_set_id
  }

  encryption_at_host_enabled = var.encryption_at_host_enabled
  secure_boot_enabled        = var.secure_boot_enabled
  vtpm_enabled               = var.vtpm_enabled

  identity {
    type         = "UserAssigned"
    identity_ids = [local.identity_id]
  }

  network_interface {
    name                      = "edge"
    primary                   = true
    network_security_group_id = azurerm_network_security_group.edge.id

    # No public_ip_address block: instances are reachable only through the load balancer.
    ip_configuration {
      name                                   = "edge"
      primary                                = true
      subnet_id                              = var.subnet_id
      load_balancer_backend_address_pool_ids = [azurerm_lb_backend_address_pool.edge.id]
    }
  }

  upgrade_mode = "Rolling"

  rolling_upgrade_policy {
    max_batch_instance_percent              = var.rolling_upgrade_policy.max_batch_instance_percent
    max_unhealthy_instance_percent          = var.rolling_upgrade_policy.max_unhealthy_instance_percent
    max_unhealthy_upgraded_instance_percent = var.rolling_upgrade_policy.max_unhealthy_upgraded_instance_percent
    pause_time_between_batches              = var.rolling_upgrade_policy.pause_time_between_batches
  }

  automatic_instance_repair {
    enabled      = var.automatic_instance_repair
    grace_period = var.health_grace_period
  }

  # In-guest readiness probe against the loopback admin listener (GET /health returns 503 while
  # starting, draining or DP-stale; catalog edge.yaml health.readiness).
  extension {
    name                       = "ApplicationHealthLinux"
    publisher                  = "Microsoft.ManagedServices"
    type                       = "ApplicationHealthLinux"
    type_handler_version       = "2.0"
    auto_upgrade_minor_version = true
    settings = jsonencode({
      protocol          = var.health_probe.protocol
      port              = var.health_probe.port
      requestPath       = var.health_probe.path
      intervalInSeconds = 5
      numberOfProbes    = 2
    })
  }

  boot_diagnostics {}

  scale_in {
    rule = "Default"
  }

  depends_on = [
    azurerm_role_assignment.secret,
    azurerm_role_assignment.vault,
    azurerm_lb_rule.http,
    azurerm_lb_rule.https,
    azurerm_lb_rule.http3,
  ]

  lifecycle {
    precondition {
      condition     = length(var.edge_secrets) == 0 || var.key_vault_id != null
      error_message = "key_vault_id is required when edge_secrets is not empty."
    }
    precondition {
      condition     = var.mode != "database" || (contains(keys(var.edge_secrets), "FERRUM_DB_URL") && contains(keys(var.edge_secrets), "FERRUM_ADMIN_JWT_SECRET"))
      error_message = "database mode needs FERRUM_DB_URL and FERRUM_ADMIN_JWT_SECRET in edge_secrets (catalog edge.yaml runtime.secrets)."
    }
    precondition {
      condition     = var.mode != "dp" || (contains(keys(var.edge_secrets), "FERRUM_ADMIN_JWT_SECRET") && contains(keys(var.edge_secrets), "FERRUM_CP_DP_GRPC_JWT_SECRET") && contains(keys(var.edge_env), "FERRUM_DP_CP_GRPC_URLS"))
      error_message = "dp mode needs FERRUM_ADMIN_JWT_SECRET and FERRUM_CP_DP_GRPC_JWT_SECRET in edge_secrets and FERRUM_DP_CP_GRPC_URLS in edge_env."
    }
    precondition {
      condition     = var.enable_http_listener || var.enable_https_listener
      error_message = "Enable at least one of enable_http_listener and enable_https_listener."
    }
    precondition {
      condition     = !var.enable_https_listener || var.mode == "dp" || local.has_frontend_tls
      error_message = "enable_https_listener needs frontend TLS: FERRUM_FRONTEND_TLS_CERT_(PATH|SOURCE) and FERRUM_FRONTEND_TLS_KEY_(PATH|SOURCE) in edge_secrets or edge_env (not checked in dp mode). Edge binds the HTTPS port only with a cert and key (docs/configuration.md:12-13); otherwise set enable_https_listener = false."
    }
    precondition {
      condition     = !var.enable_http3 || var.enable_https_listener
      error_message = "enable_http3 requires enable_https_listener (QUIC runs on the HTTPS port, docs/http3.md:32-50)."
    }
    precondition {
      condition     = !var.enable_http3 || local.has_frontend_tls
      error_message = "enable_http3 needs frontend TLS material: FERRUM_FRONTEND_TLS_CERT_(PATH|SOURCE) and FERRUM_FRONTEND_TLS_KEY_(PATH|SOURCE) in edge_secrets or edge_env (docs/http3.md:47-50)."
    }
    precondition {
      condition     = length(data.cloudinit_config.edge.rendered) <= 87380
      error_message = "custom data exceeds Azure's 64 KiB limit; move the file-mode resources document out of cloud-init."
    }
  }
}

# Snapshot of instance addresses for the Ansible verify/upgrade playbooks. Autoscaled fleets
# should use the azure.azcollection.azure_rm dynamic inventory filtered by the stack tags.
data "azurerm_virtual_machine_scale_set" "edge" {
  name                = azurerm_linux_virtual_machine_scale_set.edge.name
  resource_group_name = var.resource_group_name
}
