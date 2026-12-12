# Ferrum Edge on an EC2 Auto Scaling group behind a Network Load Balancer (TLS passthrough).
#
# Security decisions (README.md, docs/providers/aws.md):
# - IMDSv2 required (hop limit 1), encrypted gp3 root volume, no public IP, no SSH key, no SSH rule.
# - Session Manager through an inline policy with only the actions AWS documents for it
#   (not AmazonSSMManagedInstanceCore, which also grants ssm:GetParameter(s) on every parameter);
#   secretsmanager:GetSecretValue only on the declared secret ARNs, kms:Decrypt only on declared
#   CMKs and only via Secrets Manager.
# - Admin API stays on 127.0.0.1 by default; NLB health checks are TCP on the proxy ports.
#   health_check_mode = "admin-http" or admin_ingress_cidrs opt into a non-loopback admin bind
#   restricted by FERRUM_ADMIN_ALLOWED_CIDRS (docs/configuration.md:145-172) and security groups.
# - TLS (including client mTLS) terminates in Edge, so the NLB forwards TCP (and UDP for HTTP/3)
#   unmodified; ACM certificates cannot be used on this path.
# - No port translation: Edge listens on the public ports (http_port/https_port, default 80/443) and
#   every NLB listener forwards to the same target port. Edge advertises HTTP/3 as
#   Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>" (docs/http3.md:45-46), so a 443 -> 8443 mapping would
#   send QUIC clients to UDP 8443 on the NLB. edge-cloud-init lowers ip_unprivileged_port_start so the
#   unprivileged ferrum user can bind ports below 1024.

data "aws_region" "current" {}
data "aws_partition" "current" {}

data "aws_ec2_instance_type" "this" {
  instance_type = var.instance_type
}

data "aws_ssm_parameter" "al2023" {
  count = var.ami_id == null ? 1 : 0
  name  = "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-${local.arch}"
}

data "aws_subnet" "lb" {
  count = length(var.lb_subnet_cidrs) == 0 && (local.admin_health_check || var.proxy_protocol_v2) ? length(var.lb_subnet_ids) : 0
  id    = var.lb_subnet_ids[count.index]
}

