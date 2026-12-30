# Amazon Web Services

Status: **experimental** (catalog `catalog/providers.yaml`, ADR-0009). Everything below has
passed offline checks:
- `tofu validate` and mocked `tofu test`
- checkov and trivy
- cfn-lint for CloudFormation

**Nothing has been applied to a real AWS account by the Bastion project yet.** The opt-in
procedure is in `tests/terraform/aws/REAL_CLOUD.md`. Items marked *unverified* rest on AWS or
upstream documentation, or on inference, and have not been tested.

Bastion stays provider-native (ADR-0008). It uses AWS services in AWS terms and references what
the customer already runs: VPCs, subnets, databases, hosted zones, EKS clusters.

## Deployment paths

| Path | What | Where |
|---|---|---|
| EC2 fleet | Ferrum Edge release binary on an Auto Scaling group behind an NLB, optional RDS and Route 53 | `terraform/blueprints/aws-vm-fleet` |
| Database for EKS | RDS for PostgreSQL plus an empty URL secret, for the Helm target on EKS | `terraform/blueprints/aws-rds-postgres` |
| Single instance (CloudFormation) | One EC2 instance, same cloud-init content | `cloud-native/aws` (hand-run) |
| EKS | The `ferrum-gateway` chart through the Kubernetes target; AWS-specific settings below | `kubernetes/`, this page |

## Protocol limits: why an NLB with passthrough

| Requirement | ALB | NLB, TLS listener | NLB, TCP / TCP_UDP passthrough |
|---|---|---|---|
| HTTP/3 (QUIC over UDP) | No: ALB listeners are HTTP/HTTPS only, with no UDP | No: TLS listeners are TCP | **Yes**: `TCP_UDP` 443 → Edge listening on 443 (same port) |
| Client mTLS consumer auth in Edge | No: TLS ends at the ALB, and Edge never sees the client handshake (ALB mTLS forwards the certificate in headers, which Edge does not consume) | No: TLS ends at the NLB | **Yes**: Edge terminates TLS |
| SNI routing and TLS/TCP stream proxies in Edge | Partly (HTTP only) | No | **Yes** |
| Client IP at Edge | `X-Forwarded-For` (docs/client_ip_resolution.md:266-290) | PROXY v2 | Preserved with instance targets; PROXY v2 optional for TCP (not QUIC, docs/client_ip_resolution.md:204) |

The EC2 fleet always uses TCP/TCP_UDP passthrough. Two consequences:
- **ACM does not apply.** ACM does not export private keys of Amazon-issued certificates to EC2
  or pods.
- **Edge holds the certificate.** Store the PEM pair in Secrets Manager and point Edge at it with
  `FERRUM_FRONTEND_TLS_CERT_SOURCE=aws://<arn>#cert` and
  `FERRUM_FRONTEND_TLS_KEY_SOURCE=aws://<arn>#key` (ferrum-edge v1.0.1 docs/configuration.md:29,
  133-135).
- Renewal is the customer's. When live reload is enabled, `aws://` TLS sources are re-read
  (`FERRUM_FRONTEND_TLS_LIVE_RELOAD_ENABLED`, `FERRUM_SECRET_REFRESH_INTERVAL_SECONDS`;
  docs/configuration.md:41, 92, 138). Otherwise restart Edge after a rotation.

With HTTP/3, QUIC must be routed by client address (docs/http3.md:1644-1647). The fleet enables
**source-IP stickiness** on the TCP_UDP target group.

**No port translation.** Edge advertises HTTP/3 as `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"`
(ferrum-edge docs/http3.md:45-46). Clients take the port from that header and dial UDP on the
**load balancer** at that port. A 443 → 8443 mapping makes them try UDP 8443 where nothing listens,
and HTTP/3 never takes over from HTTP/2. Edge 1.4.0 can advertise another port
(`FERRUM_HTTP3_ADVERTISED_PORT`), Edge 1.0.1 cannot, and Bastion does not set it. So the load balancer
port, the target port and Edge's listener port are the same:
- The EC2 fleet and the CloudFormation stack listen on 80/443 directly.
- edge-cloud-init lowers `net.ipv4.ip_unprivileged_port_start` so the unprivileged `ferrum` user
  (empty capability set in the canonical unit) can bind them.

## EC2 fleet (aws-vm-fleet)

Details are in `terraform/modules/aws/edge-vm-fleet/README.md`. Key decisions:

- **Host setup.** Instances install `ferrum-edge-linux-<arch>` from the GitHub release after a
  sha256 check, with the canonical unit `vm/systemd/ferrum-edge.service`, byte for byte (shared
  `terraform/modules/common/edge-cloud-init`). Amazon Linux 2023 meets the glibc ≥ 2.34 floor.
  Graviton (`c7g.large`) is the default.
