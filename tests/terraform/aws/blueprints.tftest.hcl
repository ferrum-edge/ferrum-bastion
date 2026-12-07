# terraform/blueprints/aws-vm-fleet and aws-rds-postgres with a mocked aws provider.
# "apply" runs are mocked: no credentials, no API calls; computed values come from the defaults below.

mock_provider "aws" {
  mock_data "aws_region" {
    defaults = { region = "eu-west-1", name = "eu-west-1" }
  }
  mock_data "aws_partition" {
    defaults = { partition = "aws", dns_suffix = "amazonaws.com" }
  }
  mock_data "aws_availability_zones" {
    defaults = { names = ["eu-west-1a", "eu-west-1b", "eu-west-1c"] }
  }
  mock_data "aws_vpc" {
    defaults = { cidr_block = "10.0.0.0/16" }
  }
  mock_data "aws_subnet" {
    defaults = { vpc_id = "vpc-0123456789abcdef0", cidr_block = "10.0.1.0/24" }
  }
  mock_data "aws_ec2_instance_type" {
    defaults = { supported_architectures = ["arm64"] }
  }
  mock_data "aws_ssm_parameter" {
    defaults = { insecure_value = "ami-0123456789abcdef0" }
  }
  mock_data "aws_iam_policy_document" {
    defaults = { json = "{\"Version\":\"2012-10-17\",\"Statement\":[]}" }
  }
  mock_data "aws_instances" {
    defaults = { ids = ["i-0aaaaaaaaaaaaaaa1", "i-0aaaaaaaaaaaaaaa2"], private_ips = ["10.0.1.10", "10.0.1.11"] }
  }
  mock_data "aws_route53_zone" {
    defaults = { zone_id = "Z0123456789ABCDEFGHIJ" }
  }
  mock_resource "aws_vpc" {
    defaults = { id = "vpc-0fffffffffffffff0" }
  }
  mock_resource "aws_cloudwatch_log_group" {
    defaults = { arn = "arn:aws:logs:eu-west-1:111122223333:log-group:/ferrum-bastion/demo-prod/vpc-flow-logs" }
  }
  mock_resource "aws_lb" {
    defaults = {
      arn      = "arn:aws:elasticloadbalancing:eu-west-1:111122223333:loadbalancer/net/demo-prod-nlb/0123456789abcdef"
      dns_name = "demo-prod-nlb-0123456789.elb.eu-west-1.amazonaws.com"
      zone_id  = "Z2IFOLAFXWLO4F"
    }
  }
  mock_resource "aws_lb_target_group" {
    defaults = { arn = "arn:aws:elasticloadbalancing:eu-west-1:111122223333:targetgroup/demo-prod/0123456789abcdef" }
  }
  mock_resource "aws_iam_instance_profile" {
    defaults = { arn = "arn:aws:iam::111122223333:instance-profile/demo-prod-edge-0001" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:iam::111122223333:role/demo-prod-0001" }
  }
  mock_resource "aws_launch_template" {
    defaults = { id = "lt-0123456789abcdef0", latest_version = 1 }
  }
  mock_resource "aws_security_group" {
    defaults = { id = "sg-0123456789abcdef0" }
  }
  mock_resource "aws_db_instance" {
    defaults = {
      address = "demo-prod-edge.abcdefghijkl.eu-west-1.rds.amazonaws.com"
      master_user_secret = [{
        secret_arn    = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:rds!db-0123-AbCdEf"
        kms_key_id    = "arn:aws:kms:eu-west-1:111122223333:key/0000"
        secret_status = "active"
      }]
    }
  }
  mock_resource "aws_secretsmanager_secret" {
    defaults = { arn = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:demo-prod-edge/ferrum-edge/db-url-AbCdEf" }
  }
  mock_resource "aws_route53_record" {
    defaults = { fqdn = "api.example.com" }
  }
}

variables {
  stack_name          = "demo"
  environment         = "prod"
  region              = "eu-west-1"
  ferrum_edge_version = "1.0.1"
  ferrum_edge_binary_sha256 = {
    x86_64  = "42864952129a03bb56ad6310cac76f7bc4e7e9ededf16dae439c8ea86c318cd6"
    aarch64 = "cb30b6188962f6f6936fe9bd49be3105110a1d71189119b1ae09b8a5c2a29a28"
  }
  vpc_id                = "vpc-0123456789abcdef0"
  private_subnet_ids    = ["subnet-0aaaaaaaaaaaaaaa1", "subnet-0aaaaaaaaaaaaaaa2"]
  proxy_ingress_cidrs   = ["10.0.0.0/8"]
  enable_https_listener = false
}

run "vm_fleet_existing_network_file_mode" {
  command = apply

  module {
    source = "../../../terraform/blueprints/aws-vm-fleet"
  }

  variables {
    labels      = { "managed-by" = "someone-else", "bastion-target" = "other", team = "edge" }
    target_name = "eu-west-1"
  }

  assert {
    condition     = output.network_created == false && output.vpc_id == "vpc-0123456789abcdef0"
    error_message = "an existing VPC must be referenced, not created"
  }

  assert {
    condition = (
      output.labels["managed-by"] == "ferrum-bastion" &&
      output.labels["bastion-stack"] == "demo" &&
      output.labels["bastion-environment"] == "prod" &&
      output.labels["bastion-target"] == "eu-west-1" &&
      output.labels["team"] == "edge"
    )
    error_message = "ownership tags (the target's included) are enforced and caller labels kept"
  }

  assert {
    condition     = output.gateway_endpoints == [{ name = "http", address = "demo-prod-nlb-0123456789.elb.eu-west-1.amazonaws.com", port = 80, protocol = "tcp" }]
    error_message = "gateway_endpoints must follow the render contract shape"
  }

  assert {
    condition     = keys(output.ansible_inventory) == ["ferrum_edge"] && tolist(output.ansible_inventory.ferrum_edge) == tolist(["i-0aaaaaaaaaaaaaaa1", "i-0aaaaaaaaaaaaaaa2"])
    error_message = "ansible_inventory must map ferrum_edge to instance IDs"
  }

  assert {
    condition     = output.database_url_secret_ref == null
    error_message = "no database, no reference"
  }
}

run "vm_fleet_creates_database_and_wires_url_reference" {
  command = apply

  module {
    source = "../../../terraform/blueprints/aws-vm-fleet"
  }

  variables {
    edge_mode       = "database"
    create_database = true
    edge_secret_env = { FERRUM_ADMIN_JWT_SECRET_AWS = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/admin-jwt-AbCdEf" }
    secret_arns     = ["arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/admin-jwt-AbCdEf"]
  }

  assert {
    condition     = output.database_url_secret_ref == "arn:aws:secretsmanager:eu-west-1:111122223333:secret:demo-prod-edge/ferrum-edge/db-url-AbCdEf"
    error_message = "database_url_secret_ref must be the URL secret ARN (reference, not value)"
  }

  assert {
    condition     = output.edge_env["FERRUM_DB_TYPE"] == "postgres" && output.edge_env["FERRUM_DB_TLS_MODE"] == "require"
    error_message = "database mode must get FERRUM_DB_TYPE and a TLS mode"
  }

  assert {
    condition     = output.database_master_user_secret_arn == "arn:aws:secretsmanager:eu-west-1:111122223333:secret:rds!db-0123-AbCdEf"
    error_message = "the RDS-managed master secret must be reported"
  }
}

run "vm_fleet_dp_mode_inventory_and_dns" {
  command = apply

  module {
    source = "../../../terraform/blueprints/aws-vm-fleet"
  }

  variables {
    edge_mode         = "dp"
    edge_env          = { FERRUM_DP_CP_GRPC_URLS = "https://cp.internal.example.com:50051" }
    edge_secret_env   = { FERRUM_ADMIN_JWT_SECRET_AWS = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/admin-jwt-AbCdEf", FERRUM_CP_DP_GRPC_JWT_SECRET_AWS = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/cpdp-jwt-AbCdEf" }
    secret_arns       = ["arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/admin-jwt-AbCdEf", "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/cpdp-jwt-AbCdEf"]
    route53_zone_name = "example.com"
    dns_record_names  = ["api"]
  }

  assert {
    condition     = keys(output.ansible_inventory) == ["ferrum_dp", "ferrum_edge"]
    error_message = "dp fleets are listed in ferrum_edge and ferrum_dp"
  }

  assert {
    condition     = output.gateway_endpoints[0].address == "api.example.com"
    error_message = "with DNS records the endpoint address is the record FQDN"
  }
}

run "vm_fleet_greenfield_network_plans" {
  command = plan

  module {
    source = "../../../terraform/blueprints/aws-vm-fleet"
  }

  variables {
    vpc_id             = null
    private_subnet_ids = []
  }

  assert {
    condition     = output.network_created == true
    error_message = "without vpc_id the blueprint creates the network"
  }
}

run "rds_blueprint_for_existing_eks" {
  command = apply

  module {
    source = "../../../terraform/blueprints/aws-rds-postgres"
  }

  variables {
    allowed_security_group_ids = ["sg-0e45000000000000a"]
  }

  assert {
    condition     = output.database_url_secret_ref == "arn:aws:secretsmanager:eu-west-1:111122223333:secret:demo-prod-edge/ferrum-edge/db-url-AbCdEf"
    error_message = "the URL secret reference must be an output"
  }

  assert {
    condition     = output.gateway_endpoints == [] && output.ansible_inventory == {}
    error_message = "no gateway or hosts in the database-only blueprint"
  }

  assert {
    condition     = output.labels["managed-by"] == "ferrum-bastion"
    error_message = "ownership tags expected"
  }
}

run "rds_blueprint_rejects_missing_vpc" {
  command = plan

  module {
    source = "../../../terraform/blueprints/aws-rds-postgres"
  }

  variables {
    vpc_id = "not-a-vpc"
  }

  expect_failures = [var.vpc_id]
}