locals {
  # AWS limits load balancer and target group names to 32 characters.
  short = length(var.name) <= 18 ? var.name : "${substr(var.name, 0, 11)}-${substr(sha1(var.name), 0, 6)}"

  region    = data.aws_region.current.region
  partition = data.aws_partition.current.partition

  arch        = contains(data.aws_ec2_instance_type.this.supported_architectures, "arm64") ? "arm64" : "x86_64"
  binary_arch = local.arch == "arm64" ? "aarch64" : "x86_64"
  ami_id      = var.ami_id != null ? var.ami_id : data.aws_ssm_parameter.al2023[0].insecure_value

  lb_subnet_cidrs = length(var.lb_subnet_cidrs) > 0 ? var.lb_subnet_cidrs : data.aws_subnet.lb[*].cidr_block

  # --- Admin exposure ----------------------------------------------------------------------------
  admin_health_check = var.health_check_mode == "admin-http"
  admin_exposed      = local.admin_health_check || length(var.admin_ingress_cidrs) > 0
  # Loopback stays allowed: the allowlist is enforced at accept with no loopback exemption, so
  # omitting it would break the local `ferrum-edge health` probe (src/admin/mod.rs:1120-1131).
  admin_allowed_cidrs = distinct(concat(
    ["127.0.0.1/32"],
    local.admin_health_check ? local.lb_subnet_cidrs : [],
    var.admin_ingress_cidrs,
  ))

  # --- Listeners ---------------------------------------------------------------------------------
  https_protocol = var.enable_http3 ? "TCP_UDP" : "TCP"

  # Listener port == target port == Edge listener port (no translation; see the header).
  listener_ports = concat(
    var.enable_http_listener ? [{ key = "http-tcp", lb_port = var.http_port, target_port = var.http_port, protocol = "tcp" }] : [],
    var.enable_https_listener ? [{ key = "https-tcp", lb_port = var.https_port, target_port = var.https_port, protocol = "tcp" }] : [],
    var.enable_http3 && var.enable_https_listener ? [{ key = "https-udp", lb_port = var.https_port, target_port = var.https_port, protocol = "udp" }] : [],
  )

  # --- Edge settings this module owns ------------------------------------------------------------
  fleet_owned_keys = [
    "FERRUM_ADMIN_BIND_ADDRESS",
    "FERRUM_ADMIN_ALLOWED_CIDRS",
    "FERRUM_ALLOW_INSECURE_ADMIN_HTTP",
    "FERRUM_PROXY_HTTP_PORT",
    "FERRUM_PROXY_HTTPS_PORT",
    "FERRUM_PROXY_BIND_ADDRESS",
    "FERRUM_FRONTEND_PROXY_PROTOCOL_HTTP",
    "FERRUM_FRONTEND_PROXY_PROTOCOL_HTTPS",
    "FERRUM_FRONTEND_PROXY_PROTOCOL_TRUSTED_CIDRS",
  ]
  owned_key_conflicts = concat(
    [for k in keys(var.edge_env) : k if contains(local.fleet_owned_keys, k)],
    local.admin_health_check && contains(keys(var.edge_env), "FERRUM_ADMIN_HTTP_PORT") ? ["FERRUM_ADMIN_HTTP_PORT"] : [],
  )

  module_env = merge(
    {
      # Port 0 disables a listener (docs/configuration.md:12-13).
      FERRUM_PROXY_HTTP_PORT  = var.enable_http_listener ? tostring(var.http_port) : "0"
      FERRUM_PROXY_HTTPS_PORT = var.enable_https_listener ? tostring(var.https_port) : "0"
    },
    local.admin_exposed ? {
      FERRUM_ADMIN_BIND_ADDRESS  = "0.0.0.0"
      FERRUM_ADMIN_ALLOWED_CIDRS = join(",", local.admin_allowed_cidrs)
    } : {},
    var.proxy_protocol_v2 ? merge(
      { FERRUM_FRONTEND_PROXY_PROTOCOL_TRUSTED_CIDRS = join(",", local.lb_subnet_cidrs) },
      var.enable_http_listener ? { FERRUM_FRONTEND_PROXY_PROTOCOL_HTTP = "v2" } : {},
      var.enable_https_listener ? { FERRUM_FRONTEND_PROXY_PROTOCOL_HTTPS = "v2" } : {},
    ) : {},
  )

  # AWS_REGION (read by Edge's AWS SDK credential/region chain, FEATURES.md "Backend Authentication")
  # defaults to the fleet's region; edge_env may override it for secrets held in another region.
  edge_env = merge({ AWS_REGION = local.region }, var.edge_env, local.module_env)

  # --- Frontend TLS presence (the HTTPS port is bound only with a frontend cert and key, docs/configuration.md:127-141)
  setting_names  = keys(merge(var.edge_env, var.edge_secret_env))
  tls_cert_given = length([for k in local.setting_names : k if startswith(k, "FERRUM_FRONTEND_TLS_CERT_")]) > 0
  tls_key_given  = length([for k in local.setting_names : k if startswith(k, "FERRUM_FRONTEND_TLS_KEY_")]) > 0

  # --- Secrets Manager references vs the IAM grant -----------------------------------------------
  aws_references = concat(
    [for k, v in var.edge_secret_env : split("#", v)[0] if endswith(k, "_AWS")],
    [for k, v in var.edge_env : split("#", split("?", trimprefix(v, "aws://"))[0])[0] if startswith(v, "aws://")],
  )
  unlisted_secret_arns = [for r in local.aws_references : r if startswith(r, "arn:") && !contains(var.secret_arns, r)]
  name_references      = [for r in local.aws_references : r if !startswith(r, "arn:")]

  target_group_arns = concat(aws_lb_target_group.http[*].arn, aws_lb_target_group.https[*].arn)

  # Ports Edge binds on the host (edge-cloud-init reads them from the env it writes); proxy ports must
  # not collide with each other or with the admin listeners (Edge refuses overlapping binds,
  # docs/configuration.md:12-16).
  bound_ports = [for p in values({ for k, v in module.cloud_init.listener_ports : k => v if k != "unprivileged_port_start" }) : p if p > 0]

  instance_tags = merge(var.tags, { Name = var.name })
}

module "cloud_init" {
  source = "../../common/edge-cloud-init"

  ferrum_edge_version = var.ferrum_edge_version
  binary_url_base     = var.binary_url_base
  binary_sha256       = var.binary_sha256
  mode                = var.mode
  namespace           = var.namespace
  env                 = local.edge_env
  secret_env          = var.edge_secret_env
  resources_yaml      = var.resources_yaml
  enable_http3        = var.enable_http3
  stack_name          = var.stack_name
  environment         = var.environment
  lock_digest         = var.lock_digest
}

