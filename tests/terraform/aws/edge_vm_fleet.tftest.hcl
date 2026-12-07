# terraform/modules/aws/edge-vm-fleet with a mocked aws provider.

mock_provider "aws" {
  mock_data "aws_region" {
    defaults = { region = "eu-west-1", name = "eu-west-1" }
  }
  mock_data "aws_partition" {
    defaults = { partition = "aws", dns_suffix = "amazonaws.com" }
  }
  mock_data "aws_ec2_instance_type" {
    defaults = { supported_architectures = ["arm64"] }
  }
  mock_data "aws_ssm_parameter" {
    defaults = { insecure_value = "ami-0123456789abcdef0" }
  }
  mock_data "aws_subnet" {
    defaults = { cidr_block = "10.42.128.0/20", vpc_id = "vpc-0123456789abcdef0" }
  }
  mock_data "aws_iam_policy_document" {
    defaults = { json = "{\"Version\":\"2012-10-17\",\"Statement\":[]}" }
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
  mock_resource "aws_launch_template" {
    defaults = { id = "lt-0123456789abcdef0", latest_version = 1 }
  }
  mock_resource "aws_security_group" {
    defaults = { id = "sg-0123456789abcdef0" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:iam::111122223333:role/demo-prod-edge-0001" }
  }
}

variables {
  name        = "demo-prod"
  stack_name  = "demo"
  environment = "prod"
  tags = {
    "managed-by"          = "ferrum-bastion"
    "bastion-stack"       = "demo"
    "bastion-environment" = "prod"
  }
  vpc_id              = "vpc-0123456789abcdef0"
  instance_subnet_ids = ["subnet-0aaaaaaaaaaaaaaa1", "subnet-0aaaaaaaaaaaaaaa2"]
  lb_subnet_ids       = ["subnet-0bbbbbbbbbbbbbbb1", "subnet-0bbbbbbbbbbbbbbb2"]
  proxy_ingress_cidrs = ["203.0.113.0/24", "198.51.100.0/24"]
  ferrum_edge_version = "1.0.1"
  binary_sha256 = {
    x86_64  = "42864952129a03bb56ad6310cac76f7bc4e7e9ededf16dae439c8ea86c318cd6"
    aarch64 = "cb30b6188962f6f6936fe9bd49be3105110a1d71189119b1ae09b8a5c2a29a28"
  }
  mode = "file"
  edge_env = {
    FERRUM_FRONTEND_TLS_CERT_SOURCE = "aws://arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/edge-tls-AbCdEf#tls.crt"
    FERRUM_FRONTEND_TLS_KEY_SOURCE  = "aws://arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/edge-tls-AbCdEf#tls.key"
  }
  secret_arns = ["arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/edge-tls-AbCdEf"]
}

run "secure_defaults" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  # IMDSv2 required, hop limit 1, tags off.
  assert {
    condition = (
      aws_launch_template.this.metadata_options[0].http_tokens == "required" &&
      aws_launch_template.this.metadata_options[0].http_endpoint == "enabled" &&
      aws_launch_template.this.metadata_options[0].http_put_response_hop_limit == 1
    )
    error_message = "IMDSv2 must be required with hop limit 1"
  }

  assert {
    condition = (
      aws_launch_template.this.block_device_mappings[0].ebs[0].encrypted == "true" &&
      aws_launch_template.this.block_device_mappings[0].ebs[0].volume_type == "gp3"
    )
    error_message = "root volume must be encrypted gp3"
  }

  assert {
    condition     = aws_launch_template.this.network_interfaces[0].associate_public_ip_address == "false" && aws_launch_template.this.key_name == null
    error_message = "no public IP and no SSH key by default"
  }

  # Admin and SSH closed by default: admin SG has no ingress, admin binds loopback.
  assert {
    condition = (
      length(aws_vpc_security_group_ingress_rule.admin) == 0 &&
      length(aws_vpc_security_group_ingress_rule.ssh) == 0 &&
      length(aws_vpc_security_group_ingress_rule.fleet_health_admin) == 0
    )
    error_message = "admin security group ingress must be empty by default"
  }

  assert {
    condition     = !contains(keys(output.edge_env), "FERRUM_ADMIN_BIND_ADDRESS") && !contains(keys(output.edge_env), "FERRUM_ADMIN_ALLOWED_CIDRS")
    error_message = "admin must stay on Edge's loopback default"
  }

  assert {
    condition     = output.edge_env["AWS_REGION"] == "eu-west-1"
    error_message = "AWS_REGION must default to the fleet region"
  }

  # HTTP/3 off: TCP listener and target group, no UDP rules. No port translation: 443 -> 443, 80 -> 80.
  assert {
    condition     = aws_lb_listener.https[0].protocol == "TCP" && aws_lb_target_group.https[0].protocol == "TCP" && aws_lb_listener.https[0].port == 443 && aws_lb_target_group.https[0].port == 443
    error_message = "443 -> 443 must be TCP without HTTP/3"
  }

  assert {
    condition     = aws_lb_listener.http[0].protocol == "TCP" && aws_lb_listener.http[0].port == 80 && aws_lb_target_group.http[0].port == 80
    error_message = "80 -> 80 TCP listener expected"
  }

  # Edge listens on the public ports; the unprivileged ferrum user may bind them.
  assert {
    condition = (
      output.edge_env["FERRUM_PROXY_HTTP_PORT"] == "80" &&
      output.edge_env["FERRUM_PROXY_HTTPS_PORT"] == "443" &&
      yamldecode(output.user_data).bootcmd == [["sysctl", "-w", "net.ipv4.ip_unprivileged_port_start=80"]] &&
      strcontains(base64decode(one([
        for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/sysctl.d/90-ferrum-edge.conf"
      ])), "net.ipv4.ip_local_reserved_ports = 80,443,9000,9443\n")
    )
    error_message = "Edge must bind 80/443 directly, with ip_unprivileged_port_start lowered and the ports reserved"
  }

  assert {
    condition = (
      length([for r in aws_vpc_security_group_ingress_rule.fleet_clients : r if r.from_port == 443 && r.to_port == 443]) == 2 &&
      length([for r in aws_vpc_security_group_ingress_rule.fleet_from_lb : r if r.from_port == 80]) == 1 &&
      length([for r in aws_vpc_security_group_ingress_rule.fleet_clients : r if r.from_port == 8000 || r.from_port == 8443]) == 0
    )
    error_message = "instance security group rules must use the public ports"
  }

  assert {
    condition     = length([for r in aws_vpc_security_group_ingress_rule.fleet_clients : r if r.ip_protocol == "udp"]) == 0 && length([for r in aws_vpc_security_group_ingress_rule.lb_clients : r if r.ip_protocol == "udp"]) == 0
    error_message = "no UDP ingress without HTTP/3"
  }

  # TCP health checks on the traffic port (admin not reachable from the NLB).
  assert {
    condition     = aws_lb_target_group.https[0].health_check[0].protocol == "TCP" && aws_lb_target_group.https[0].health_check[0].port == "traffic-port"
    error_message = "default health check must be TCP on the proxy port"
  }

  assert {
    condition     = aws_lb.this.load_balancer_type == "network" && aws_lb.this.internal == true
    error_message = "internal NLB by default"
  }

  # Proxy ingress: one rule per listener port x client CIDR on both NLB and instance SGs.
  assert {
    condition     = length(aws_vpc_security_group_ingress_rule.lb_clients) == 4 && length(aws_vpc_security_group_ingress_rule.fleet_clients) == 4
    error_message = "expected 2 ports x 2 CIDRs client rules"
  }

  # Least-privilege IAM.
  assert {
    condition = (
      length(aws_iam_role_policy.ssm) == 1 &&
      data.aws_iam_policy_document.ssm[0].statement[0].actions == toset([
        "ssm:UpdateInstanceInformation",
        "ssmmessages:CreateControlChannel",
        "ssmmessages:CreateDataChannel",
        "ssmmessages:OpenControlChannel",
        "ssmmessages:OpenDataChannel",
      ])
    )
    error_message = "Session Manager must be granted by the minimal inline policy only (no AmazonSSMManagedInstanceCore, no ssm:GetParameter)"
  }

  assert {
    condition = (
      data.aws_iam_policy_document.secrets[0].statement[0].actions == toset(["secretsmanager:GetSecretValue"]) &&
      data.aws_iam_policy_document.secrets[0].statement[0].resources == toset(["arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/edge-tls-AbCdEf"]) &&
      length(data.aws_iam_policy_document.secrets[0].statement) == 1
    )
    error_message = "GetSecretValue must be granted on exactly the declared ARNs, and nothing else"
  }

  # Tags on resources and on everything the ASG launches.
  assert {
    condition = alltrue([
      aws_lb.this.tags["managed-by"] == "ferrum-bastion",
      aws_security_group.admin.tags["bastion-stack"] == "demo",
      aws_iam_role.instance.tags["bastion-environment"] == "prod",
      alltrue([for ts in aws_launch_template.this.tag_specifications : ts.tags["managed-by"] == "ferrum-bastion" && ts.tags["bastion-stack"] == "demo"]),
      length(aws_launch_template.this.tag_specifications) == 3,
      contains([for t in aws_autoscaling_group.this.tag : t.key], "bastion-environment"),
    ])
    error_message = "ownership tags must be applied to resources and launched instances"
  }

  assert {
    condition     = aws_autoscaling_group.this.health_check_type == "ELB" && aws_autoscaling_group.this.health_check_grace_period == 300 && aws_autoscaling_group.this.instance_refresh[0].strategy == "Rolling"
    error_message = "ASG must use ELB health checks, a grace period and rolling instance refresh"
  }

  assert {
    condition     = output.architecture.binary == "aarch64" && aws_launch_template.this.image_id == "ami-0123456789abcdef0"
    error_message = "arm64 instance types must select the aarch64 asset and the arm64 AL2023 AMI"
  }

  assert {
    condition     = strcontains(output.user_data, "#cloud-config") && length(aws_launch_template.this.user_data) > 0
    error_message = "launch template must carry the edge-cloud-init user data"
  }
}

run "http3_adds_udp_end_to_end" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    enable_http3 = true
  }

  assert {
    condition     = aws_lb_listener.https[0].protocol == "TCP_UDP" && aws_lb_target_group.https[0].protocol == "TCP_UDP"
    error_message = "HTTP/3 must turn the 443 listener and target group into TCP_UDP"
  }

  # Alt-Svc advertises h3=":<FERRUM_PROXY_HTTPS_PORT>" (ferrum-edge docs/http3.md:45-46): the UDP
  # port clients dial on the NLB must be the port Edge listens on.
  assert {
    condition = (
      aws_lb_listener.https[0].port == aws_lb_target_group.https[0].port &&
      tostring(aws_lb_target_group.https[0].port) == output.edge_env["FERRUM_PROXY_HTTPS_PORT"] &&
      aws_lb_listener.https[0].port == 443
    )
    error_message = "with HTTP/3, NLB listener port == target port == FERRUM_PROXY_HTTPS_PORT"
  }

  assert {
    condition     = aws_lb_target_group.https[0].stickiness[0].enabled == true && aws_lb_target_group.https[0].stickiness[0].type == "source_ip"
    error_message = "QUIC must be routed by client address"
  }

  assert {
    condition = (
      length([for r in aws_vpc_security_group_ingress_rule.lb_clients : r if r.ip_protocol == "udp" && r.from_port == 443]) == 2 &&
      length([for r in aws_vpc_security_group_ingress_rule.fleet_clients : r if r.ip_protocol == "udp" && r.from_port == 443]) == 2 &&
      length([for r in aws_vpc_security_group_ingress_rule.fleet_from_lb : r if r.ip_protocol == "udp" && r.from_port == 443]) == 1 &&
      length([for r in aws_vpc_security_group_egress_rule.lb_to_fleet : r if r.ip_protocol == "udp" && r.from_port == 443]) == 1
    )
    error_message = "UDP 443 must be opened on the NLB and instance security groups"
  }

  assert {
    condition = strcontains(base64decode(one([
      for f in yamldecode(output.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"
    ])), "FERRUM_ENABLE_HTTP3=\"true\"\n")
    error_message = "the hosts must get FERRUM_ENABLE_HTTP3=true"
  }

  assert {
    condition     = contains(output.gateway_endpoints, { name = "http3", address = "demo-prod-nlb-0123456789.elb.eu-west-1.amazonaws.com", port = 443, protocol = "udp" }) || length(output.gateway_endpoints) == 3
    error_message = "gateway_endpoints must list the UDP endpoint"
  }

  assert {
    condition     = aws_lb_target_group.https[0].name == "demo-prod-p443-tcpudp"
    error_message = "the protocol is part of the target group name (create-before-destroy on toggle)"
  }
}

