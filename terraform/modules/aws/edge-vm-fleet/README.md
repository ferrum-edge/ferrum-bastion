# edge-vm-fleet (AWS)

Ferrum Edge on EC2: a launch template, an Auto Scaling group with instance refresh, and a Network
Load Balancer that passes TCP (and UDP for HTTP/3) straight through to Edge. Each instance installs
the official release binary, verified by sha256, with the canonical systemd unit. Both come from
[`../../common/edge-cloud-init`](../../common/edge-cloud-init/README.md). There is no container
runtime and no Bastion agent on the hosts (ADR-0001).

Status: **experimental**. Validated with `tofu validate`, mocked `tofu test`, checkov and trivy
(see [`tests/terraform/aws`](../../../../tests/terraform/aws)). It has not been applied to a real
account yet (ADR-0009). [`REAL_CLOUD.md`](../../../../tests/terraform/aws/REAL_CLOUD.md) describes
the opt-in procedure.

## What it creates

| Resource | Notes |
|---|---|
| `aws_launch_template` | Settings below |
| `aws_autoscaling_group` | Spread across `instance_subnet_ids`. ELB health checks with a grace period. Rolling instance refresh (`min_healthy_percentage = 100`, `max_healthy_percentage = 200`, auto rollback) on every launch template change. Optional CPU target tracking. |
| `aws_lb` (network) | Internal by default, with its own security group. Cross-zone load balancing is on. |
| `aws_lb_target_group` / `aws_lb_listener` | `http_port`/TCP → the same port on the instances (default 80). `https_port`/TCP → the same port (default 443), or TCP_UDP on both sides with `enable_http3`. No port translation. Client IPs are preserved. Deregistration delay is 120 s, with connection termination. |
| Security groups | **lb**: the client CIDRs. **fleet**: the client CIDRs plus the NLB security group on the proxy ports (instance targets see the real client IP). **admin**: no rules unless `admin_ingress_cidrs` is set. |
| IAM role and instance profile | Session Manager (optional, `enable_ssm`): an inline policy with only `ssm:UpdateInstanceInformation` and `ssmmessages:CreateControlChannel`/`CreateDataChannel`/`OpenControlChannel`/`OpenDataChannel`, the minimal set AWS documents for Session Manager (not `AmazonSSMManagedInstanceCore`, which also allows `ssm:GetParameter(s)` on every parameter). An inline policy grants `secretsmanager:GetSecretValue` on exactly `secret_arns`, plus `kms:Decrypt` on `secret_kms_key_arns` only through Secrets Manager in this region. Optional permissions boundary. |

Launch template settings:
- IMDSv2 required, hop limit 1, instance metadata tags off.
- Encrypted gp3 root volume (optional CMK).
- No public IP and no SSH key by default.
- Detailed monitoring.
- Gzipped user data: EC2 allows 16 KiB, and a plan-time check enforces it.
- Edge binds the public ports directly. edge-cloud-init lowers `net.ipv4.ip_unprivileged_port_start`
  to the lowest listener port (sysctl file plus `bootcmd`), because the canonical unit runs Edge as
  the unprivileged `ferrum` user with no capabilities. It also reserves the listener ports
  (`ip_local_reserved_ports`).

## Ports and protocols

| Client port | NLB protocol | Target port | Edge setting (module-owned) |
|---|---|---|---|
| `http_port` (80) | TCP | `http_port` | `FERRUM_PROXY_HTTP_PORT` = `http_port`, or `0` when `enable_http_listener = false` (docs/configuration.md:127, 12-13) |
| `https_port` (443) | TCP, or TCP_UDP with `enable_http3` | `https_port` | `FERRUM_PROXY_HTTPS_PORT` = `https_port`, or `0` when `enable_https_listener = false` (docs/configuration.md:128); `FERRUM_ENABLE_HTTP3` runs QUIC on the HTTPS port (docs/configuration.md:1021) |