# =============================================================================================
# Security groups
# =============================================================================================

resource "aws_security_group" "lb" {
  name        = "${var.name}-nlb"
  description = "Ferrum Edge NLB: client CIDRs to the proxy listeners"
  vpc_id      = var.vpc_id
  tags        = merge(var.tags, { Name = "${var.name}-nlb" })

  lifecycle {
    create_before_destroy = true
  }
}

resource "aws_security_group" "fleet" {
  name        = "${var.name}-fleet"
  description = "Ferrum Edge instances: proxy ports from clients and the NLB"
  vpc_id      = var.vpc_id
  tags        = merge(var.tags, { Name = "${var.name}-fleet" })

  lifecycle {
    create_before_destroy = true
  }
}

# Admin API (9000/9443) and SSH. Holds no rules unless admin_ingress_cidrs / ssh_ingress_cidrs are set.
resource "aws_security_group" "admin" {
  name        = "${var.name}-admin"
  description = "Ferrum Edge admin API and SSH from operator CIDRs only (empty by default)"
  vpc_id      = var.vpc_id
  tags        = merge(var.tags, { Name = "${var.name}-admin" })

  lifecycle {
    create_before_destroy = true
  }
}

resource "aws_vpc_security_group_ingress_rule" "lb_clients" {
  for_each = {
    for pair in setproduct(local.listener_ports, var.proxy_ingress_cidrs) :
    "${pair[0].key}-${pair[1]}" => { port = pair[0].lb_port, protocol = pair[0].protocol, cidr = pair[1] }
  }

  security_group_id = aws_security_group.lb.id
  description       = "Clients to NLB ${upper(each.value.protocol)} ${each.value.port}"
  ip_protocol       = each.value.protocol
  from_port         = each.value.port
  to_port           = each.value.port
  cidr_ipv4         = each.value.cidr
  tags              = var.tags
}

resource "aws_vpc_security_group_egress_rule" "lb_to_fleet" {
  for_each = merge(
    { for p in local.listener_ports : p.key => { port = p.target_port, protocol = p.protocol } },
    local.admin_health_check ? { "health-admin" = { port = 9000, protocol = "tcp" } } : {},
  )

  security_group_id            = aws_security_group.lb.id
  description                  = "NLB to Edge ${upper(each.value.protocol)} ${each.value.port}"
  ip_protocol                  = each.value.protocol
  from_port                    = each.value.port
  to_port                      = each.value.port
  referenced_security_group_id = aws_security_group.fleet.id
  tags                         = var.tags
}

# NLB instance targets preserve the client source IP, so the instance security group must admit
# the client CIDRs themselves on the target ports.
resource "aws_vpc_security_group_ingress_rule" "fleet_clients" {
  for_each = {
    for pair in setproduct(local.listener_ports, var.proxy_ingress_cidrs) :
    "${pair[0].key}-${pair[1]}" => { port = pair[0].target_port, protocol = pair[0].protocol, cidr = pair[1] }
  }

  security_group_id = aws_security_group.fleet.id
  description       = "Clients (source IP preserved by NLB) to Edge ${upper(each.value.protocol)} ${each.value.port}"
  ip_protocol       = each.value.protocol
  from_port         = each.value.port
  to_port           = each.value.port
  cidr_ipv4         = each.value.cidr
  tags              = var.tags
}

# NLB nodes (health checks and, with PROXY protocol, proxied flows) to the target ports.
resource "aws_vpc_security_group_ingress_rule" "fleet_from_lb" {
  for_each = { for p in local.listener_ports : p.key => { port = p.target_port, protocol = p.protocol } }

  security_group_id            = aws_security_group.fleet.id
  description                  = "NLB to Edge ${upper(each.value.protocol)} ${each.value.port}"
  ip_protocol                  = each.value.protocol
  from_port                    = each.value.port
  to_port                      = each.value.port
  referenced_security_group_id = aws_security_group.lb.id
  tags                         = var.tags
}

# health_check_mode = "admin-http" only: NLB health checks to the admin HTTP port.
resource "aws_vpc_security_group_ingress_rule" "fleet_health_admin" {
  count = local.admin_health_check ? 1 : 0

  security_group_id            = aws_security_group.fleet.id
  description                  = "NLB health checks to Edge admin /health (TCP 9000)"
  ip_protocol                  = "tcp"
  from_port                    = 9000
  to_port                      = 9000
  referenced_security_group_id = aws_security_group.lb.id
  tags                         = var.tags
}

