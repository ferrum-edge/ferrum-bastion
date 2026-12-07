# terraform/modules/aws/network-lookup-or-create with a mocked aws provider.

mock_provider "aws" {
  mock_data "aws_region" {
    defaults = { region = "eu-west-1", name = "eu-west-1" }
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
  mock_data "aws_iam_policy_document" {
    defaults = { json = "{\"Version\":\"2012-10-17\",\"Statement\":[]}" }
  }
  mock_resource "aws_vpc" {
    defaults = { id = "vpc-0fffffffffffffff0" }
  }
  mock_resource "aws_cloudwatch_log_group" {
    defaults = { arn = "arn:aws:logs:eu-west-1:111122223333:log-group:/ferrum-bastion/demo-prod/vpc-flow-logs" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:iam::111122223333:role/demo-prod-flowlogs" }
  }
}

variables {
  name = "demo-prod"
  tags = { "managed-by" = "ferrum-bastion", "bastion-stack" = "demo", "bastion-environment" = "prod" }
}

run "existing_vpc_creates_nothing" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  variables {
    vpc_id             = "vpc-0123456789abcdef0"
    private_subnet_ids = ["subnet-0aaaaaaaaaaaaaaa1", "subnet-0aaaaaaaaaaaaaaa2"]
    public_subnet_ids  = ["subnet-0bbbbbbbbbbbbbbb1"]
  }

  assert {
    condition = (
      length(aws_vpc.this) == 0 &&
      length(aws_subnet.private) == 0 &&
      length(aws_subnet.public) == 0 &&
      length(aws_internet_gateway.this) == 0 &&
      length(aws_nat_gateway.this) == 0 &&
      length(aws_route_table.private) == 0 &&
      length(aws_default_security_group.this) == 0 &&
      length(aws_flow_log.this) == 0 &&
      length(aws_vpc_endpoint.interface) == 0
    )
    error_message = "an existing VPC must be referenced, never modified"
  }

  assert {
    condition     = output.created == false && output.vpc_id == "vpc-0123456789abcdef0" && output.private_subnet_ids == tolist(["subnet-0aaaaaaaaaaaaaaa1", "subnet-0aaaaaaaaaaaaaaa2"])
    error_message = "lookup outputs must pass the given IDs through"
  }

  assert {
    condition     = output.vpc_cidr_block == "10.0.0.0/16" && output.private_subnet_cidrs == tolist(["10.0.1.0/24", "10.0.1.0/24"])
    error_message = "CIDRs come from the looked-up VPC and subnets"
  }
}

run "creates_minimal_vpc_when_none_given" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  assert {
    condition = (
      length(aws_vpc.this) == 1 &&
      length(aws_subnet.private) == 3 &&
      length(aws_subnet.public) == 3 &&
      length(aws_nat_gateway.this) == 1 &&
      length(aws_default_security_group.this) == 1 &&
      length(aws_flow_log.this) == 1 &&
      length(aws_vpc_endpoint.interface) == 0
    )
    error_message = "the created VPC must have 3 private + 3 public subnets, one NAT, flow logs and a locked default SG"
  }

  assert {
    condition     = aws_subnet.private[0].cidr_block == "10.42.0.0/20" && aws_subnet.public[0].cidr_block == "10.42.128.0/20"
    error_message = "subnet CIDR layout changed"
  }

  assert {
    condition     = alltrue([for s in aws_subnet.public : s.map_public_ip_on_launch == false])
    error_message = "public subnets must not auto-assign public IPs"
  }

  assert {
    condition     = aws_vpc.this[0].tags["managed-by"] == "ferrum-bastion" && aws_subnet.private[1].tags["bastion-environment"] == "prod"
    error_message = "created resources must carry ownership tags"
  }

  assert {
    condition     = output.created == true
    error_message = "created must be true"
  }
}

run "vpc_endpoints_and_per_az_nat" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  variables {
    az_count             = 2
    nat_gateway_mode     = "per_az"
    create_vpc_endpoints = true
  }

  assert {
    condition     = length(aws_nat_gateway.this) == 2 && length(aws_vpc_endpoint.interface) == 5 && length(aws_vpc_endpoint.s3) == 1
    error_message = "per-AZ NAT and the five interface endpoints plus S3 expected"
  }

  assert {
    condition     = aws_vpc_endpoint.interface["secretsmanager"].service_name == "com.amazonaws.eu-west-1.secretsmanager"
    error_message = "endpoint service names must use the region"
  }
}

run "rejects_subnets_without_vpc" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  variables {
    private_subnet_ids = ["subnet-0aaaaaaaaaaaaaaa1"]
  }

  expect_failures = [aws_vpc.this]
}

run "rejects_vpc_without_subnets" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  variables {
    vpc_id = "vpc-0123456789abcdef0"
  }

  expect_failures = [data.aws_vpc.existing]
}

run "rejects_subnet_from_another_vpc" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  override_data {
    target = data.aws_subnet.private
    values = { vpc_id = "vpc-0999999999999999f", cidr_block = "10.9.0.0/24" }
  }

  variables {
    vpc_id             = "vpc-0123456789abcdef0"
    private_subnet_ids = ["subnet-0aaaaaaaaaaaaaaa1"]
  }

  expect_failures = [data.aws_subnet.private]
}

run "pinned_availability_zones_skip_the_lookup" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  variables {
    availability_zones = ["eu-west-1c", "eu-west-1a"]
    nat_gateway_mode   = "per_az"
  }

  assert {
    condition = (
      length(data.aws_availability_zones.available) == 0 &&
      length(aws_subnet.private) == 2 &&
      aws_subnet.private[0].availability_zone == "eu-west-1c" &&
      length(aws_nat_gateway.this) == 2
    )
    error_message = "explicit zones must be used as given, without a lookup"
  }
}

run "refuses_cidr_too_small_for_public_subnets" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  variables {
    cidr_block            = "10.42.0.0/17"
    az_count              = 3
    create_public_subnets = true
  }

  expect_failures = [aws_vpc.this]
}

run "accepts_cidr_17_when_private_only" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/network-lookup-or-create"
  }

  variables {
    cidr_block            = "10.42.0.0/17"
    az_count              = 3
    create_public_subnets = false
    nat_gateway_mode      = "none"
  }

  assert {
    condition = (
      length(aws_subnet.private) == 3 &&
      length(aws_subnet.public) == 0 &&
      aws_subnet.private[0].cidr_block == "10.42.0.0/20"
    )
    error_message = "private-only /17 VPC must allocate 3 private /20 subnets without computing public CIDRs"
  }
}