**Why there is no 443 → 8443 translation.** Edge advertises HTTP/3 as
`Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"` (ferrum-edge docs/http3.md:45-46). If the NLB mapped 443
to 8443, browsers would try QUIC on UDP 8443 *at the NLB*, where nothing listens, and HTTP/3 would
never be used. The listener port, the target port and Edge's port are therefore always the same. The tests
assert this for HTTP/3. A plan-time check refuses proxy ports that collide with each other or with
the admin ports (9000/9443).

TLS is not terminated on AWS. Edge holds the certificate, so HTTP/3, client mTLS and SNI routing
work end to end. An ACM certificate cannot be used: ACM does not export private keys of
Amazon-issued certificates to EC2. Store the PEM certificate and key in Secrets Manager and point
Edge at them:

```hcl
edge_env = {
  FERRUM_FRONTEND_TLS_CERT_SOURCE = "aws://arn:aws:secretsmanager:eu-west-1:111122223333:secret:edge-tls-AbCdEf#cert"
  FERRUM_FRONTEND_TLS_KEY_SOURCE  = "aws://arn:aws:secretsmanager:eu-west-1:111122223333:secret:edge-tls-AbCdEf#key"
}
secret_arns = ["arn:aws:secretsmanager:eu-west-1:111122223333:secret:edge-tls-AbCdEf"]
```

The `aws://<name-or-arn>[#field]` sources are documented at docs/configuration.md:29-47 (Ferrum
Edge v1.0.1). Every ARN referenced in `edge_env` or `edge_secret_env` must appear in
`secret_arns`; the plan fails otherwise. Name-only references cannot be checked, so a `check`
block warns about them.

With HTTP/3:
- The HTTPS target group uses **source-IP stickiness**. Ferrum documents that QUIC must be routed by
  client address behind a load balancer (docs/http3.md:1644-1647).
- `proxy_protocol_v2` is refused: PROXY protocol has no QUIC carriage
  (docs/client_ip_resolution.md:204).
- Without PROXY protocol, instance targets still see the real client IP.

## Health checks: secure default and the trade-off

| `health_check_mode` | What the NLB checks | Admin API exposure |
|---|---|---|
| `tcp` (default) | A TCP connect to the proxy port, every 10 s, 3/3 thresholds | None. Admin stays on `127.0.0.1` (`FERRUM_ADMIN_BIND_ADDRESS` default, docs/configuration.md:178). |
| `admin-http` | `GET /health` on 9000 expecting `200`, which reports readiness: not ready while starting, draining or with a stale DP | Admin binds `0.0.0.0` with `FERRUM_ADMIN_ALLOWED_CIDRS` = `127.0.0.1/32` plus the NLB subnet CIDRs. The security group admits 9000 only from the NLB security group. |

`tcp` is the default because it never exposes the admin listener. The cost: a process that
accepts connections but is not ready (still loading config, or draining) stays in service until
the TCP accept fails. Edge drains on SIGTERM, and the ASG replaces instances whose port is closed,
so this matters mostly for slow database-mode startups.

`admin-http` gives true readiness, but:
- The admin listener becomes reachable from the NLB subnets.
- `/health` is unauthenticated and returns only `status` and `ready` (ferrum-edge
  docs/admin_api.md:20); every other admin endpoint still needs an admin JWT.
- In database/cp mode Edge refuses to expose admin without an allowlist
  (docs/configuration.md:145-172).
- The allowlist must include loopback, because it is enforced at TCP accept with no loopback
  exemption (ferrum-edge v1.0.1 `src/admin/mod.rs:1120-1131`).

The module sets `FERRUM_ADMIN_BIND_ADDRESS` and `FERRUM_ADMIN_ALLOWED_CIDRS` itself and refuses
them in `edge_env`.

`admin_ingress_cidrs` (empty by default) is the only way to open 9000/9443 to operators.
Prefixes shorter than `/8` (including `/0`) are rejected, in `admin_ingress_cidrs` and
`ssh_ingress_cidrs`. That bound guards against accidental world exposure; it is not a security
boundary (`10.0.0.0/8` is accepted), so list only your operator networks. The recommended path is
SSM port forwarding:

```sh
aws ssm start-session --target i-0123456789abcdef0 \
  --document-name AWS-StartPortForwardingSession --parameters 'portNumber=9000,localPortNumber=9000'
```