# A gateway proxies to operator-defined upstreams on arbitrary ports and downloads its release over
# HTTPS; egress is narrowed with egress_cidrs (for example VPC CIDR + VPC endpoints + a binary mirror).
#trivy:ignore:AWS-0104
resource "aws_vpc_security_group_egress_rule" "fleet" {
  for_each = toset(var.egress_cidrs)

  security_group_id = aws_security_group.fleet.id
  description       = "Edge to upstreams, release download, AWS APIs"
  # checkov:skip=CKV_AWS_382: A gateway proxies to operator-defined upstreams on arbitrary ports; egress is narrowed through egress_cidrs.
  ip_protocol = "-1"
  cidr_ipv4   = each.value
  tags        = var.tags
}

resource "aws_vpc_security_group_ingress_rule" "admin" {
  for_each = {
    for pair in setproduct([9000, 9443], var.admin_ingress_cidrs) :
    "${pair[0]}-${pair[1]}" => { port = pair[0], cidr = pair[1] }
  }

  security_group_id = aws_security_group.admin.id
  description       = "Operators to Edge admin API ${each.value.port}"
  ip_protocol       = "tcp"
  from_port         = each.value.port
  to_port           = each.value.port
  cidr_ipv4         = each.value.cidr
  tags              = var.tags
}

resource "aws_vpc_security_group_ingress_rule" "ssh" {
  for_each = toset(var.ssh_ingress_cidrs)

  security_group_id = aws_security_group.admin.id
  description       = "Operators to SSH"
  ip_protocol       = "tcp"
  from_port         = 22
  to_port           = 22
  cidr_ipv4         = each.value
  tags              = var.tags
}

# =============================================================================================
# IAM: instance role with Session Manager and read access to the declared secrets only
# =============================================================================================

data "aws_iam_policy_document" "assume" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["ec2.${data.aws_partition.current.dns_suffix}"]
    }
  }
}

resource "aws_iam_role" "instance" {
  name_prefix          = "${local.short}-edge-"
  description          = "Ferrum Edge instances (${var.name})"
  assume_role_policy   = data.aws_iam_policy_document.assume.json
  permissions_boundary = var.iam_permissions_boundary_arn
  tags                 = var.tags
}

# Minimal Session Manager instance permissions, as documented by AWS ("Create a custom IAM role for
# Session Manager", minimal permissions policy): the SSM Agent heartbeat plus the ssmmessages
# session channels. No ec2messages (SSM Agent 3.3.40.0+ uses ssmmessages; Regions launched since
# 2024 support only ssmmessages), no ssm:GetParameter(s), no State Manager or Run Command document
# access. ssmmessages actions take no resource-level restriction, hence "*".
data "aws_iam_policy_document" "ssm" {
  # checkov:skip=CKV_AWS_111: AWS's documented minimal Session Manager policy; ssmmessages actions take no resource-level restriction.
  # checkov:skip=CKV_AWS_356: Same reason: "*" is the only resource these Session Manager actions accept.
  count = var.enable_ssm ? 1 : 0

  statement {
    sid = "SessionManagerOnly"
    actions = [
      "ssm:UpdateInstanceInformation",
      "ssmmessages:CreateControlChannel",
      "ssmmessages:CreateDataChannel",
      "ssmmessages:OpenControlChannel",
      "ssmmessages:OpenDataChannel",
    ]
    resources = ["*"]
  }
}

resource "aws_iam_role_policy" "ssm" {
  count  = var.enable_ssm ? 1 : 0
  name   = "ferrum-edge-session-manager"
  role   = aws_iam_role.instance.id
  policy = data.aws_iam_policy_document.ssm[0].json
}

resource "aws_iam_role_policy_attachment" "additional" {
  for_each   = toset(var.additional_iam_policy_arns)
  role       = aws_iam_role.instance.name
  policy_arn = each.value
}