- **Hardening.** IMDSv2 required (hop limit 1), encrypted gp3, no public IP, no SSH key. Access
  is through Session Manager, granted by an inline policy with only the actions AWS documents for
  it (`ssm:UpdateInstanceInformation` and the four `ssmmessages` channel actions), not
  `AmazonSSMManagedInstanceCore` (which also allows `ssm:GetParameter(s)` on every parameter).
- **Ports.** `http_port`/`https_port` (default 80/443) are used by the NLB listener, the target
  group and Edge alike (`FERRUM_PROXY_HTTP_PORT`/`FERRUM_PROXY_HTTPS_PORT`, module-owned). There is
  no translation, for the Alt-Svc reason above.
- **Admin API exposure: none by default.**
  - Admin binds `127.0.0.1` (Edge default).
  - The NLB health check is TCP on the proxy port.
  - The opt-in `health_check_mode = "admin-http"` checks `GET /health` on 9000 for true readiness.
    It binds admin to `0.0.0.0` with `FERRUM_ADMIN_ALLOWED_CIDRS` = loopback plus the NLB subnets,
    and allows 9000 only from the NLB security group.
  - `admin_ingress_cidrs` opens admin to operator CIDRs (prefix `/8` or longer; never `/0`).
- **Rollouts.** ASG instance refresh at 100 % minimum healthy, with auto rollback. A 120 s
  deregistration delay covers Edge's drain (30 s default, 78 s worst case). Do not roll a fleet to a version with a
  database migration, such as from Edge 1.4.0 or older to 1.5.0 or later in `database` or `cp` mode: the rollback would
  start an old version that refuses the migrated database ([upgrade guide](../guides/upgrading.md#before-you-start),
  "Fleets that a blueprint installs").

## RDS for PostgreSQL

`terraform/modules/aws/rds-postgres`:
- `manage_master_user_password`: RDS generates and rotates the master password in Secrets
  Manager, so it never enters Terraform state.
- Encrypted, private, Multi-AZ, deletion protection, `rds.force_ssl = 1`.
- The security group admits only the fleet or EKS security groups.

Edge needs one full connection string (`FERRUM_DB_URL`). The module therefore creates an **empty**
secret for it, and the operator stores a URL with a **dedicated Edge user**: the master password
rotates every 7 days and must not be embedded. See that module's README for the bootstrap
commands.

For server verification, put the regional RDS CA bundle in a secret and use
`FERRUM_DB_TLS_MODE=verify-full` with `FERRUM_DB_TLS_CA_CERT_SOURCE=aws://<arn>`
(docs/configuration.md:372-374).

Aurora PostgreSQL, RDS Proxy and IAM database authentication are not covered. Edge takes a static
URL and documents no IAM-token authentication.

## Route 53

`terraform/modules/aws/dns` creates alias A/AAAA records in an **existing** hosted zone
(`evaluate_target_health = true`). Bastion never creates or delegates zones.

## Secrets Manager and SSM

- **Edge's AWS secret backend is Secrets Manager only.**
  - `_AWS` references use `<secret-name-or-arn>[#<json_key>]` (ferrum-edge FEATURES.md:388).
  - `aws://` sources use `aws://<name-or-arn>[#field][?poll=]` (docs/configuration.md:29, 41).
  - Release binaries are built with `--features cloud-secrets`, which includes `secrets-aws`
    (ferrum-edge `.github/workflows/release.yml:259`, `Cargo.toml:538`).
  - There is no SSM Parameter Store backend (no `aws-sdk-ssm` dependency). Keep Edge secrets in
    Secrets Manager.
- **Reference rules.** Suffixes belong in the environment, not `ferrum.conf`
  (docs/configuration.md:8-9). Setting a base variable together with its suffix fails startup.
- **SSM's role here.** It provides Session Manager (shell and admin port forwarding), the
  Ansible `community.aws.aws_ssm` connection, and the public parameter that resolves the latest
  Amazon Linux 2023 AMI.

### Least-privilege IAM for Edge

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "ReadDeclaredSecrets",
      "Effect": "Allow",
      "Action": "secretsmanager:GetSecretValue",
      "Resource": ["arn:aws:secretsmanager:eu-west-1:111122223333:secret:shop/admin-jwt-AbCdEf"]
    },
    {
      "Sid": "DecryptThroughSecretsManagerOnly",
      "Effect": "Allow",
      "Action": "kms:Decrypt",
      "Resource": ["arn:aws:kms:eu-west-1:111122223333:key/<cmk-id>"],
      "Condition": { "StringEquals": { "kms:ViaService": "secretsmanager.eu-west-1.amazonaws.com" } }
    }
  ]
}
```

- List full ARNs, including the random 6-character suffix. The EC2 fleet refuses a referenced ARN
  that is missing from `secret_arns`.
- The KMS statement is only needed for customer-managed keys.
- Avoid `secretsmanager:ListSecrets` and wildcards.

## EKS

The Kubernetes target deploys the vendored `ferrum-gateway` chart. Two AWS specifics need
attention.

### Identity for `_AWS` / `aws://`: IRSA or EKS Pod Identity

