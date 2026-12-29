# --- Identity ---------------------------------------------------------------------------------

variable "name" {
  description = "Name of the fleet; prefixes every resource. Names longer than 18 characters are shortened with a hash suffix where AWS limits apply (load balancer and target group names: 32)."
  type        = string

  validation {
    condition     = can(regex("^[a-z0-9]([a-z0-9-]{0,46}[a-z0-9])?$", var.name))
    error_message = "name must be 1-48 lower-case alphanumerics or '-', not starting or ending with '-'."
  }
}

variable "stack_name" {
  description = "Bastion stack name (recorded on hosts)."
  type        = string
}

variable "environment" {
  description = "Bastion environment name (recorded on hosts)."
  type        = string
}

variable "tags" {
  description = "Tags for every resource that supports them and for launched instances, volumes and network interfaces (provider default_tags do not reach ASG-launched instances)."
  type        = map(string)
  default     = {}
}

# --- Network ----------------------------------------------------------------------------------

variable "vpc_id" {
  description = "VPC of the fleet."
  type        = string
}

variable "instance_subnet_ids" {
  description = "Subnets the Auto Scaling group spreads instances across (private subnets; use two or more AZs)."
  type        = list(string)

  validation {
    condition     = length(var.instance_subnet_ids) > 0
    error_message = "instance_subnet_ids must contain at least one subnet."
  }
}

variable "lb_subnet_ids" {
  description = "Subnets for the Network Load Balancer (public subnets when lb_internal = false). One per AZ."
  type        = list(string)

  validation {
    condition     = length(var.lb_subnet_ids) > 0
    error_message = "lb_subnet_ids must contain at least one subnet."
  }
}

variable "lb_subnet_cidrs" {
  description = "IPv4 CIDRs of lb_subnet_ids, when known at plan time (for example from network-lookup-or-create). Avoids data.aws_subnet lookups keyed on unknown subnet IDs when creating a new VPC."
  type        = list(string)
  default     = []
}

variable "lb_internal" {
  description = "Create an internal NLB (default). Set false for an internet-facing NLB in public subnets."
  type        = bool
  default     = true
}

variable "proxy_ingress_cidrs" {
  description = "Client IPv4 CIDRs allowed to reach the proxy listeners (NLB security group and, because NLB preserves client IPs for instance targets, the instance security group). Required: there is no implicit 0.0.0.0/0."
  type        = list(string)

  validation {
    condition     = alltrue([for c in var.proxy_ingress_cidrs : can(cidrnetmask(c))])
    error_message = "proxy_ingress_cidrs must contain IPv4 CIDRs."
  }
}

variable "admin_ingress_cidrs" {
  description = "IPv4 CIDRs allowed to reach the admin API (9000/9443). Empty by default: the admin API stays on loopback and is reached with SSM Session Manager port forwarding. Setting this binds admin to 0.0.0.0 with FERRUM_ADMIN_ALLOWED_CIDRS restricted to these CIDRs plus loopback."
  type        = list(string)
  default     = []

  # Prefixes shorter than /8 are refused as a guard against accidental world exposure (Edge also
  # treats /0 as no allowlist, src/config/env_config.rs:6701-6711). Not a security boundary:
  # private ranges such as 10.0.0.0/8 stay usable; keep the list to your operator networks.
  validation {
    condition     = alltrue([for c in var.admin_ingress_cidrs : can(cidrnetmask(c)) && try(tonumber(split("/", c)[1]), 0) >= 8])
    error_message = "admin_ingress_cidrs must contain IPv4 CIDRs with a prefix of /8 or longer (no /0 catch-all: Edge treats /0 as no allowlist, src/config/env_config.rs:6701-6711)."
  }
}

variable "ssh_ingress_cidrs" {
  description = "IPv4 CIDRs allowed to SSH (22). Empty by default; prefer Session Manager."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for c in var.ssh_ingress_cidrs : can(cidrnetmask(c)) && try(tonumber(split("/", c)[1]), 0) >= 8])
    error_message = "ssh_ingress_cidrs must contain IPv4 CIDRs with a prefix of /8 or longer (guard against accidental world exposure)."
  }
}

variable "egress_cidrs" {
  description = "IPv4 CIDRs instances may connect to (upstreams, release download, Secrets Manager, SSM, database). A gateway proxies to arbitrary upstreams, so the default is unrestricted; narrow it when upstreams and endpoints are known."
  type        = list(string)
  default     = ["0.0.0.0/0"]

  validation {
    condition     = length(var.egress_cidrs) > 0 && alltrue([for c in var.egress_cidrs : can(cidrnetmask(c))])
    error_message = "egress_cidrs must contain at least one IPv4 CIDR."
  }
}

variable "associate_public_ip_address" {
  description = "Give instances public IPv4 addresses. Off by default; instances live in private subnets behind the NLB."
  type        = bool
  default     = false
}

# --- Load balancer ----------------------------------------------------------------------------