data "aws_iam_policy_document" "secrets" {
  count = length(var.secret_arns) > 0 ? 1 : 0

  statement {
    sid       = "ReadDeclaredSecrets"
    actions   = ["secretsmanager:GetSecretValue"]
    resources = var.secret_arns
  }

  dynamic "statement" {
    for_each = length(var.secret_kms_key_arns) > 0 ? [1] : []
    content {
      sid       = "DecryptDeclaredSecretsViaSecretsManager"
      actions   = ["kms:Decrypt"]
      resources = var.secret_kms_key_arns
      condition {
        test     = "StringEquals"
        variable = "kms:ViaService"
        values   = ["secretsmanager.${local.region}.${data.aws_partition.current.dns_suffix}"]
      }
    }
  }
}

resource "aws_iam_role_policy" "secrets" {
  count  = length(var.secret_arns) > 0 ? 1 : 0
  name   = "ferrum-edge-read-secrets"
  role   = aws_iam_role.instance.id
  policy = data.aws_iam_policy_document.secrets[0].json
}

resource "aws_iam_instance_profile" "instance" {
  name_prefix = "${local.short}-edge-"
  role        = aws_iam_role.instance.name
  tags        = var.tags
}

# =============================================================================================
# Launch template and Auto Scaling group
# =============================================================================================

resource "aws_launch_template" "this" {
  name_prefix            = "${var.name}-"
  description            = "Ferrum Edge ${var.ferrum_edge_version} (${var.mode})"
  image_id               = local.ami_id
  instance_type          = var.instance_type
  key_name               = var.key_name
  ebs_optimized          = true
  update_default_version = true
  user_data              = module.cloud_init.user_data_base64gzip

  iam_instance_profile {
    arn = aws_iam_instance_profile.instance.arn
  }

  metadata_options {
    http_endpoint               = "enabled"
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
    instance_metadata_tags      = "disabled"
  }

  monitoring {
    enabled = var.detailed_monitoring
  }

  network_interfaces {
    device_index                = 0
    associate_public_ip_address = var.associate_public_ip_address
    delete_on_termination       = true
    security_groups             = [aws_security_group.fleet.id, aws_security_group.admin.id]
  }

  block_device_mappings {
    device_name = var.root_device_name

    ebs {
      volume_type           = "gp3"
      volume_size           = var.root_volume_size_gb
      encrypted             = true
      kms_key_id            = var.ebs_kms_key_arn
      delete_on_termination = true
    }
  }

  dynamic "tag_specifications" {
    for_each = ["instance", "volume", "network-interface"]
    content {
      resource_type = tag_specifications.value
      tags          = local.instance_tags
    }
  }

  tags = var.tags

  lifecycle {
    precondition {
      condition     = length(module.cloud_init.missing_required_settings) == 0
      error_message = "Mode ${var.mode} cannot start without: ${join("; ", module.cloud_init.missing_required_settings)}. Autoscaled instances have no other delivery path."
    }
    precondition {
      condition     = var.enable_http_listener || var.enable_https_listener
      error_message = "Enable at least one of enable_http_listener and enable_https_listener."
    }
    precondition {
      condition     = !var.enable_https_listener || var.mode == "dp" || (local.tls_cert_given && local.tls_key_given)
      error_message = "enable_https_listener needs frontend TLS: set FERRUM_FRONTEND_TLS_CERT_SOURCE/KEY_SOURCE (e.g. aws:// sources) in edge_env or a _AWS reference in edge_secret_env. Edge binds the HTTPS port only with a cert and key."
    }
    precondition {
      condition     = length(distinct(local.bound_ports)) == length(local.bound_ports)
      error_message = "http_port, https_port and the admin ports (FERRUM_ADMIN_HTTP_PORT/FERRUM_ADMIN_HTTPS_PORT, default 9000/9443) must all differ."
    }
    precondition {
      condition     = !var.enable_http3 || var.enable_https_listener
      error_message = "enable_http3 requires enable_https_listener (QUIC runs on the HTTPS port, docs/http3.md:32-50)."
    }
    precondition {
      condition     = !(var.proxy_protocol_v2 && var.enable_http3)
      error_message = "proxy_protocol_v2 cannot be combined with enable_http3: QUIC has no PROXY carriage (docs/client_ip_resolution.md). Instance targets already preserve client IPs."
    }
    precondition {
      condition     = !var.proxy_protocol_v2 || length(local.lb_subnet_cidrs) > 0
      error_message = "proxy_protocol_v2 requires non-empty lb_subnet_cidrs (resolved from lb_subnet_ids or passed via lb_subnet_cidrs) for FERRUM_FRONTEND_PROXY_PROTOCOL_TRUSTED_CIDRS."
    }
    precondition {
      condition     = length(local.owned_key_conflicts) == 0
      error_message = "edge_env must not set ${join(", ", local.owned_key_conflicts)}; this module derives them from the listener, admin and PROXY protocol inputs."
    }
    precondition {
      condition     = length(local.unlisted_secret_arns) == 0
      error_message = "Secrets referenced by ARN but missing from secret_arns (the instance role could not read them): ${join(", ", local.unlisted_secret_arns)}."
    }
    precondition {
      condition     = length(local.aws_references) == 0 || length(var.secret_arns) > 0
      error_message = "edge_secret_env/edge_env reference Secrets Manager but secret_arns is empty; list the secret ARNs so the instance role may read them."
    }
    precondition {
      condition     = contains(keys(var.binary_sha256), local.binary_arch)
      error_message = "binary_sha256 has no entry for ${local.binary_arch}, the architecture of ${var.instance_type}."
    }
    precondition {
      # EC2 limits user data to 16 KiB before base64; the document is gzip-compressed.
      condition     = length(module.cloud_init.user_data_base64gzip) <= 21844
      error_message = "Compressed user data exceeds the EC2 16 KiB limit; deliver a large resources_yaml another way (GitForgeOps, Ansible)."
    }
  }
}

