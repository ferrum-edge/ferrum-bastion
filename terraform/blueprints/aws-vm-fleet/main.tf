# Blueprint: Ferrum Edge on an EC2 Auto Scaling group behind an NLB, optionally with RDS for
# PostgreSQL and Route 53 alias records. Brownfield first: pass vpc_id/subnet IDs to reuse a network,
# database_url_secret_arn to reuse a database, route53_zone_id to reuse a zone.

locals {
  name = coalesce(var.name, "${var.stack_name}-${var.environment}")

  # Ownership tags (render contract section 7): enforced keys win over caller-supplied labels.
  labels = merge(var.labels, {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = var.stack_name
    "bastion-environment" = var.environment
  }, var.target_name == null ? {} : { "bastion-target" = var.target_name })

  lb_subnet_ids   = var.lb_internal ? module.network.private_subnet_ids : module.network.public_subnet_ids
  lb_subnet_cidrs = var.lb_internal ? module.network.private_subnet_cidrs : module.network.public_subnet_cidrs

  database_url_secret_arn = var.create_database ? module.database[0].database_url_secret_arn : var.database_url_secret_arn
  wire_database           = var.edge_mode == "database" && (var.create_database || var.database_url_secret_arn != null)

  user_sets_db_url = length([for k in keys(var.edge_secret_env) : k if startswith(k, "FERRUM_DB_URL_")]) > 0

  database_secret_env = local.wire_database && !local.user_sets_db_url ? { FERRUM_DB_URL_AWS = local.database_url_secret_arn } : {}

  database_env = local.wire_database ? merge(
    { FERRUM_DB_TYPE = var.database_type },
    var.database_ca_bundle_secret_arn != null ? {
      FERRUM_DB_TLS_MODE           = "verify-full"
      FERRUM_DB_TLS_CA_CERT_SOURCE = "aws://${var.database_ca_bundle_secret_arn}"
      } : {
      FERRUM_DB_TLS_MODE = "require"
    },
  ) : {}

  # Caller settings win over the blueprint's database defaults.
  edge_env        = merge(local.database_env, var.edge_env)
  edge_secret_env = merge(local.database_secret_env, var.edge_secret_env)

  # Keep secret_arns length known at plan time even when module.database[0].database_url_secret_arn
  # is not yet created (avoid compact/distinct over unknown ARNs, which would make IAM policy count unknown).
  secret_arns = concat(
    distinct(compact(var.secret_arns)),
    local.wire_database && !local.user_sets_db_url ? [local.database_url_secret_arn] : [],
    local.wire_database && var.database_ca_bundle_secret_arn != null && !contains(var.secret_arns, var.database_ca_bundle_secret_arn) ? [var.database_ca_bundle_secret_arn] : [],
  )
}

module "network" {
  source = "../../modules/aws/network-lookup-or-create"

  name                  = local.name
  tags                  = local.labels
  vpc_id                = var.vpc_id
  private_subnet_ids    = var.private_subnet_ids
  public_subnet_ids     = var.public_subnet_ids
  cidr_block            = var.vpc_cidr_block
  az_count              = var.az_count
  availability_zones    = var.availability_zones
  create_public_subnets = !var.lb_internal || var.nat_gateway_mode != "none"
  nat_gateway_mode      = var.nat_gateway_mode
  create_vpc_endpoints  = var.create_vpc_endpoints
  flow_logs_enabled     = var.flow_logs_enabled
}

module "database" {
  source = "../../modules/aws/rds-postgres"
  count  = var.create_database ? 1 : 0

  name                         = "${local.name}-edge"
  tags                         = local.labels
  vpc_id                       = module.network.vpc_id
  subnet_ids                   = module.network.private_subnet_ids
  allowed_security_group_ids   = [module.fleet.security_group_ids.fleet]
  engine_version               = var.database_engine_version
  instance_class               = var.database_instance_class
  multi_az                     = var.database_multi_az
  deletion_protection          = var.database_deletion_protection
  backup_retention_period      = var.database_backup_retention_period
  performance_insights_enabled = var.database_performance_insights_enabled
}

module "fleet" {
  source = "../../modules/aws/edge-vm-fleet"

  name        = local.name
  stack_name  = var.stack_name
  environment = var.environment
  tags        = local.labels

  vpc_id              = module.network.vpc_id
  instance_subnet_ids = module.network.private_subnet_ids
  lb_subnet_ids       = local.lb_subnet_ids
  lb_subnet_cidrs     = local.lb_subnet_cidrs
  lb_internal         = var.lb_internal

  proxy_ingress_cidrs   = var.proxy_ingress_cidrs
  admin_ingress_cidrs   = var.admin_ingress_cidrs
  health_check_mode     = var.health_check_mode
  http_port             = var.http_port
  https_port            = var.https_port
  enable_http_listener  = var.enable_http_listener
  enable_https_listener = var.enable_https_listener
  enable_http3          = var.enable_http3
  proxy_protocol_v2     = var.proxy_protocol_v2

  instance_type          = var.instance_type
  ami_id                 = var.ami_id
  min_size               = var.min_size
  max_size               = var.max_size
  desired_capacity       = var.desired_capacity
  cpu_target_utilization = var.cpu_target_utilization
  root_volume_size_gb    = var.root_volume_size_gb
  ebs_kms_key_arn        = var.ebs_kms_key_arn

  secret_arns         = local.secret_arns
  secret_kms_key_arns = var.secret_kms_key_arns

  ferrum_edge_version = var.ferrum_edge_version
  binary_sha256       = var.ferrum_edge_binary_sha256
  binary_url_base     = var.binary_url_base
  mode                = var.edge_mode
  namespace           = var.ferrum_namespace
  edge_env            = local.edge_env
  edge_secret_env     = local.edge_secret_env
  resources_yaml      = var.resources_yaml
  lock_digest         = var.lock_digest
}

module "dns" {
  source = "../../modules/aws/dns"
  count  = length(var.dns_record_names) > 0 ? 1 : 0

  zone_id               = var.route53_zone_id
  zone_name             = var.route53_zone_name
  record_names          = var.dns_record_names
  alias_target_dns_name = module.fleet.lb_dns_name
  alias_target_zone_id  = module.fleet.lb_zone_id
}

check "blueprint_inputs" {
  assert {
    condition     = var.lb_internal || length(module.network.public_subnet_ids) > 0
    error_message = "An internet-facing NLB (lb_internal = false) needs public subnets: pass public_subnet_ids or let the blueprint create a VPC."
  }

  assert {
    condition     = !var.create_database || var.edge_mode == "database"
    error_message = "create_database is only meaningful with edge_mode = \"database\"."
  }
}