## Secrets

Secrets are references (ADR-0006). `edge_secret_env` takes native suffix variables:
`<SETTING>_AWS = <secret-name-or-arn>[#json_key]` (ferrum-edge FEATURES.md:388; suffixes belong
in the environment, docs/configuration.md:8-9). Edge resolves them at startup with the instance
role.

Hard rules:
- A secret value never enters user data, the env file or Terraform state.
- Plain `FERRUM_DB_URL` / `FERRUM_ADMIN_JWT_SECRET` / `FERRUM_CP_DP_GRPC_JWT_SECRET` are refused in
  `edge_env`.
- Setting a base variable together with its suffix is refused. Edge would fail with "multiple
  secret sources".

Required references per mode are checked at plan time (`missing_required_settings` of
edge-cloud-init):
- **database**: `FERRUM_ADMIN_JWT_SECRET_*`, `FERRUM_DB_URL_*` and `FERRUM_DB_TYPE`.
- **dp**: `FERRUM_ADMIN_JWT_SECRET_*`, `FERRUM_CP_DP_GRPC_JWT_SECRET_*` and
  `FERRUM_DP_CP_GRPC_URLS`. Give a dp fleet an admin JWT secret of its own, never the control
  plane's: no client administers the fleet through a data plane.

## Inputs and outputs

