# Ferrum Edge on a single EC2 instance (CloudFormation)

Status: **experimental**. The template passes `cfn-lint`, and `tests/terraform/aws/run.sh`
renders it and lints the result. It has never been deployed by the Bastion project (ADR-0009).
For production fleets use the `aws-vm-fleet` Terraform blueprint: Auto Scaling, NLB, instance
refresh.

This is the AWS-native path for teams that use CloudFormation and the AWS CLI rather than
Terraform. It launches one Graviton (or x86) instance. The instance installs the official Ferrum
Edge release binary, verifies its sha256, and runs it under the canonical systemd unit. The user
data is **the same cloud-init document** the Terraform fleets use, rendered from
`terraform/modules/common/edge-cloud-init`.

| File | Purpose |
|---|---|
| `edge-single-instance.yaml` | Template with a user data placeholder. That placeholder is not valid base64, so an unrendered deploy fails. |
| `render.sh` | Renders the user data with edge-cloud-init (`tofu init` + `tofu console` on a provider-less root: no cloud calls) and writes a deployable copy of the template |
| `edge.tfvars.example` | edge-cloud-init inputs: version, checksums, mode, settings, secret references |

What the stack creates:

| Resource | Details |
|---|---|
| Security group | The proxy ports from `ProxyIngressCidr`: TCP `HttpPort` and `HttpsPort` (80/443 in the example), plus UDP `HttpsPort` with HTTP/3. No SSH and no admin port. |
| IAM role and instance profile | Session Manager only (inline policy: `ssm:UpdateInstanceInformation` and the four `ssmmessages` channel actions AWS documents as the minimum; not `AmazonSSMManagedInstanceCore`, which also allows `ssm:GetParameter(s)` on every parameter), plus `secretsmanager:GetSecretValue` on exactly `SecretArns` and `kms:Decrypt` through Secrets Manager on `SecretKmsKeyArns`. Both lists accept full ARNs only (CloudFormation `AllowedPattern`, checked per element): `*` or a partial ARN is refused |
| Launch template | IMDSv2 required (hop limit 1), encrypted gp3 root volume, detailed monitoring, the rendered user data |
| EC2 instance | In an **existing** VPC and subnet, with no public IP by default |

Settings:
- The admin API stays on `127.0.0.1:9000` (Edge default, `FERRUM_ADMIN_BIND_ADDRESS`; ferrum-edge
  docs/configuration.md:178).
- Reach it through Session Manager port forwarding (stack output `AdminTunnelCommand`).

## Walkthrough (AWS CLI)

Prerequisites:
- AWS CLI v2 and the Session Manager plugin.
- OpenTofu (`tofu`) to render the user data. No AWS provider is downloaded, and no credentials are
  used for rendering.
- A VPC and subnet with outbound HTTPS to `github.com` (release download), Secrets Manager and SSM,
  through NAT or VPC endpoints plus a binary mirror (`binary_url_base`).

### 1. Store the TLS certificate and secrets (references only below)

```sh
aws secretsmanager create-secret --name demo/edge-tls \
  --secret-string "$(jq -n --rawfile cert fullchain.pem --rawfile key privkey.pem '{cert:$cert,key:$key}')"
```

ACM certificates cannot be used: TLS terminates on Edge, and ACM does not export private keys of
Amazon-issued certificates. Edge loads the PEMs with `aws://<arn>#cert` and `aws://<arn>#key`
(`FERRUM_FRONTEND_TLS_CERT_SOURCE` / `FERRUM_FRONTEND_TLS_KEY_SOURCE`, ferrum-edge
docs/configuration.md:29, 133-135).

### 2. Write the Edge inputs and render

```sh
cp cloud-native/aws/edge.tfvars.example /secure/workdir/edge.tfvars
$EDITOR /secure/workdir/edge.tfvars   # version, checksums, mode, settings, secret ARNs
cloud-native/aws/render.sh /secure/workdir/edge.tfvars /secure/workdir/edge-single-instance.rendered.yaml
```

