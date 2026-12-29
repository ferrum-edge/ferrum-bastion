# AWS real-cloud qualification (opt-in)

`run.sh` never touches AWS. It uses mocked providers, `plan`-free evaluation and static scanners.
This document describes the **manual, opt-in** procedure that moves an AWS blueprint toward
`qualified` under ADR-0009. No run has been recorded yet, so the AWS blueprints stay
`experimental`.

Only a person with an AWS account they are allowed to spend money in should do this. Never run it
from CI with long-lived keys, and never in an account that holds anything else.

## 1. Isolated account and guard rails

1. Use a **dedicated sandbox account**, for example an AWS Organizations member account under a
   sandbox OU. Do not use a production account or a shared development account.
2. Give it an **AWS Budgets** budget with an alert at a low threshold (USD 20, for example) and an
   action that applies a deny-all SCP or IAM policy at 100 %.
3. Authenticate with short-lived credentials: IAM Identity Center (`aws sso login`) or an assumed
   role with a 1-hour session. Never use access keys in files.
4. Pick one region and keep everything in it.

## 2. Tag everything with a TTL

Every taggable resource gets the blueprint's ownership tags. Add a run ID and an expiry through
`labels`:

```hcl
labels = {
  "bastion-qualification" = "aws-vm-fleet-20261206T1200Z"  # unique run id
  "bastion-ttl"            = "2026-12-06T16:00:00Z"         # delete after this time
  "cost-center"            = "ferrum-bastion-qa"
}
```

A scheduled sweeper should delete resources whose `bastion-ttl` has passed: the account's own
Lambda, or `aws-nuke` with a tag filter. That way a crashed run cannot keep billing.

## 3. Run

Use a copy of the rendered layout (`infrastructure/blueprints/<blueprint>` next to
`infrastructure/modules`) with local state in the run directory:

```sh
export AWS_PROFILE=bastion-sandbox AWS_REGION=eu-west-1
cd infrastructure/blueprints/aws-vm-fleet
tofu init -input=false
tofu plan -input=false -out=qual.tfplan -var-file=qual.tfvars
tofu show qual.tfplan            # review: only tagged resources, nothing outside the run
tofu apply -input=false qual.tfplan
```

Scenarios to cover, each with recorded evidence (command output, redacted):

| Scenario | Evidence |
|---|---|
| Greenfield VPC, file mode, 2 instances, internal NLB | ASG `InService` 2/2, target health `healthy`, `curl` through the NLB from inside the VPC |
| Brownfield VPC (pre-created by a separate root) | `network_created = false`, and the pre-created VPC unchanged (`tofu plan` of that root shows no changes) |
| HTTP/3 | Listener and target group are `TCP_UDP` on 443 → 443. An HTTP/2 response through the NLB carries `Alt-Svc: h3=":443"`. An HTTP/3 request to the NLB succeeds (`curl --http3-only`) with the frontend certificate loaded from `aws://`. On a host, `ss -ltnu` shows Edge bound to 80/443 as user `ferrum`, and `sysctl net.ipv4.ip_unprivileged_port_start` returns 80. |
| `health_check_mode = admin-http` | Targets healthy; port 9000 unreachable from outside the NLB subnets |
| `create_database = true` with the staged bootstrap | Edge starts in database mode after the URL secret is populated; admin API works over SSM port forwarding |
| Instance refresh | A version or AMI change rolls the fleet with no failed requests from a steady `curl` loop |
| Secrets | Instances read only the listed ARNs (an unlisted secret is denied); `tofu show -json` contains no password |

## 4. Destroy and verify cleanup

```sh
# The database has deletion protection: turn it off with an apply first.
tofu apply -input=false -var-file=qual.tfvars -var database_deletion_protection=false
tofu destroy -input=false -var-file=qual.tfvars
```

Then prove that nothing with the run ID is left, across **all** regions (the Resource Groups
Tagging API is regional):

```sh
run=aws-vm-fleet-20261206T1200Z
for region in $(aws ec2 describe-regions --query 'Regions[].RegionName' --output text); do
  aws resourcegroupstaggingapi get-resources --region "$region" \
    --tag-filters "Key=bastion-qualification,Values=$run" \
    --query 'ResourceTagMappingList[].ResourceARN' --output text
done
```

The expected output is empty. The tagging API can list recently deleted resources for a while, so
check each ARN it reports with its own `describe-*` call before calling the run dirty. Also check
the leftovers that the tagging API does not cover or that outlive a destroy:

- RDS final snapshots: `aws rds describe-db-snapshots --snapshot-type manual`, named
  `<identifier>-final`. Delete them deliberately.
- Secrets Manager secrets pending deletion (7-day recovery window):
  `aws secretsmanager list-secrets --include-planned-deletion`.
- CloudWatch log groups: VPC flow logs and RDS exports.
- Released Elastic IPs and ENIs.

## 5. Record the result

Add the evidence (versions, region, scenario table with pass/fail, cleanup output) to
`docs/STATUS.md`, following ADR-0009. Leave the blueprints `experimental` until every scenario
above has passed and its evidence is recorded.