resource "aws_autoscaling_group" "this" {
  name                      = var.name
  vpc_zone_identifier       = var.instance_subnet_ids
  min_size                  = var.min_size
  max_size                  = var.max_size
  desired_capacity          = var.cpu_target_utilization == null ? var.desired_capacity : null
  health_check_type         = var.asg_health_check_type
  health_check_grace_period = var.health_check_grace_period
  default_instance_warmup   = var.instance_warmup
  wait_for_capacity_timeout = var.wait_for_capacity_timeout
  target_group_arns         = local.target_group_arns
  termination_policies      = ["OldestLaunchTemplate", "OldestInstance"]
  enabled_metrics           = ["GroupDesiredCapacity", "GroupInServiceInstances", "GroupPendingInstances", "GroupTerminatingInstances", "GroupTotalInstances"]

  launch_template {
    id      = aws_launch_template.this.id
    version = aws_launch_template.this.latest_version
  }

  # Any launch template change (Edge version, settings, AMI) rolls the fleet: launch before
  # terminate, wait for NLB health, roll back on failure.
  instance_refresh {
    strategy = "Rolling"
    preferences {
      min_healthy_percentage = 100
      max_healthy_percentage = 200
      instance_warmup        = tostring(var.instance_warmup)
      auto_rollback          = true
    }
  }

  dynamic "tag" {
    for_each = local.instance_tags
    content {
      key                 = tag.key
      value               = tag.value
      propagate_at_launch = false # the launch template tags instances, volumes and ENIs
    }
  }

  lifecycle {
    precondition {
      condition     = var.min_size <= var.max_size && (var.cpu_target_utilization != null || (var.desired_capacity >= var.min_size && var.desired_capacity <= var.max_size))
      error_message = "Require min_size <= desired_capacity <= max_size."
    }
  }
}

resource "aws_autoscaling_policy" "cpu" {
  count                  = var.cpu_target_utilization == null ? 0 : 1
  name                   = "${var.name}-cpu-target"
  autoscaling_group_name = aws_autoscaling_group.this.name
  policy_type            = "TargetTrackingScaling"

  target_tracking_configuration {
    target_value = var.cpu_target_utilization
    predefined_metric_specification {
      predefined_metric_type = "ASGAverageCPUUtilization"
    }
  }
}

# =============================================================================================
# Network Load Balancer (TLS passthrough; TCP_UDP on https_port when HTTP/3 is enabled)
# =============================================================================================

resource "aws_lb" "this" {
  name               = "${local.short}-nlb"
  load_balancer_type = "network"
  internal           = var.lb_internal
  subnets            = var.lb_subnet_ids
  security_groups    = [aws_security_group.lb.id]
  ip_address_type    = "ipv4"
  # checkov:skip=CKV_AWS_91: NLB access logs cover TLS listeners only; this NLB forwards TCP/UDP to Edge, which logs requests itself.
  # checkov:skip=CKV2_AWS_20: Not an ALB: this NLB passes TCP/UDP through to Edge (TLS, HTTP/3 and client mTLS terminate on Edge), so there is no HTTP layer to redirect on.
  # checkov:skip=CKV_AWS_150: Deletion protection is opt-in (lb_deletion_protection); the NLB holds no data and destroy is gated by ferrum-bastion confirmation (ADR-0005).
  enable_cross_zone_load_balancing = var.cross_zone_load_balancing
  enable_deletion_protection       = var.lb_deletion_protection
  tags                             = merge(var.tags, { Name = "${var.name}-nlb" })
}