| Name | Type | Default | Description |
|---|---|---|---|
| `name` | `string` | required | Name of the fleet; prefixes every resource. Names longer than 18 characters are shortened with a hash suffix where AWS limits apply (load balancer and target group names: 32). |
| `stack_name` | `string` | required | Bastion stack name (recorded on hosts). |
| `environment` | `string` | required | Bastion environment name (recorded on hosts). |
| `tags` | `map(string)` | `{}` | Tags for every resource that supports them and for launched instances, volumes and network interfaces (provider default_tags do not reach ASG-launched instances). |
| `vpc_id` | `string` | required | VPC of the fleet. |
| `instance_subnet_ids` | `list(string)` | required | Subnets the Auto Scaling group spreads instances across (private subnets; use two or more AZs). |
| `lb_subnet_ids` | `list(string)` | required | Subnets for the Network Load Balancer (public subnets when lb_internal = false). One per AZ. |
| `lb_subnet_cidrs` | `list(string)` | `[]` | IPv4 CIDRs of lb_subnet_ids, when known at plan time (for example from network-lookup-or-create). Used only with health_check_mode = "admin-http" or proxy_protocol_v2 = true. Avoids data.aws_subnet lookups keyed on unknown subnet IDs when creating a new VPC; empty looks the CIDRs up by subnet ID. |
| `lb_internal` | `bool` | `true` | Create an internal NLB (default). Set false for an internet-facing NLB in public subnets. |
| `proxy_ingress_cidrs` | `list(string)` | required | Client IPv4 CIDRs allowed to reach the proxy listeners (NLB security group and, because NLB preserves client IPs for instance targets, the instance security group). Required: there is no implicit 0.0.0.0/0. |
| `admin_ingress_cidrs` | `list(string)` | `[]` | IPv4 CIDRs allowed to reach the admin API (9000/9443). Empty by default: the admin API stays on loopback and is reached with SSM Session Manager port forwarding. Setting this binds admin to 0.0.0.0 with FERRUM_ADMIN_ALLOWED_CIDRS restricted to these CIDRs plus loopback. Prefixes shorter than /8 are rejected. |
| `ssh_ingress_cidrs` | `list(string)` | `[]` | IPv4 CIDRs allowed to SSH (22). Empty by default; prefer Session Manager. Prefixes shorter than /8 are rejected. |
| `egress_cidrs` | `list(string)` | `["0.0.0.0/0"]` | IPv4 CIDRs instances may connect to (upstreams, release download, Secrets Manager, SSM, database). A gateway proxies to arbitrary upstreams, so the default is unrestricted; narrow it when upstreams and endpoints are known. |
| `associate_public_ip_address` | `bool` | `false` | Give instances public IPv4 addresses. Off by default; instances live in private subnets behind the NLB. |
| `http_port` | `number` | `80` | Public HTTP port. The NLB listener, the target group and Edge (FERRUM_PROXY_HTTP_PORT) all use it: there is no port translation. |
| `https_port` | `number` | `443` | Public HTTPS port (TCP, and UDP for HTTP/3). The NLB listener, the target group and Edge (FERRUM_PROXY_HTTPS_PORT) all use it: Edge advertises HTTP/3 as Alt-Svc h3=":<FERRUM_PROXY_HTTPS_PORT>" (docs/http3.md:45-46), so the public and listener ports must match. |
| `enable_http_listener` | `bool` | `true` | NLB TCP http_port -> Edge plaintext proxy on the same port. false sets FERRUM_PROXY_HTTP_PORT=0 (listener off). |
| `enable_https_listener` | `bool` | `true` | NLB https_port -> Edge TLS proxy on the same port (TLS passthrough: certificates live in Edge). Requires FERRUM_FRONTEND_TLS_CERT_*/KEY_* in edge_env or edge_secret_env except in dp mode. false sets FERRUM_PROXY_HTTPS_PORT=0. |
| `enable_http3` | `bool` | `false` | Serve HTTP/3: sets FERRUM_ENABLE_HTTP3=true and turns the https_port listener and target group into TCP_UDP so QUIC reaches Edge on the port it advertises. |
| `health_check_mode` | `string` | `"tcp"` | `tcp` (default: TCP connect to the proxy port, admin on loopback) or `admin-http` (GET /health on 9000 from the NLB subnets; see above). |
| `proxy_protocol_v2` | `bool` | `false` | Send PROXY protocol v2 from the NLB to the TCP target groups and configure Edge to require it (docs/client_ip_resolution.md). Unneeded with instance targets, which preserve client IPs; not allowed with HTTP/3. |
| `cross_zone_load_balancing` | `bool` | `true` | Enable NLB cross-zone load balancing (inter-AZ data transfer is billed). |
| `lb_deletion_protection` | `bool` | `false` | Enable NLB deletion protection. |
| `deregistration_delay` | `number` | `120` | Seconds the NLB keeps existing flows to a deregistering target. Covers Edge's 30 s default drain and its 78 s worst case (docs/graceful_shutdown.md). |
| `instance_type` | `string` | `"c7g.large"` | EC2 instance type. The architecture (arm64 or x86_64) selects the release asset and the default AMI. |
| `ami_id` | `string` | `null` | AMI ID. null resolves the latest Amazon Linux 2023 AMI for the instance architecture from the public SSM parameter at plan time; pin an AMI in production so a new AMI release does not roll the fleet. |
| `root_device_name` | `string` | `"/dev/xvda"` | Root device name of the AMI (/dev/xvda for Amazon Linux 2023, /dev/sda1 for Ubuntu). |
| `root_volume_size_gb` | `number` | `20` | Root gp3 volume size in GiB. |
| `ebs_kms_key_arn` | `string` | `null` | Optional customer-managed KMS key for the root volume. null uses the account's EBS default key (aws/ebs). The volume is encrypted either way. |
| `key_name` | `string` | `null` | Optional EC2 key pair name. null (default) installs no SSH key. |
| `detailed_monitoring` | `bool` | `true` | Enable 1-minute EC2 detailed monitoring. |
| `min_size` | `number` | `2` | Auto Scaling group minimum size (0 allowed for a staged bootstrap). |
| `max_size` | `number` | `4` | Auto Scaling group maximum size. |
| `desired_capacity` | `number` | `2` | Desired capacity when target tracking is disabled. |
| `cpu_target_utilization` | `number` | `65` | Average CPU target for a target-tracking scaling policy (upstream guidance: 60-70 %, docs/infrastructure_sizing.md). null disables scaling and pins desired_capacity. |
| `asg_health_check_type` | `string` | `"ELB"` | ELB (default: replace instances the NLB reports unhealthy) or EC2. |
| `health_check_grace_period` | `number` | `300` | Seconds after launch before health checks count (covers boot, the ~100-120 MB binary download and startup). |
| `instance_warmup` | `number` | `120` | Seconds an instance refresh waits after a new instance is healthy before continuing. |
| `wait_for_capacity_timeout` | `string` | `"15m"` | How long apply waits for healthy capacity ("0" disables waiting). |
| `enable_ssm` | `bool` | `true` | Grant the instance role the minimal Session Manager permissions (ssm:UpdateInstanceInformation and the four ssmmessages channel actions; not AmazonSSMManagedInstanceCore) so Session Manager shell, port forwarding and the Ansible aws_ssm connection work without SSH. |
| `secret_arns` | `list(string)` | `[]` | Full ARNs of the Secrets Manager secrets Edge may read (secretsmanager:GetSecretValue is granted on exactly these). Every ARN referenced by edge_secret_env or an aws:// source in edge_env must be listed. |
| `secret_kms_key_arns` | `list(string)` | `[]` | Customer-managed KMS key ARNs that encrypt those secrets; kms:Decrypt is granted only via Secrets Manager in this region. Not needed for the aws/secretsmanager key. |
| `iam_permissions_boundary_arn` | `string` | `null` | Optional permissions boundary for the instance role. |
| `additional_iam_policy_arns` | `list(string)` | `[]` | Extra managed policies for the instance role (for example CloudWatch agent). |
| `ferrum_edge_version` | `string` | required | Ferrum Edge version, e.g. 1.0.1. |
| `binary_sha256` | `map(string)` | required | arch (x86_64, aarch64) -> sha256 of the release asset. |
| `binary_url_base` | `string` | `null` | Release asset directory (null = GitHub release of ferrum_edge_version). |
| `mode` | `string` | `"file"` | Edge mode: file, database or dp. |
| `namespace` | `string` | `"ferrum"` | FERRUM_NAMESPACE. |
| `edge_env` | `map(string)` | `{}` | Non-secret Edge settings (documented FERRUM_* names). The module sets AWS_REGION (overridable), the proxy ports (FERRUM_PROXY_HTTP_PORT/FERRUM_PROXY_HTTPS_PORT from http_port/https_port), admin bind/allowlist and PROXY protocol settings itself. |
| `edge_secret_env` | `map(string)` | `{}` | Native-suffix references, e.g. { FERRUM_ADMIN_JWT_SECRET_AWS = "arn:aws:secretsmanager:..." }. |
| `resources_yaml` | `string` | `""` | File-mode resources document (travels in user data; no credentials). |
| `lock_digest` | `string` | `""` | Optional ferrum-stack.lock digest recorded on hosts. |