variable "http_port" {
  description = "Public HTTP port. The NLB listener, the target group and Edge (FERRUM_PROXY_HTTP_PORT) all use it: there is no port translation."
  type        = number
  default     = 80

  validation {
    condition     = var.http_port >= 1 && var.http_port <= 65535 && floor(var.http_port) == var.http_port
    error_message = "http_port must be an integer from 1 to 65535."
  }
}

variable "https_port" {
  description = "Public HTTPS port (TCP, and UDP for HTTP/3). The NLB listener, the target group and Edge (FERRUM_PROXY_HTTPS_PORT) all use it: Edge advertises HTTP/3 as Alt-Svc h3=\":<FERRUM_PROXY_HTTPS_PORT>\" (docs/http3.md:45-46), so the public and listener ports must match."
  type        = number
  default     = 443

  validation {
    condition     = var.https_port >= 1 && var.https_port <= 65535 && floor(var.https_port) == var.https_port
    error_message = "https_port must be an integer from 1 to 65535."
  }
}

variable "enable_http_listener" {
  description = "NLB TCP http_port -> Edge plaintext proxy on the same port. false sets FERRUM_PROXY_HTTP_PORT=0 (listener off)."
  type        = bool
  default     = true
}

variable "enable_https_listener" {
  description = "NLB https_port -> Edge TLS proxy on the same port (TLS passthrough: certificates live in Edge). Requires FERRUM_FRONTEND_TLS_CERT_*/KEY_* in edge_env or edge_secret_env except in dp mode. false sets FERRUM_PROXY_HTTPS_PORT=0."
  type        = bool
  default     = true
}

variable "enable_http3" {
  description = "Serve HTTP/3: sets FERRUM_ENABLE_HTTP3=true and turns the https_port listener and target group into TCP_UDP so QUIC reaches Edge on the port it advertises."
  type        = bool
  default     = false
}

variable "health_check_mode" {
  description = <<-EOT
    tcp (default): NLB health checks open a TCP connection to each target's proxy port; the admin API
    stays bound to 127.0.0.1 and nothing outside the host can reach it.
    admin-http: NLB health checks GET /health on the admin port 9000 (readiness: 503 while starting,
    draining or dp-stale). Requires binding admin to 0.0.0.0 with FERRUM_ADMIN_ALLOWED_CIDRS limited to
    loopback and the NLB subnets, and a security group rule from the NLB to 9000.
  EOT
  type        = string
  default     = "tcp"

  validation {
    condition     = contains(["tcp", "admin-http"], var.health_check_mode)
    error_message = "health_check_mode must be tcp or admin-http."
  }
}

variable "proxy_protocol_v2" {
  description = "Send PROXY protocol v2 from the NLB to the TCP target groups and configure Edge to require it (docs/client_ip_resolution.md). Unneeded with instance targets, which preserve client IPs; not allowed with HTTP/3."
  type        = bool
  default     = false
}

variable "cross_zone_load_balancing" {
  description = "Enable NLB cross-zone load balancing (inter-AZ data transfer is billed)."
  type        = bool
  default     = true
}

variable "lb_deletion_protection" {
  description = "Enable NLB deletion protection."
  type        = bool
  default     = false
}

variable "deregistration_delay" {
  description = "Seconds the NLB keeps existing flows to a deregistering target. Covers Edge's 30 s default drain and its 78 s worst case (docs/graceful_shutdown.md)."
  type        = number
  default     = 120

  validation {
    condition     = var.deregistration_delay >= 0 && var.deregistration_delay <= 3600
    error_message = "deregistration_delay must be between 0 and 3600."
  }
}

# --- Instances --------------------------------------------------------------------------------

variable "instance_type" {
  description = "EC2 instance type. The architecture (arm64 or x86_64) selects the release asset and the default AMI."
  type        = string
  default     = "c7g.large"
}

variable "ami_id" {
  description = "AMI ID. null resolves the latest Amazon Linux 2023 AMI for the instance architecture from the public SSM parameter at plan time; pin an AMI in production so a new AMI release does not roll the fleet."
  type        = string
  default     = null
}

variable "root_device_name" {
  description = "Root device name of the AMI (/dev/xvda for Amazon Linux 2023, /dev/sda1 for Ubuntu)."
  type        = string
  default     = "/dev/xvda"
}

variable "root_volume_size_gb" {
  description = "Root gp3 volume size in GiB."
  type        = number
  default     = 20
}

variable "ebs_kms_key_arn" {
  description = "Optional customer-managed KMS key for the root volume. null uses the account's EBS default key (aws/ebs). The volume is encrypted either way."
  type        = string
  default     = null
}

variable "key_name" {
  description = "Optional EC2 key pair name. null (default) installs no SSH key."
  type        = string
  default     = null
}

variable "detailed_monitoring" {
  description = "Enable 1-minute EC2 detailed monitoring."
  type        = bool
  default     = true
}

variable "min_size" {
  description = "Auto Scaling group minimum size (0 allowed for a staged bootstrap)."
  type        = number
  default     = 2
}