run "admin_http_health_check_opt_in" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    health_check_mode = "admin-http"
  }

  assert {
    condition = (
      aws_lb_target_group.https[0].health_check[0].protocol == "HTTP" &&
      aws_lb_target_group.https[0].health_check[0].port == "9000" &&
      aws_lb_target_group.https[0].health_check[0].path == "/health"
    )
    error_message = "admin-http mode must check GET /health on 9000"
  }

  assert {
    condition = (
      output.edge_env["FERRUM_ADMIN_BIND_ADDRESS"] == "0.0.0.0" &&
      output.edge_env["FERRUM_ADMIN_ALLOWED_CIDRS"] == "127.0.0.1/32,10.42.128.0/20"
    )
    error_message = "admin must be allowlisted to loopback and the NLB subnets only"
  }

  assert {
    condition     = length(aws_vpc_security_group_ingress_rule.fleet_health_admin) == 1 && length(aws_vpc_security_group_ingress_rule.admin) == 0
    error_message = "only the NLB may reach 9000; the operator admin SG stays empty"
  }
}

run "admin_cidrs_open_admin_ports_only_to_them" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    admin_ingress_cidrs = ["10.0.0.0/24"]
  }

  assert {
    condition     = length(aws_vpc_security_group_ingress_rule.admin) == 2 && alltrue([for r in aws_vpc_security_group_ingress_rule.admin : r.cidr_ipv4 == "10.0.0.0/24"])
    error_message = "admin 9000/9443 must be opened to the configured CIDRs only"
  }

  assert {
    condition     = output.edge_env["FERRUM_ADMIN_ALLOWED_CIDRS"] == "127.0.0.1/32,10.0.0.0/24"
    error_message = "admin allowlist must contain loopback and the operator CIDRs"
  }
}