| Output | Description |
|---|---|
| `gateway_endpoints` | Client endpoints on the NLB: list of {name, address, port, protocol} (render contract section 5). |
| `lb_arn` | NLB ARN. |
| `lb_dns_name` | NLB DNS name. |
| `lb_zone_id` | NLB canonical hosted zone ID (for Route 53 alias records). |
| `target_group_arns` | Target group ARNs (http_port, then https_port). |
| `autoscaling_group_name` | Auto Scaling group name. |
| `launch_template_id` | Launch template ID. |
| `security_group_ids` | Security group IDs: fleet (instances), admin (operators; empty by default), lb (NLB). |
| `instance_role_arn` | Instance role ARN (grant additional access here, never broader secret access). |
| `instance_role_name` | Instance role name. |
| `instance_ids` | IDs of running instances at the last refresh (hosts for the Ansible community.aws.aws_ssm connection). |
| `instance_private_ips` | Private IPv4 addresses of running instances at the last refresh. |
| `architecture` | Instance architecture (arm64 or x86_64) and the release asset it selects. |
| `ami_id` | AMI the launch template uses. |
| `edge_env` | Non-secret Edge settings written to /etc/ferrum/ferrum-edge.env (references only; no secret values). |
| `user_data` | Rendered cloud-config (uncompressed) for inspection. |

## Usage