variable "max_size" {
  description = "Auto Scaling group maximum size."
  type        = number
  default     = 4
}

variable "desired_capacity" {
  description = "Desired capacity when target tracking is disabled."
  type        = number
  default     = 2
}

variable "cpu_target_utilization" {
  description = "Average CPU target for a target-tracking scaling policy (upstream guidance: 60-70 %, docs/infrastructure_sizing.md). null disables scaling and pins desired_capacity."
  type        = number
  default     = 65

  validation {
    condition     = var.cpu_target_utilization == null ? true : (var.cpu_target_utilization >= 10 && var.cpu_target_utilization <= 90)
    error_message = "cpu_target_utilization must be null or between 10 and 90."
  }
}

variable "asg_health_check_type" {
  description = "ELB (default: replace instances the NLB reports unhealthy) or EC2."
  type        = string
  default     = "ELB"

  validation {
    condition     = contains(["ELB", "EC2"], var.asg_health_check_type)
    error_message = "asg_health_check_type must be ELB or EC2."
  }
}

variable "health_check_grace_period" {
  description = "Seconds after launch before health checks count (covers boot, the ~100-120 MB binary download and startup)."
  type        = number
  default     = 300
}

variable "instance_warmup" {
  description = "Seconds an instance refresh waits after a new instance is healthy before continuing."
  type        = number
  default     = 120
}

variable "wait_for_capacity_timeout" {
  description = "How long apply waits for healthy capacity (\"0\" disables waiting)."
  type        = string
  default     = "15m"
}

# --- IAM --------------------------------------------------------------------------------------

variable "enable_ssm" {
  description = "Grant the instance role the minimal Session Manager permissions (ssm:UpdateInstanceInformation and the four ssmmessages channel actions; not AmazonSSMManagedInstanceCore) so Session Manager shell, port forwarding and the Ansible aws_ssm connection work without SSH."
  type        = bool
  default     = true
}

variable "secret_arns" {
  description = "Full ARNs of the Secrets Manager secrets Edge may read (secretsmanager:GetSecretValue is granted on exactly these). Every ARN referenced by edge_secret_env or an aws:// source in edge_env must be listed."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for a in var.secret_arns : can(regex("^arn:aws[a-z-]*:secretsmanager:[a-z0-9-]+:[0-9]{12}:secret:[A-Za-z0-9/_+=.@-]+$", a))])
    error_message = "secret_arns must be full Secrets Manager secret ARNs."
  }
}

variable "secret_kms_key_arns" {
  description = "Customer-managed KMS key ARNs that encrypt those secrets; kms:Decrypt is granted only via Secrets Manager in this region. Not needed for the aws/secretsmanager key."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for a in var.secret_kms_key_arns : can(regex("^arn:aws[a-z-]*:kms:[a-z0-9-]+:[0-9]{12}:key/[A-Za-z0-9-]+$", a))])
    error_message = "secret_kms_key_arns must be KMS key ARNs (arn:aws:kms:<region>:<account>:key/<id>)."
  }
}

variable "iam_permissions_boundary_arn" {
  description = "Optional permissions boundary for the instance role."
  type        = string
  default     = null
}

variable "additional_iam_policy_arns" {
  description = "Extra managed policies for the instance role (for example CloudWatch agent)."
  type        = list(string)
  default     = []
}

# --- Ferrum Edge (passed to terraform/modules/common/edge-cloud-init) ----------------------------

variable "ferrum_edge_version" {
  description = "Ferrum Edge version, e.g. 1.0.1."
  type        = string
}

variable "binary_sha256" {
  description = "arch (x86_64, aarch64) -> sha256 of the release asset."
  type        = map(string)
}

variable "binary_url_base" {
  description = "Release asset directory (null = GitHub release of ferrum_edge_version)."
  type        = string
  default     = null
}

variable "mode" {
  description = "Edge mode: file, database or dp."
  type        = string
  default     = "file"
}

variable "namespace" {
  description = "FERRUM_NAMESPACE."
  type        = string
  default     = "ferrum"
}

variable "edge_env" {
  description = "Non-secret Edge settings (documented FERRUM_* names). The module sets AWS_REGION (overridable), the proxy ports (FERRUM_PROXY_HTTP_PORT/FERRUM_PROXY_HTTPS_PORT from http_port/https_port), admin bind/allowlist and PROXY protocol settings itself."
  type        = map(string)
  default     = {}
}

variable "edge_secret_env" {
  description = "Native-suffix references, e.g. { FERRUM_ADMIN_JWT_SECRET_AWS = \"arn:aws:secretsmanager:...\" }."
  type        = map(string)
  default     = {}
}

variable "resources_yaml" {
  description = "File-mode resources document (travels in user data; no credentials)."
  type        = string
  default     = ""
}

variable "lock_digest" {
  description = "Optional ferrum-stack.lock digest recorded on hosts."
  type        = string
  default     = ""
}