Edge builds its client with `aws_config::load_defaults` (ferrum-edge `src/secrets/aws.rs:19`;
`aws-config` 1.13.0 in `Cargo.lock`). That loads the standard credential chain. Upstream documents
IRSA explicitly (FEATURES.md:386).

- **IRSA.** Create an IAM role trusted by the cluster's OIDC provider for
  `system:serviceaccount:<namespace>:<service account>`, attach the policy above, and annotate the
  chart's service account:

  ```yaml
  serviceAccount:
    create: true
    annotations:
      eks.amazonaws.com/role-arn: arn:aws:iam::111122223333:role/shop-prod-ferrum-edge
  env:
    AWS_REGION: eu-west-1
  ```

- **EKS Pod Identity.** Install the `eks-pod-identity-agent` add-on and run
  `aws eks create-pod-identity-association --cluster-name <c> --namespace <ns> --service-account <sa> --role-arn <role>`.
  No annotation is needed. *Unverified:* Pod Identity uses the container credential provider,
  which `aws-config` 1.13 supports; this is an inference that upstream does not document and
  Bastion has not tested.

**Chart constraint.** The chart reserves `FERRUM_DB_URL`, `FERRUM_ADMIN_JWT_SECRET`,
`FERRUM_CP_DP_GRPC_JWT_SECRET` and the other chart-managed names, *including their
`_AWS`/`_VAULT`/`_AZURE`/`_GCP`/`_FILE` suffixes*, in `env` (vendored `values.yaml:442-449`).
For those three:
- Sync them with **External Secrets Operator** (an `ExternalSecret` from Secrets Manager into a
  Kubernetes Secret).
- Point `database.existingSecret` / `admin.jwtSecret.existingSecret` / `grpc.jwtSecret.existingSecret`
  at the synced Secret.
- `aws-rds-postgres` outputs `url_secret_read_policy_json` for the ESO role.

Non-reserved settings may use `aws://` directly with IRSA or Pod Identity. One example is the
frontend certificate pair (`FERRUM_FRONTEND_TLS_CERT_SOURCE` / `_KEY_SOURCE`), which also makes
the chart publish the HTTPS port (vendored `templates/service.yaml`).

### HTTP/3 needs the Service port to equal the container port

The chart defaults map the Service port 443 to the container port 8443 (`service.httpsPort: 443`,
`ports.proxyHttps: 8443`; vendored `values.yaml:133-135, 566-572`). With the chart of Edge 1.0.1 that
is **the same port translation problem**:
- Edge advertises `Alt-Svc: h3=":8443"`, because the chart sets `FERRUM_PROXY_HTTPS_PORT` from
  `ports.proxyHttps` (vendored `templates/_helpers.tpl:1224-1226`).
- Clients then dial UDP 8443 on the NLB, which only listens on 443, so HTTP/3 never upgrades.
- HTTP/1.1 and HTTP/2 keep working, which hides the problem.

The chart of Edge 1.4.0 sets `FERRUM_HTTP3_ADVERTISED_PORT` to `service.httpsPort`, so its defaults
advertise the published port. The alternatives below work with both charts.

Working alternatives (*the pod-level parts are unverified on EKS*):

1. **Standard ports end to end (recommended).** Edge listens on 443 inside the pod:

   ```yaml
   ports:
     proxyHttp: 80      # FERRUM_PROXY_HTTP_PORT and the container port
     proxyHttps: 443    # FERRUM_PROXY_HTTPS_PORT, TCP and UDP container ports
   service:
     httpPort: 80
     httpsPort: 443
   podSecurityContext:  # merged with the chart's non-root defaults
     sysctls:
       - name: net.ipv4.ip_unprivileged_port_start
         value: "80"
   ```

   The pod runs as UID 65532 with every capability dropped (vendored `values.yaml:537-550`).
   Binding 80/443 therefore needs `net.ipv4.ip_unprivileged_port_start`. Kubernetes treats it as a
   *safe*, per-pod sysctl (allowed without kubelet flags since 1.22). Some container runtimes
   already default it to 0. Check both with your node AMI.
2. **Expose the container port as is.** Set `service.httpsPort: 8443` (and `service.httpPort: 8000`)
   so the advertised port is the published one. Clients then use `https://host:8443`.

With the Edge 1.0.1 chart, do not combine a 443 Service port with `ports.proxyHttps: 8443` when HTTP/3
matters.

### NLB through the AWS Load Balancer Controller (*unverified*)