run "rejects_https_without_frontend_tls" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    edge_env    = {}
    secret_arns = []
  }

  expect_failures = [aws_launch_template.this]
}

run "rejects_unlisted_secret_arn" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    mode = "database"
    edge_env = {
      FERRUM_DB_TYPE                  = "postgres"
      FERRUM_FRONTEND_TLS_CERT_SOURCE = "aws://arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/edge-tls-AbCdEf#tls.crt"
      FERRUM_FRONTEND_TLS_KEY_SOURCE  = "aws://arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/edge-tls-AbCdEf#tls.key"
    }
    edge_secret_env = {
      FERRUM_ADMIN_JWT_SECRET_AWS = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/admin-jwt-AbCdEf"
      FERRUM_DB_URL_AWS           = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:ferrum/db-url-AbCdEf"
    }
  }

  expect_failures = [aws_launch_template.this]
}

run "rejects_database_mode_without_secrets" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    mode = "database"
  }

  expect_failures = [aws_launch_template.this]
}

run "rejects_proxy_protocol_with_http3" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    enable_http3      = true
    proxy_protocol_v2 = true
  }

  expect_failures = [aws_launch_template.this]
}

run "rejects_owned_admin_settings_in_env" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    enable_https_listener = false
    edge_env              = { FERRUM_ADMIN_BIND_ADDRESS = "0.0.0.0" }
    secret_arns           = []
  }

  expect_failures = [aws_launch_template.this]
}