resource "aws_lb_target_group" "http" {
  count = var.enable_http_listener ? 1 : 0

  name                   = "${local.short}-p${var.http_port}-tcp"
  port                   = var.http_port
  protocol               = "TCP"
  vpc_id                 = var.vpc_id
  target_type            = "instance"
  preserve_client_ip     = "true"
  proxy_protocol_v2      = var.proxy_protocol_v2
  deregistration_delay   = tostring(var.deregistration_delay)
  connection_termination = true

  health_check {
    enabled             = true
    protocol            = local.admin_health_check ? "HTTP" : "TCP"
    port                = local.admin_health_check ? "9000" : "traffic-port"
    path                = local.admin_health_check ? "/health" : null
    matcher             = local.admin_health_check ? "200" : null
    interval            = 10
    healthy_threshold   = 3
    unhealthy_threshold = 3
  }

  tags = merge(var.tags, { Name = "${var.name}-p${var.http_port}" })

  lifecycle {
    create_before_destroy = true
  }
}

resource "aws_lb_target_group" "https" {
  count = var.enable_https_listener ? 1 : 0

  # Port and protocol are part of the name so a change is replaced create-before-destroy.
  name                   = "${local.short}-p${var.https_port}-${var.enable_http3 ? "tcpudp" : "tcp"}"
  port                   = var.https_port
  protocol               = local.https_protocol
  vpc_id                 = var.vpc_id
  target_type            = "instance"
  preserve_client_ip     = "true"
  proxy_protocol_v2      = var.proxy_protocol_v2 && !var.enable_http3
  deregistration_delay   = tostring(var.deregistration_delay)
  connection_termination = true

  # QUIC must reach the replica that issued its Retry token; route by client address
  # (docs/http3.md:1644-1647). Source-IP stickiness keeps a client on one target.
  stickiness {
    type    = "source_ip"
    enabled = var.enable_http3
  }

  health_check {
    enabled             = true
    protocol            = local.admin_health_check ? "HTTP" : "TCP"
    port                = local.admin_health_check ? "9000" : "traffic-port"
    path                = local.admin_health_check ? "/health" : null
    matcher             = local.admin_health_check ? "200" : null
    interval            = 10
    healthy_threshold   = 3
    unhealthy_threshold = 3
  }

  tags = merge(var.tags, { Name = "${var.name}-p${var.https_port}" })

  lifecycle {
    create_before_destroy = true
  }
}

resource "aws_lb_listener" "http" {
  count = var.enable_http_listener ? 1 : 0

  load_balancer_arn = aws_lb.this.arn
  port              = var.http_port
  protocol          = "TCP"
  # checkov:skip=CKV_AWS_2: TCP passthrough to Edge's plaintext listener; HTTPS is served by Edge itself on https_port (TLS passthrough).
  tags = var.tags

  default_action {
    type             = "forward"
    target_group_arn = aws_lb_target_group.http[0].arn
  }
}

resource "aws_lb_listener" "https" {
  count = var.enable_https_listener ? 1 : 0

  load_balancer_arn = aws_lb.this.arn
  port              = var.https_port
  protocol          = local.https_protocol
  # checkov:skip=CKV_AWS_2: TLS (and QUIC) terminate in Edge to keep HTTP/3 and client mTLS; the NLB must pass TCP/UDP through.
  tags = var.tags

  default_action {
    type             = "forward"
    target_group_arn = aws_lb_target_group.https[0].arn
  }
}

# Instances currently in the group (for the Ansible inventory output). Re-read on every plan;
# membership changes with scaling and instance refresh.
data "aws_instances" "fleet" {
  instance_tags = {
    "aws:autoscaling:groupName" = aws_autoscaling_group.this.name
  }
  instance_state_names = ["running"]

  depends_on = [aws_autoscaling_group.this]
}

check "secret_references_by_name" {
  assert {
    condition     = length(local.name_references) == 0
    error_message = "Secrets Manager references by name (${join(", ", local.name_references)}) cannot be checked against secret_arns; prefer full ARNs so a missing IAM grant fails at plan time instead of at boot."
  }
}