```hcl
module "edge" {
  source = "../../modules/aws/edge-vm-fleet"

  name                = "shop-prod"
  stack_name          = "shop"
  environment         = "prod"
  tags                = { "managed-by" = "ferrum-bastion", "bastion-stack" = "shop", "bastion-environment" = "prod" }
  vpc_id              = "vpc-0123456789abcdef0"
  instance_subnet_ids = ["subnet-0aaa...", "subnet-0bbb..."]
  lb_subnet_ids       = ["subnet-0aaa...", "subnet-0bbb..."]
  proxy_ingress_cidrs = ["10.0.0.0/8"]

  ferrum_edge_version = "1.5.0"
  binary_sha256       = { aarch64 = "47ac773e9082792274801f00e6444db834713aec205114b0822ca548f05ec9ca" } # catalog/products/edge.yaml
  mode                = "database"
  edge_env            = { FERRUM_DB_TYPE = "postgres", FERRUM_DB_TLS_MODE = "require" }
  edge_secret_env = {
    FERRUM_ADMIN_JWT_SECRET_AWS = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/admin-jwt-AbCdEf"
    FERRUM_DB_URL_AWS           = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/db-url-AbCdEf"
  }
  secret_arns = [
    "arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/admin-jwt-AbCdEf",
    "arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/db-url-AbCdEf",
  ]
  enable_https_listener = false # or add FERRUM_FRONTEND_TLS_* sources
}
```

## Brownfield usage and imports

The module never modifies the VPC or subnets it is given. To adopt resources created by hand,
declare `import` blocks in the root module (OpenTofu ≥ 1.6 / Terraform ≥ 1.5) and run
`tofu plan` until it shows no changes:

```hcl
import {
  to = module.fleet.aws_lb.this
  id = "arn:aws:elasticloadbalancing:eu-west-1:111122223333:loadbalancer/net/shop-prod-nlb/0123456789abcdef"
}
import {
  to = module.fleet.aws_autoscaling_group.this
  id = "shop-prod"
}
import {
  to = module.fleet.aws_iam_role.instance
  id = "shop-prod-edge-20250101000000000000000001"
}
```

Use `tofu state list` after a plan to get the exact addresses. Imported resources become
`managed`: a later destroy removes them.

## Operations

- **Upgrades**: change `ferrum_edge_version` and `binary_sha256`. The launch template gets a new
  version and the instance refresh replaces instances one at a time, keeping 100 % healthy
  capacity. Edge drains on SIGTERM. The 120 s deregistration delay covers its 30 s default drain
  and its 78 s worst case (docs/graceful_shutdown.md). Do this only for a version without a database migration.
- **Upgrades with a database migration** (from Edge 1.4.0 or older to 1.5.0 or later, in `database` or `cp` mode): do
  not roll the fleet. The first new instance migrates the database, and no instance of the old version can start on it
  any more. The instance refresh always has `auto_rollback = true`: if it fails, the group goes back to the old
  version, whose new instances never become healthy. Create a second fleet with its own name, state and database
  instead, test it, and move the traffic ([upgrade guide](../../../../docs/guides/upgrading.md#before-you-start),
  "Fleets that a blueprint installs").
- **CP/DP**: every DP must run the same build as the CP (identity `1.5.0+configsync.r12`), so
  upgrade the CP and the DP fleets together.
- **AMI**: `ami_id = null` resolves the latest Amazon Linux 2023 AMI at plan time. A new AMI
  release then rolls the fleet on the next apply, so pin `ami_id` in production. The release binary
  needs glibc ≥ 2.34; the install script checks this.
- **Ansible**: `instance_ids` work with the `community.aws.aws_ssm` connection plugin (no SSH).
  The list is a snapshot from the last refresh.

## Cost drivers

| Item | Driver |
|---|---|
| EC2 | `instance_type` × instances (default 2 × c7g.large, Graviton) plus detailed monitoring |
| NLB | Hourly charge plus NLCUs (new and active connections, bytes; UDP flows count separately) |
| Data transfer | Cross-zone load balancing and cross-AZ upstream traffic; internet egress |
| EBS | gp3 GiB-month per instance |
| NAT / VPC endpoints | When the network module creates them (see network-lookup-or-create) |
| Secrets Manager | Per secret-month plus API calls (Edge resolves at startup and on TLS source polls) |