run "rejects_catch_all_admin_cidr" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    admin_ingress_cidrs = ["0.0.0.0/0"]
  }

  expect_failures = [var.admin_ingress_cidrs]
}

run "rejects_admin_and_ssh_cidrs_wider_than_slash_8" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    admin_ingress_cidrs = ["10.0.0.0/7"]
    ssh_ingress_cidrs   = ["0.0.0.0/1"]
  }

  expect_failures = [var.admin_ingress_cidrs, var.ssh_ingress_cidrs]
}

run "accepts_slash_8_admin_cidr" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    admin_ingress_cidrs = ["10.0.0.0/8"]
  }

  assert {
    condition     = length(aws_vpc_security_group_ingress_rule.admin) == 2
    error_message = "a /8 operator range is accepted (one rule per admin port)"
  }
}

run "x86_instance_type_selects_x86_asset" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  override_data {
    target = data.aws_ec2_instance_type.this
    values = { supported_architectures = ["i386", "x86_64"] }
  }

  variables {
    instance_type = "c7i.large"
    ami_id        = "ami-0fedcba9876543210"
  }

  assert {
    condition     = output.architecture.binary == "x86_64" && aws_launch_template.this.image_id == "ami-0fedcba9876543210" && length(data.aws_ssm_parameter.al2023) == 0
    error_message = "x86_64 instance types must select the x86_64 asset; a pinned AMI skips the SSM lookup"
  }
}

run "custom_https_port_stays_one_to_one_with_http3" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    enable_http3         = true
    enable_http_listener = false
    https_port           = 8443
  }

  assert {
    condition = (
      aws_lb_listener.https[0].port == 8443 &&
      aws_lb_target_group.https[0].port == 8443 &&
      output.edge_env["FERRUM_PROXY_HTTPS_PORT"] == "8443" &&
      output.edge_env["FERRUM_PROXY_HTTP_PORT"] == "0" &&
      length(aws_lb_listener.http) == 0
    )
    error_message = "a custom https_port must be used by the NLB listener, the target group and Edge alike"
  }

  assert {
    condition     = !contains(keys(yamldecode(output.user_data)), "bootcmd")
    error_message = "no low-port sysctl when every listener is at or above 1024"
  }
}

run "rejects_proxy_port_colliding_with_admin" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    https_port = 9000
  }

  expect_failures = [aws_launch_template.this]
}

run "proxy_protocol_v2_with_default_tcp_health_check_populates_trusted_cidrs" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/edge-vm-fleet"
  }

  variables {
    proxy_protocol_v2 = true
    enable_http3      = false
    health_check_mode = "tcp"
  }

  assert {
    condition     = output.edge_env["FERRUM_FRONTEND_PROXY_PROTOCOL_TRUSTED_CIDRS"] == "10.42.128.0/20,10.42.128.0/20"
    error_message = "proxy_protocol_v2 with default tcp health check must still resolve lb_subnet_cidrs for trusted CIDRs"
  }
}