The chart exposes only `service.type` and free-form `service.annotations`. It has no
`loadBalancerClass`, `loadBalancerSourceRanges` or `externalTrafficPolicy` values. With frontend
TLS and `FERRUM_ENABLE_HTTP3: "true"` it publishes the HTTPS port twice on the same port number: TCP
`https` and UDP `https-quic` (vendored `templates/service.yaml:45-53`). Both target the container
port, which must equal the Service port (above).

The annotation names below come from the AWS Load Balancer Controller v2 documentation. Ferrum
documents no cloud annotations (upstream search: none found). **Not tested by Bastion.** Check
them against the controller version you run.

In `ferrum-stack.yaml`, the target fields `kubernetes.serviceType` and `kubernetes.serviceAnnotations`
set `service.type` and `service.annotations`.

```yaml
service:
  type: LoadBalancer
  httpsPort: 443
  annotations:
    service.beta.kubernetes.io/aws-load-balancer-type: external          # handled by the LB Controller, not the in-tree provider
    service.beta.kubernetes.io/aws-load-balancer-nlb-target-type: ip     # pods as targets
    service.beta.kubernetes.io/aws-load-balancer-scheme: internal        # or internet-facing
    service.beta.kubernetes.io/aws-load-balancer-attributes: load_balancing.cross_zone.enabled=true
    # QUIC needs client-address affinity; Edge needs the client IP (no PROXY protocol over QUIC).
    service.beta.kubernetes.io/aws-load-balancer-target-group-attributes: preserve_client_ip.enabled=true,stickiness.enabled=true,stickiness.type=source_ip,deregistration_delay.timeout_seconds=120
    service.beta.kubernetes.io/aws-load-balancer-healthcheck-protocol: TCP
    service.beta.kubernetes.io/load-balancer-source-ranges: 10.0.0.0/8
tls:
  frontend:                  # in mode file or database, no HTTPS or UDP port without it
    enabled: true
    secretName: ferrum-edge-frontend-tls   # your kubernetes.io/tls Secret
env:
  FERRUM_ENABLE_HTTP3: "true"
ports:
  proxyHttps: 443
podSecurityContext:
  sysctls:
    - name: net.ipv4.ip_unprivileged_port_start
      value: "443"
```

With `ports.proxyHttp` left at 8000, keep `service.httpPort` at 8000 too, or move both to 80 and
lower the sysctl value to 80.

Expected behavior, all *unverified*:
- With a TCP and a UDP Service port on the same number, the controller creates one **TCP_UDP**
  listener and target group. This needs Kubernetes `MixedProtocolLBService` (GA in 1.26) and a
  controller release that supports TCP_UDP for the chosen target type.
- Without the controller, the in-tree AWS cloud provider creates a Classic or Network Load
  Balancer without UDP support. Do not rely on it for HTTP/3.
- The pod's `terminationGracePeriodSeconds` (chart default 110 s) should exceed the
  deregistration delay.

Do not put an ALB Ingress in front of Edge if you need HTTP/3, client mTLS or stream proxies (see
the protocol table).

## Cost drivers

| Area | Main drivers |
|---|---|
| Compute | EC2 instance hours (2 × c7g.large by default); EKS: node capacity and the cluster fee |
| Load balancing | NLB hours plus NLCUs; cross-zone data transfer |
| Network | NAT gateway hours and per-GB processing (`single` vs `per_az`); interface endpoints per AZ; inter-AZ upstream traffic; internet egress |
| Database | RDS instance × 2 with Multi-AZ; gp3 storage (doubled with Multi-AZ); backups beyond the free allowance; Enhanced Monitoring logs |
| Secrets | Secrets Manager per secret-month plus API calls (startup resolution; TLS source polls when live reload is on) |
| Observability | VPC flow logs and RDS log exports in CloudWatch Logs |

## What is unverified

- No AWS resource has been created by the Bastion project. Every claim about apply-time behavior
  rests on AWS and upstream documentation, and on mocked tests:
  - ASG instance refresh
  - NLB TCP_UDP with source-IP stickiness
  - SSM AMI resolution
  - RDS-managed secrets
- EKS Pod Identity support in Edge (an inference from `aws-config` 1.13).
- All AWS Load Balancer Controller annotations and the TCP_UDP merge behavior on EKS.
- The per-pod `ip_unprivileged_port_start` sysctl on EKS node AMIs and container runtimes (the
  chart values above are rendered only, never run).
- Binding 80/443 on Amazon Linux 2023 via `ip_unprivileged_port_start`. This is standard Linux
  behavior (kernel ≥ 4.11) but has not been booted by the project.
- The CloudFormation single-instance stack: lint-clean but never deployed. Whether EC2 rejects
  the unrendered placeholder at `CreateLaunchTemplate` or only at `RunInstances` is not tested.