Take the checksums from `catalog/products/edge.yaml` (or the release's `.sha256` files).
`render.sh` reads `edge.tfvars` only as a variable definitions file (`tofu console -var-file`):
literal values for edge-cloud-init's own variables, nothing else. It refuses to render when:
- the file is not plain variable assignments (blocks, function calls such as `file()`, references)
  or assigns a name edge-cloud-init does not declare
- edge-cloud-init rejects the inputs (a secret value in `env`, a base variable together with its
  suffix, or a malformed reference)
- the mode is missing a required reference
- the user data exceeds 16 KiB

### 3. Deploy

```sh
aws cloudformation deploy \
  --stack-name demo-dev-edge \
  --template-file /secure/workdir/edge-single-instance.rendered.yaml \
  --capabilities CAPABILITY_IAM \
  --tags managed-by=ferrum-bastion bastion-stack=demo bastion-environment=dev \
  --parameter-overrides \
    BastionStack=demo BastionEnvironment=dev \
    VpcId=vpc-0123456789abcdef0 SubnetId=subnet-0aaaaaaaaaaaaaaa1 \
    ProxyIngressCidr=10.0.0.0/8 \
    SecretArns=arn:aws:secretsmanager:eu-west-1:111122223333:secret:demo/edge-tls-AbCdEf
```

Things to match:
- `HttpPort`, `HttpsPort` and `EnableHttp3` need no override. `render.sh` pins their default and
  allowed value to the rendered user data (`FERRUM_PROXY_HTTP_PORT`, `FERRUM_PROXY_HTTPS_PORT`,
  `enable_http3`), so the security group always opens the ports Edge binds.
- `InstanceType` and `ImageId` must match an architecture that has a checksum (the defaults are
  arm64 / Graviton).
- For x86, pass `ImageId=/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-x86_64`.

### 4. Verify

`CREATE_COMPLETE` means the instance launched, not that Edge is healthy (the template uses no
`cfn-signal`, so the user data stays identical to the Terraform path). Check on the host:

```sh
id=$(aws cloudformation describe-stacks --stack-name demo-dev-edge \
  --query "Stacks[0].Outputs[?OutputKey=='InstanceId'].OutputValue" --output text)
aws ssm start-session --target "$id"
#   sudo systemctl status ferrum-edge
#   sudo journalctl -u ferrum-edge -u cloud-final --no-pager | tail -50
#   curl -s http://127.0.0.1:9000/health
```

Admin API from your workstation:

```sh
aws ssm start-session --target "$id" --document-name AWS-StartPortForwardingSession \
  --parameters 'portNumber=9000,localPortNumber=9000'
```

### 5. Update and delete

- **Change settings or the version.** Re-render and run `aws cloudformation deploy` again. A new
  launch template version **replaces the instance**: there is a short outage, and the private IP
  changes. Use the Terraform fleet if you need rolling updates.
- **From Edge 1.4.0 or older, a newer version migrates the database.** It concerns `database` and `cp` mode, not `file`
  and `dp`. The first instance of 1.5.0 or later migrates the database when it starts, and the old version cannot start
  on it any more, so deploying the old version again is no way back. Before you deploy the new template, let nobody
  write through the admin API and back up the database with its own tools. Replace every gateway that shares the
  database in the same window. To go back, stop all of them, restore that backup, then deploy the old version. The
  [upgrade guide](../../docs/guides/upgrading.md#to-the-products-150-releases) has more. From 1.5.0 to 1.6.0 there is
  no migration.
- **Delete.** `aws cloudformation delete-stack --stack-name demo-dev-edge`. Secrets you created by
  hand are not part of the stack.

## Limitations

- One instance: no load balancer, no Auto Scaling, no zero-downtime updates.
- Clients connect to the listener ports directly. The example uses 80/443. The canonical unit runs
  Edge as the unprivileged `ferrum` user with no capabilities, so edge-cloud-init lowers
  `net.ipv4.ip_unprivileged_port_start` to the lowest listener port. Keep the client-facing port
  equal to `FERRUM_PROXY_HTTPS_PORT`: Edge advertises HTTP/3 as `Alt-Svc: h3=":<that port>"`
  (ferrum-edge docs/http3.md:45-46). A port-translating proxy in front breaks HTTP/3 discovery.
- No IPv6 rules.
- The rendered template embeds the env file (setting names and secret references, no values).
  Still, treat it as configuration and keep it out of public places.
- `ferrum-bastion render` does not produce this template yet. It is a hand-run path.
