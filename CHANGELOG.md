# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- The licensing documents say that Ferrum Alloy and Ferrum Anvil are Apache-2.0 on `main` and in every release
  after 1.7.0. Bastion's own license, the releases that the suites pin and existing locks do not change.

### Fixed

- **VM targets: a deployment that was cut off could leave the old version running.** If `deploy` ended after it had
  installed a new Edge, Foundry or Nexus, or new settings, and before it restarted the service, the next `deploy` found
  nothing to change and reported success. The same happened when it ended after it had installed a new resources
  document (`configFile`) and before Edge loaded it: Edge kept serving the previous routes, consumers and policies.
  `deploy` now restarts or reloads a service that still runs with what was installed before. `verify` fails on such a
  service, and also when somebody changed its unit, an env file or the document by hand. Deploy again in that case.
  For this, `deploy` keeps one file per service on the host, `/etc/ferrum/.bastion-service-<edge|foundry|nexus>.json`,
  which only root can read. It has a keyed digest of each file that the service was started with, and no secret value.
  The first `deploy` writes it and restarts nothing for it. `destroy` removes it.
  A `deploy` now fails if, while it restarts or reloads the service, one of these files changes or another `deploy` gets
  ready to restart or reload the same service. Deploy again in that case.

### Added

- CI now deploys Foundry, Nexus and the Edge container method to a host with the Ansible roles (job `ansible-containers`,
  `make test-ansible-containers`). It also leaves each service on earlier settings and on an earlier image, and checks that
  `verify.yml` refuses it and `site.yml` restarts it. Until now CI ran the Edge binary method only. The test installs the
  products on the machine it runs on, so it refuses to run outside a GitHub-hosted runner.

## [1.7.0] - 2027-01-01

New stacks start on suite `2027.01.0`, the 1.7.0 releases of the Ferrum products.

**Before you update from 1.6.0:**

- **Upgrade gateways with certain AI plugins soon.** In Edge 1.6.0 and older, one AI request can use up the memory of
  the gateway, on a route with `ai_semantic_cache`, or with `ai_semantic_firewall` and request inspection
  ([GHSA-7qw3-mh9h-85g8](https://github.com/ferrum-edge/ferrum-edge/security/advisories/GHSA-7qw3-mh9h-85g8)). Edge
  1.7.0 has the fix, and only suite `2027.01.0` has Edge 1.7.0. A new Bastion alone does not change the gateway. Until
  you upgrade, lower the request body limit on these routes.
- **Run `ferrum-bastion lock` once per stack**, also when the stack stays on its suite, review and commit the result,
  and deploy it. Every lock pins the Foundry and Nexus charts that Bastion maintains, and those changed, so the
  commands that need a lock refuse one written by 1.6.0 (exit 3). With `promotesFrom`, production accepts the new lock
  after staging deployed and verified it. On Kubernetes the next deployment restarts Foundry and Nexus, not PostgreSQL.
- **Moving a stack from suite `2026.12.3` to `2027.01.0` migrates no database.** Stop Nexus and back up both databases
  together first all the same, and follow the [upgrade guide](docs/guides/upgrading.md#to-the-products-170-releases).
  Going back to 1.6.0 works without a restore and keeps what was written since the upgrade. A stack can also stay on
  `2026.12.3`, which 1.7.0 supports, but then its gateway does not get the fix above. One on `2026.12.2` moves to
  `2026.12.3` first.
- **Azure: apply, then reimage.** The unit that fetches Key Vault secrets has a fix, which reaches only instances that
  are provisioned anew. The next plan of an `azure-vmss-fleet` with `edge_secrets` shows a change of the scale set's
  model. Apply it first, then reimage the instances, one batch at a time
  ([how](terraform/blueprints/azure-vmss-fleet/README.md#upgrades)). Create a standalone VM of `cloud-native/azure`
  again, from newly rendered custom data.
- **Breaking:** a production deployment can be refused (BST-5103) because Bastion now reads runs in the history that
  were lost before. Deploy and verify the environment that it promotes from again.
- **Breaking:** a coordination Lease that names another run but has no duration now blocks `deploy` and `destroy`
  (BST-5002). Check that no other run is active, then use `deploy --force-unlock`. Bastion always writes a duration.
- **Breaking:** two changes of the secret behind `nexusSecretKey`, and `destroy` after a first attempt that failed
  early, stop with BST-6113 when Helm's history does not show clearly that Nexus was never deployed. "Fixed" below has
  the cases.

**What the products of the new suite change:**

- **Edge 1.7.0 changes only AI plugins.** Their rules read more of a request and an answer, such as cited sources, so
  they can refuse or redact what 1.6.0 let through, and `ai_semantic_firewall` sends this text to its embedding
  provider. `ai_tool_governor` now also decides about custom tools of the OpenAI Responses API. `ferrum-edge validate`
  cannot see these changes. Bastion configures no AI plugin, but your own gateway configuration can: read the
  [upgrade guide](docs/guides/upgrading.md#to-the-products-170-releases) first. Edge and Nexus have no database
  migration from 1.6.0.
- **Nexus 1.7.0 gives up on an email after five attempts** that ended without a recorded outcome, and marks it `failed`.
  1.6.0 retried it without limit. Emails that 1.6.0 left in the queue after five attempts are marked too, each when its
  next attempt is due and SMTP is configured.
- **`ferrum-migrate` 1.7.0 refuses or reports settings that earlier versions lost without a word**, for example an NGINX
  `include`, so `integrations/migration/onboard.sh` stops there more often (exit 4). Some NGINX routes no longer pass
  WebSocket upgrades, and only the warning `nginx-websocket-unknown` in the report says so. Read the report also when
  the script does not stop.
- **A GitForgeOps repository made from the template of 1.6.0 or older updates to 1.7.0 in two pull requests**, because
  the old dependency audit refuses the new `Cargo.lock`. GitForgeOps describes both in `docs/template-updates.md`.

### Added

- Suite `2027.01.0`: Edge, Foundry, Nexus, GitForgeOps, Anvil, Alloy and Migration 1.7.0 with
  `contracts-edge-1.7.0`. The older suites stay available.
- The [upgrade guide](docs/guides/upgrading.md#to-the-products-170-releases) describes the move to the 1.7.0 products:
  what the AI plugins of Edge newly read, and the way back without a restore.
- Suite 2027.01.0 upgrades in place from 2026.12.3. The upgrade and the recovery were rehearsed on Docker Compose, on a
  one-node kind cluster and on two systemd containers as VM targets, not on real VMs, managed databases or in a cloud
  ([record](docs/qualification/2027-01-01-suite-upgrade.md)).
- Tests for the scripts of the pipeline templates (`bastion-plan.sh`, `bastion-deploy.sh`, `cluster-login.sh`), for the
  unit that fetches the Key Vault secrets of an Azure fleet, and for further failure cases of the CLI, the installer,
  the migration helpers and the GitForgeOps bootstrap.

### Changed

- The agent guide says how to handle CodeRabbit findings before a pull request is ready, and the
  dispatch skills and worker briefs point to it.

### Fixed

- A run recorded after a history entry that was cut off (the earlier run was killed, or the disk was full, while it
  wrote) was lost together with that entry. If it was a deployment that never finished, the promotion check passed
  without it. The new entry now starts on its own line, and the complete entries on a line that an earlier version
  damaged this way are read again. `history` can therefore show runs that were missing, and a promotion can be refused
  because of them until its source environment is deployed and verified again.
- Three steps need a Helm history that shows no deployed Nexus: correcting the `externalSecret` mapping of
  `nexusSecretKey` after a first attempt that never got as far as Nexus, returning to that mapping after a move to
  another source was interrupted before Nexus was installed, and `destroy` of a first attempt whose synced key is not
  usable. Bastion went on when `helm history` failed with any "not found", such as a missing credential plugin of the
  kubeconfig, and when it succeeded without telling: no revisions, a status such as `unknown`, or only later ones (Helm
  leaves out revisions that it cannot decode). Now it goes on only with Helm's own `release: not found`, or with a
  history that starts at revision 1, has no gap and holds nothing but failed and pending attempts; anything else stops
  with BST-6113, in `destroy` too. Bastion cannot notice when Helm leaves out only the last revisions. That Helm keeps
  no history does not prove that Nexus never existed, so the other checks of these steps still apply. Moving the same
  key between sources that Bastion can verify does not depend on this.
- When the generated `ferrum-cp-grpc-tls` Secret was lost, a deployment that stopped between writing it again and
  updating `ferrum-cp-grpc-ca` left data planes with the CA of the earlier chain, and later deployments kept it. A
  deployment now replaces a `ferrum-cp-grpc-ca` of its own that does not hold the CA of `ferrum-cp-grpc-tls`. One that
  holds it, alone or in a bundle, is kept, and a Secret that Bastion does not own is still refused. If you replaced the
  certificate in `ferrum-cp-grpc-tls` by hand, put the new CA into its `ca.crt` too, or the next deployment brings the
  old CA back. Restart data planes that do not connect afterwards.
- A coordination Lease that names another run but has no duration counted as expired, so the next `deploy` or `destroy`
  took it over at once. It now counts as held, as in the generated `deploy.sh` and `uninstall.sh`, until
  `deploy --force-unlock` takes it over. Bastion always writes a duration, so this concerns only a Lease that something
  else changed.
- `pipelines/scripts/bastion-plan.sh` without `BASTION_STATE_DIR`, and `cloud-native/gcp/deploy.sh` without `--secret`,
  stopped with "unbound variable" in the Bash 3.2 of macOS.
- When a generated TLS certificate of the Compose store had lost its key, a run that was cut off while it replaced the
  two files could leave the old certificate next to the new key, and every later deployment used them as a pair. The old
  certificate is now removed first. A complete pair is still reused as it is. If Edge reports that the two do not match,
  delete `edge-frontend-tls.crt` and `edge-frontend-tls.key` in the store and deploy again.
- The unit that fetches Key Vault secrets on Azure (the scale set blueprint and the standalone VM of
  `cloud-native/azure`) stored a cut-off value when the system accepted only a part of a write. The script is part of
  the custom data, which Azure applies when it provisions an instance: the next plan of a fleet with `edge_secrets`
  shows a change of the scale set's model. Apply it first, then reimage the existing instances, one batch at a time, so
  that they get the fix ([how](terraform/blueprints/azure-vmss-fleet/README.md#upgrades)). A standalone VM gets it only when it is
  created again from newly rendered custom data.
- The GitForgeOps bootstrap accepted an environment that inherits itself or an unknown environment when that environment
  names its own Edge namespace, and an `inherits` without a value. The CLI refuses such a stack.
- `onboard.sh` took `FERRUM_PROXY_HTTP_PORT=00` for a listener that a Compose target can provide. Like `0`, it disables
  the plaintext listener.

## [1.6.0] - 2026-12-30

New stacks start on suite `2026.12.3`, the 1.6.0 releases of the Ferrum products.

**Before you update from 1.5.0:**

- **Run `ferrum-bastion lock` once per stack**, also when the stack stays on its suite, review and commit the result,
  and deploy it. Every lock pins the Foundry and Nexus charts that Bastion maintains, and those changed, so the
  commands that need a lock refuse one written by 1.5.0 (exit 3). With `promotesFrom`, production accepts the new lock
  after staging deployed and verified it. On Kubernetes the next deployment restarts Foundry and Nexus, not PostgreSQL.
- **Moving a stack from suite `2026.12.2` to `2026.12.3` migrates the Nexus database, and only a backup leads back.** The
  Nexus 1.6.0 server does not start on an existing database until its migrate command has run, and Nexus 1.5.0 does not
  start on a migrated one. **Bastion runs neither the migration nor the restore.** Stop Nexus and back up both databases
  together before the first `deploy`, which then stops at Nexus until you have run the migrate command. Follow the
  [upgrade guide](docs/guides/upgrading.md#to-the-products-160-releases). A stack without Nexus has no migration. A
  stack can also stay on `2026.12.2`, which 1.6.0 supports; one on `2026.12.1` moves to `2026.12.2` first.
- **Breaking:** `validate`, and with it every command that deploys, refuses a target that lists two `vm.hosts` entries
  with the same name (BST-1012). List all groups of a host in one entry.

**What the products of the new suite change:**

- **Edge 1.6.0 refuses configurations that 1.5.0 accepted**: some HTTPRoute matches, Istio and mesh resources, plugin
  settings in FIPS mode, and AI requests. The profiles, charts and examples of Bastion use none of them, but your own
  gateway configuration can. The [upgrade guide](docs/guides/upgrading.md#to-the-products-160-releases) says how to
  check it before you upgrade. Edge has no database migration from 1.5.0.
- **`ferrum-migrate` 1.6.0 ends with exit 4 for many inputs that 1.5.0 converted with exit 0**, so
  `integrations/migration/onboard.sh` stops there more often (exit 4). Read the report before you use
  `--accept-review-required`.
- **A GitForgeOps repository made from the template of 1.5.0 or older updates to 1.6.0 in two pull requests**, because
  the old check refuses the new workflow. GitForgeOps describes both in `docs/template-updates.md`.
- **The `ferrum-mesh` chart** of Edge 1.6.0, which Bastion ships but does not install, takes a digest for every image
  variant and extra volumes for the east-west gateway. The threshold of its alert for an expiring certificate is now
  1200 seconds by default, not 604800.

### Added

- Suite `2026.12.3`: Edge, Foundry, Nexus, GitForgeOps, Anvil, Alloy and Migration 1.6.0 with
  `contracts-edge-1.6.0`. The older suites stay available.
- The [upgrade guide](docs/guides/upgrading.md#to-the-products-160-releases) describes the move to the 1.6.0 products:
  the database migration of Nexus, and what Edge newly refuses.
- Suite 2026.12.3 upgrades in place from 2026.12.2. The upgrade and the recovery were rehearsed on Docker Compose, on a
  one-node kind cluster and on two systemd containers as VM targets, not on real VMs, managed databases or in a cloud
  ([record](docs/qualification/2026-12-30-suite-upgrade.md)).
- [Stack file reference](docs/stack-file.md): every field of `ferrum-stack.yaml` with type, default and effect, and
  an example per secret source. It is generated from the descriptions in the JSON Schema (`make docs`).
- `validate` warns (BST-3089) when `frontendTls`, `admin.tls` or `grpcTls` sets `caFile`: no target type uses it.
  The stack still deploys as before.
- The sample `kubernetes/manifests/externalsecrets/externalsecrets.yaml` has the three Secrets that the
  `distributed` values profile reads: `ferrum-edge-dp-credentials`, `ferrum-cp-grpc-tls` and `ferrum-cp-grpc-ca`
  (`ca.crt` only).
- Each Terraform blueprint README has an "Operator permissions" section: what the identity that runs OpenTofu or
  Terraform needs, with the condition for each optional part. `terraform/README.md` lists the permissions for the state
  backend. The lists follow from the resources and were not tried on a real account.
- The Azure and Google Cloud Terraform modules have READMEs with their inputs, outputs and an example.

### Changed

- The [CLI reference](cli/README.md#diagnostics) lists every diagnostic code, and the
  [render contract](docs/architecture/render-contract.md) every parameter that the CLI writes.
- `gitops/gitforgeops/bootstrap.sh --stack FILE` takes the Edge namespace from `products.edge.namespace`. A
  `--namespace` that contradicts the stack is refused (exit 2); before, it was only noted, and without the option
  the script used `ferrum` whatever the stack said. When a requested environment overrides the namespace, directly or
  through `inherits`, the script stops with exit 2, unless `--namespace` gives the one that all requested environments
  have. It also refuses a stack in which the namespace variable of an instance fleet (`ferrum_namespace` of
  `aws-vm-fleet`, `namespace` of `azure-vmss-fleet` and `gcp-mig-fleet`; `ferrum` when unset) differs from the Edge
  namespace of its environment.
- **Breaking:** `validate` refuses two `vm.hosts` entries with the same name in one target (BST-1012): the inventory
  kept only the last address, and acceptance and `status` used the first. List all groups of a host in one entry.
  `destroy` still works with such a stack.
- `integrations/migration/onboard.sh` takes the container path when `--eval-network`, `--edge-image`, `--mount`,
  `--secret-env-file` or a `--ready-timeout` below 10 is given, because the `ferrum-bastion` path cannot apply
  them; before, it dropped them. `--deploy-via bastion` together with one of them is refused (exit 2). On the
  `ferrum-bastion` path, a given `--ready-timeout` is passed on as `--timeout`.
- `onboard.sh` also takes the container path when the conversion has a setting that a Compose target ignores, for example
  `FERRUM_TRUSTED_PROXIES`; before, the `ferrum-bastion` path dropped it. `--deploy-via bastion` is then refused
  (exit 6).
- The Google Cloud `network` module, and with it `gcp-mig-fleet`, refuses `existing_subnetwork_self_link` without
  `existing_network_self_link`. Before, the plan was accepted and created a new VPC next to the existing subnetwork.
- [Making a release](docs/guides/releasing.md) and the [implementation status](docs/STATUS.md) record that 1.5.0 was
  published, and that the job which creates the draft release, corrected after 1.4.0, passed. The
  [website notes](docs/website-integration.md) describe the 1.5.0 product page.

### Fixed

- With `products.anvil.acceptance`, a VM target in cp-dp mode could be tested at a control-plane host, which has no
  proxy listener. Acceptance and the `proxyUrl` of `status` now use the first host that runs the proxy. A target with
  only control planes, with `vm.inventoryFile`, or with a blueprint fleet that has `enable_http_listener: false`, is
  reported `skipped` with its own reason, and `doctor` asks for Anvil only when a selected target can have a proxy
  address.
- Anvil is no longer run against a VM target whose hosts did not pass `verify.yml` (ownership, a missing host, a changed
  machine identity, a failed health check). Acceptance is reported `skipped`. The same holds when the deployed stack
  lists the host that runs the proxy more than once with different addresses, which an earlier version accepted.
- `proxyUrl`, acceptance and the control-plane URLs of data planes put an IPv6 host address in brackets.
- Load tests of the CLI (`products.anvil.load.enabled` with `--allow-load-test`) get the caller's
  `BASTION_ANVIL_OPENAPI`. Before, they always failed, because the variable did not reach the acceptance script. Without
  it, the load test fails with a message that names it. A document that names `servers` for a path or an operation, or
  has a path that does not start with `/`, is refused before Anvil starts, because its requests could go elsewhere than
  to the gateway. This does not cover redirects: Anvil follows them, also to another host. The timeout of the
  acceptance run now includes the requested duration of the load.
- A failed Anvil acceptance run reports the reason that the acceptance script gives; it was empty before.
- BST-6106 also says so when the value of `aws.jsonKey` is there but is not a string.
- `onboard.sh --ready-timeout` reads a value with leading zeros as decimal.
- Hints that named something that does not exist: BST-6112 gave 64 characters for a generated secret (it is 48),
  BST-3076 named the role `dp` (it is `data-plane`), and BST-3017 named the AWS blueprint's variable for Azure and
  Google Cloud fleets too. The BST-3076 hint now says that a data plane needs a VM control plane, and BST-3017 gives the
  form that the AWS blueprint accepts.
- The AWS load balancer example had the key `service` twice, so its type and annotations were lost. The AWS, Azure and
  Google Cloud examples now turn frontend TLS on, without which the chart publishes no HTTPS or UDP port.
- `onboard.sh` no longer writes a `caFile` that nothing reads into the evaluation stack.
- When a host's ownership record lacks only the target (it is managed, names the same stack and environment, and the run
  has a target), the refusal of the `ferrum_host` role suggests `-e bastion_adopt_legacy_target=true` instead of
  `bastion_adopt_host=true`, which skips the whole comparison. The Ansible README and the role's argument specs describe
  the target.
- The stack-file fragment in the `azure-vmss-fleet` README left out the SSH key and the TLS secrets, so its plan was
  refused. The fragments for AWS and Google Cloud show the database, admin and TLS secrets as well.
- The documentation now says that the Azure and Google Cloud blueprints need OpenTofu or Terraform 1.11 and that
  `doctor` does not check it, that Cloud SQL credentials are stored in two secrets, which Google Cloud resources
  carry no labels, that blueprint-installed fleets do not get `spec.secrets`, and that `site.yml` restarts one
  host at a time.
- The documentation promised too much in four places. A native secret reference keeps only Edge's copy of that one value
  off the host: Foundry and Nexus still get the values they share with Edge. Only resources that support tags or labels
  carry the ownership tags. With `key_vault_access_scope = "vault"`, the Azure fleet identity can read the whole vault. An
  existing identity that a fleet reuses keeps the permissions it already has.
- The import examples for an existing network in the Azure and Google Cloud READMEs used names that made the plan replace
  the network. They now use the names that the modules generate.
- Where the teardown of the cloud qualification script asks you to look for resources that are left, it names two
  searches, by the run label and by the generated resource names, because some Google Cloud resources carry no
  labels. The AWS names include the one without a suffix and the shortened prefix that a long run label leads to.

## [1.5.0] - 2026-12-29

New stacks start on suite `2026.12.2`, the 1.5.0 releases of the Ferrum products.

**Before you update from 1.4.0:**

- **Run `ferrum-bastion lock` once per stack**, also when the stack stays on its suite, review and commit the result,
  and deploy it. Every lock pins the Foundry, Nexus and evaluation PostgreSQL charts that Bastion maintains, and those
  changed, so the commands that need a lock refuse one written by 1.4.0 (exit 3). With `promotesFrom`, production
  accepts the new lock after staging deployed and verified it. On Kubernetes the next deployment restarts Foundry and
  Nexus, not PostgreSQL. Do this before you move the stack to another suite: going back from the move needs a lock
  that this version accepts.
- **Moving a stack from suite `2026.12.1` to `2026.12.2` migrates its databases, and only a backup leads back.** Edge 1.5.0
  and Nexus 1.5.0 have the first database migrations of the 1.x line, and 1.4.0 of either does not start on a migrated
  database. Stop Nexus and back up both databases together before the first `deploy`. With Nexus, that `deploy` stops
  at Nexus until you have run its migrate command. Follow the
  [upgrade guide](docs/guides/upgrading.md#to-the-products-150-releases). A stack can also stay on `2026.12.1`, which
  1.5.0 supports; one on `2026.12.0` moves to `2026.12.1` first.
- **If you copied the Flux example**, remove `upgrade.remediation` from the `ferrum-edge` release before you move
  to Edge 1.5.0. It rolls a failed upgrade back to the old Edge, which refuses the migrated database.

### Added

- Suite `2026.12.2`: Edge, Foundry, Nexus, GitForgeOps, Anvil, Alloy and Migration 1.5.0 with
  `contracts-edge-1.5.0`. The older suites stay available.
- Suite 2026.12.1 upgrades in place from 2026.12.0. The upgrade and the recovery from a backup were rehearsed on
  Docker Compose and on a one-node kind cluster, not on VMs or in a cloud
  ([record](docs/qualification/2026-12-26-suite-upgrade.md)).
- Suite 2026.12.2 upgrades in place from 2026.12.1. The upgrade and the recovery were rehearsed on Docker Compose, on a
  one-node kind cluster and on two systemd containers as VM targets, not on real VMs, managed databases or in a cloud
  ([record](docs/qualification/2026-12-29-suite-upgrade.md)).
- The [upgrade guide](docs/guides/upgrading.md#to-the-products-150-releases) describes the database migrations of
  Edge and Nexus 1.5.0, how to check that Nexus applied its own, and what happens to data planes on their own
  targets meanwhile.

### Changed

- A suite release pins its third-party images (PostgreSQL, oauth2-proxy, nginx) itself. A release that only moves
  such an image is a new suite and leaves the locks of stacks on other suites valid. Suites 2026.12.0 and 2026.12.1
  keep their images.
- The rendered `README.bundle.md` of a Compose target names no image pins any more, so it differs once from the
  one 1.4.0 rendered.
- The [upgrade guide](docs/guides/upgrading.md) has commands for validation, backup and restore that act only on
  the stack's own Compose project or cluster, a check of which database each product uses, and a section for a
  deployment that was cut off.
- When Helm refuses a release that a killed run left pending, BST-6004 says how to clear it.
- `gitops/gitforgeops/bootstrap.sh --stack` refuses a stack whose suite pins another GitForgeOps release (exit 3). The
  script copies one release, and a GitForgeOps release supports only the Edge of its own suite.
- The Alloy reference service's Edge resources are the output of the Alloy CLI. The GitForgeOps tree holds a
  credential-broker placeholder instead of the collector's address; seed it before the first `gitforgeops plan`
  ([Alloy integration](integrations/alloy/README.md)).
- `make check` runs `test-terraform` too, and lists what it skipped and what it does not cover.

### Fixed

- The Flux example no longer rolls a failed Edge upgrade back.
- The upgrade steps in the Nexus chart's README and notes backed up before Nexus was stopped, and left out Edge.
- The migration onboarding report named the catalog's Anvil version, not the one that ran.
- The Compose README, the cloud templates' READMEs and the VM fleet module said nothing about database migrations. They
  now name the backup, and warn that a rolling or automatic rollback puts an old Edge on a migrated database.
- The texts of the evaluation PostgreSQL chart said that it creates its databases on the first start only. It creates
  missing ones at every pod start (#150).
- The upgrade guide said to never lock again when going back. A lock written by an older Bastion is stale then, and
  `deploy` refuses it. The guide now brings the lock up to date before the upgrade.
- The upgrade guide's one-off unit for the Nexus migration on a VM ended as failed although the migration had worked.
- `ferrum-bastion build nexus` under a umask such as 027 or 077 built an image in which Nexus does not start on a VM.
- On macOS, `make test-terraform` and the Helm and Terraform linters could pass although one step failed.
- The Alloy integration test could remove containers, a network or an image that it had not created.
- `make check` and `make security` reported secrets in git-ignored build output. They now scan the files that can
  be committed, new ones included.
- The Compose end-to-end test left an empty anonymous volume.
- The release workflow's last job failed before it created the draft: it asked GitHub for
  `commits/tags/NAME`, which GitHub answers with HTTP 422. It now asks for `commits/refs/tags/NAME`. The
  draft of 1.4.0 was created by hand from the files that the workflow had built and signed
  ([releasing](docs/guides/releasing.md)); the published files are not affected.

### Security

- Updated `serde_json` to `1.0.157` in the Alloy reference service's `Cargo.lock` (RUSTSEC-2026-0649 and
  RUSTSEC-2026-0650), and `serde` to `1.0.230` because `1.0.229` was yanked.

## [1.4.0] - 2026-12-26

The first public release. Ferrum Bastion deploys the Ferrum products on infrastructure you already
run, from one file, `ferrum-stack.yaml`, with Docker Compose, Helm, Ansible and OpenTofu/Terraform. It
carries the version of the products it was released with; there is no 1.0 to 1.3.

What it does:

- **One suite of pinned products.** New stacks start on suite `2026.12.1`: Edge, Foundry, Nexus and the
  other Ferrum products at 1.4.0, by image digest or checksum, in a lockfile you review and commit.
- **Plan, deploy, check.** `plan` shows the steps, `deploy` runs the native tools and can resume after a
  failure, and `verify` and `drift` compare what runs with what was deployed. What could not be checked
  is reported as not checked, never as healthy.
- **Protected environments.** Promotion from another environment, maintenance windows, explicit
  confirmation, and deletion of data only when asked.
- **Programs** for Linux (glibc 2.28 or later) and macOS 15 on Intel and ARM, and an archive with the
  bundles and the documentation. Checksums are signed. See
  [installation](docs/guides/installation.md).

What to know before you use it:

- Docker Compose, Kubernetes and Linux hosts are **partial**: some operations ran on real Docker and on
  a real kind cluster, and the Ansible role for Linux hosts ran in a systemd container. AWS, Azure and
  Google Cloud are **experimental**: the project has never applied them. No target is qualified.
  [Implementation status](docs/STATUS.md) lists what was exercised.
- There is **no upgrade between suites** yet, and no backup or rollback command
  ([upgrading](docs/guides/upgrading.md)).
- Nexus publishes no image: `ferrum-bastion build nexus` builds one.
- Only the newest release gets fixes. What stays compatible within 1.x is in the
  [support policy](docs/support-policy.md).

The entries below are the history of the work before this release. No earlier version was published, so
they change no installation.

### Added

- `verify` and `drift` list in `targets[]` which deployment each target was checked against
  (`baseline`, `runId`, `reason`, `pendingRun`, `inStack`).
- `plan` shows the diagnostics of rendering the selected targets, as `render` does, in text and
  JSON.
- BST-2006: `lock`, `render`, `plan` and `deploy` refuse a Nexus image known to be built from
  another commit than the suite pins. A Compose deployment refuses a local Nexus tag that no longer
  names the recorded build.
- `suite-release.py allow-upgrade` lists an upgrade path only with a recorded upgrade and recovery;
  `make catalog` checks the record. `suite-release.py new --migration-edge` records the Edge version
  a Migration release was verified against.
- An installation guide for released programs and bundles, with verification of single downloads on
  Linux and macOS.
- `examples/kubernetes-evaluation`, a Kubernetes quick start that needs no load balancer, operator
  or registry.
- A support, versioning and deprecation policy for 1.x (ADR-0013), with tests that record the
  command line, the documented JSON fields and the stack schema.
- `release.py verify`, a read-only check of a whole release draft for maintainers, and a release
  rehearsal workflow that builds and tests everything up to the draft without a tag, a signature or
  a release.
- Verified product catalog for the Ferrum Edge v1.0 family and suite release `2026.12.0`.
- Per-target ownership bindings across independent state directories: Kubernetes namespaces record
  `ConfigMap/ferrum-bastion-target` (`data.target`, enforced by both the CLI and rendered standalone
  `deploy.sh`/`uninstall.sh`, BST-5210) and Compose deployments record target labels
  (`com.ferrumedge.bastion.target`) and Docker daemon ID (`DeploymentRecord.composeDaemonId`,
  BST-5307).
- Argo CD `ApplicationSet` examples set `spec.syncPolicy.preserveResourcesOnDeletion: true` so
  detaching or deleting an ApplicationSet never cascade-deletes live workloads, namespaces, PVCs,
  or Secrets.
- `FerrumStack` v1alpha1 schema, eleven deployment profiles and the render contract.
- Architecture decision records ADR-0001 to ADR-0012 (ADR-0011: lifecycle changes such as upgrade,
  rollback and scale go through the stack file and `deploy`; there are no dedicated commands).
- Documentation: README, step-by-step guides (`docs/guides/`), measured end-to-end timings
  (`docs/benchmarks.md`), the implementation-status page (`docs/STATUS.md`), secret handling
  (`docs/security/secrets.md`) and hardening (`docs/security/hardening.md`).
- The first dated qualification record, `docs/qualification/2026-12-07-local.md`: every local suite
  run at one commit (CLI on kind and Compose, both bundles, migration onboarding, the Ansible role).
  It backs the `partial` statuses; no cloud run is recorded.
- Canonical systemd unit for Ferrum Edge on Linux hosts.
- Migration onboarding (`integrations/migration/onboard.sh`) can deploy the step-5 evaluation with
  `ferrum-bastion` when the converted settings are expressible in `ferrum-stack.yaml`; listener ports and
  the evaluation certificate map to `compose.ports` and `frontendTls`, and `--teardown` runs
  `ferrum-bastion destroy`. Covered by tests/integration/migration case J.
- CLI end-to-end tests against real Docker Compose (`make e2e-cli-compose`) and a throwaway kind cluster
  (`make e2e-cli-kind`): deploy, verify, idempotency, drift, secret-leak scan, HTTP/3 (QUIC) and destroy.
  Their results files record the Bastion commit (with `+local changes` when the tree differed from
  it) and the suite release and lock digest of the stack under test. The kind test also runs
  `lock --check` and `status`.
- CI covers the redeploy of a hand-scaled workload under Helm 4 (issue #33) on both paths:
  `make e2e-kind` through a rendered standalone `deploy.sh`, and the new job `e2e-cli-kind`, which
  runs `make e2e-cli-kind`, through the CLI.
- CLI tests for `diff` (a fresh render against the last deployed render) and `doctor` (tool versions
  against the catalog minimums, an unreachable Docker Engine).
- Several suite releases in one catalog (ADR-0012). The current suite is the newest stable,
  supported one; `init`, `catalog`, the generated docs and every pin outside `catalog/` follow it.
  A suite's `upgradeFrom` lists the suites a stack may move from: `lock` refuses other suite changes
  (BST-2004) and downgrades (BST-2005) without touching the lock, and reports a newer current suite
  (`newerSuite`). `catalog suites` orders suites numerically and marks the current one.
- `scripts/suite-release.py` adopts new upstream releases: `status` (also `make suite-status` and a
  weekly catalog-drift job), `derive`/`add-version` (catalog entries resolved from the published
  releases: commits, image digests across both mirrors and every platform, checksums from the
  releases' checksum files, chart versions, and each product's compatibility declarations; fails
  closed), `new` (a `candidate` suite with evidence), `promote`, `sync` (moves every pin listed in
  `scripts/pin-sites.yaml`, including vendored chart paths, plus old digests, checksums and asset
  names) and
  `review` (Bastion lines citing upstream files changed between two tags). Unit tests against a fake
  upstream run in `make test-unit`.
- Guides: [upgrading a stack](docs/guides/upgrading.md) and
  [making a suite release](docs/guides/new-suite-release.md); the README's current-suite table is
  generated from the catalog.
- `scripts/vendor-upstream-charts.sh --chart --dest --commit`: vendor a changed chart beside the one
  an older suite still uses. `suite-release.py` records a vendored chart only when its git tree
  equals the upstream tree at the tag and its `UPSTREAM.md` names that release.
  `verify-catalog.py` ties every `UPSTREAM.md` to the catalog (and, with `--online`, every tree
  to upstream), and refuses an `upgradeFrom` that is not an older suite.

- BST-5210: `deploy`, `apply` and `destroy` refuse two Kubernetes targets whose kube contexts
  reach the same namespace of the same cluster (by `kube-system` uid), whether both are selected or
  one is only in a record (including an unrecorded `--target` in `destroy`). On `destroy --target`,
  an unselected same-namespace sibling is cleared as distinct only by its deployment-time recorded
  `clusterUid` (unbound siblings or unreadable selected uids fail closed with BST-5210), while a
  whole-environment `destroy` selecting all same-namespace targets proceeds when uids cannot be
  read. On `deploy`/`apply`, where the uid cannot be read, only BST-3066 applies.
- BST-6015 / BST-5014: `identify.yml` (read-only pre-mutation check), `site.yml`, `verify.yml`
  and `remove.yml` require at least one host in a Ferrum inventory group, assert
  `bastion_allowed_hosts` and `bastion_expected_host_ids` before mutating or removing any host,
  and emit an untagged `BASTION_PLAYBOOK_COMPLETE` marker carrying each host's machine identity
  (`host_id`); the CLI strips inherited `ANSIBLE_RUN_TAGS`, `ANSIBLE_SKIP_TAGS`, `ANSIBLE_LIMIT`
  and `ANSIBLE_CHECK`, resolves and persists external-inventory hosts via
  `ansible-inventory --list`, persists `vmHostIds` from `identify.yml` before `site.yml` runs,
  requires `site.yml` to complete on every identified host (never a strict subset), refreshes
  preserved legacy `playbooks/` and `roles/` from the embedded bundle on `destroy`, pins
  `identify.yml`, `site.yml`, and `remove.yml` to the target's authorized host set via `--limit`
  plus `bastion_allowed_hosts` while rejecting unexpected completion markers (preventing dynamic
  inventory drift or group-name expansion from mutating unrecorded hosts), and requires `verify`
  (BST-7001) and `destroy` (BST-6015, blocking managed infrastructure teardown, including when
  inline `vm.hosts` is cleared on a previously deployed VM target) to complete on every recorded
  host with matching machine identity. Operators can explicitly retire decommissioned hosts with
  `--retire-vm-host <host>` (BST-5014 refuses retiring any host still present in inline or external
  inventory; `destroy` limits `remove.yml` to surviving hosts, treats retiring every recorded host
  as authoritative so unrecorded sibling hosts in a dynamic inventory are refused with BST-6015,
  and skips `remove.yml` when all recorded hosts are retired and no active hosts remain, keeping
  `vmHosts` until teardown succeeds so retries work) or adopt in-place rebuilt VMs under the same
  alias with `--accept-vm-host-id <host>` on `deploy`, `apply`, or `destroy` (keeping previous
  `vmHostIds` intact until `identify.yml` succeeds, and saving the replacement `host_id` on
  data-keeping `destroy`). On each VM host, `bastion.json` preserves previously installed Ferrum
  product roles across redeploys and `remove.yml` refuses removal if the current inventory omits
  any recorded role.
- BST-6113: Kubernetes `deploy` recovers and cross-checks existing generated credentials from owned
  cluster Secrets before writing mixed-source or dependent Secrets so a fresh runner never splits
  shared generated credentials (`edgeAdminJwt`, `postgresPassword`, `foundryOidcCookieSecret`),
  reconciling genuinely newly added generated keys into existing owned Secrets while failing closed
  if an entire previously deployed Secret or previously deployed key (tracked via
  `DeploymentRecord.kubernetes.secretKeys`, `DeploymentRecord.kubernetes.secretFingerprints`, the
  `bastion.ferrumedge.com/managed-keys` annotation, and cluster-side prior-use checks — the durable
  `ferrum-nexus-key-marker` ConfigMap with a non-secret SHA-256 key fingerprint for
  SQLite/PostgreSQL/referenced-DB Nexus (also backfilled on legacy pre-marker clusters from
  `ferrum-nexus`, `ferrum-nexus-credentials`, or `ferrum-nexus-db` even if the stack later dropped
  Nexus or its key declaration before data-keeping `destroy` removes them), `ferrum-nexus-db`, and
  surviving `ferrum-nexus` / `ferrum-postgres` Helm releases or PVCs (matched by instance label or
  expected claim name independent of labels on fresh runners), checked when a Secret is absent or
  when an owned Secret exists with omitted `.data`, an empty value, or a missing key without
  `managed-keys`; local `generated.env` recovery requires a matching recorded SHA-256 fingerprint)
  is missing and unrecoverable, or if existing copies diverge or cannot be read. A data-keeping
  Kubernetes `destroy` (without `--delete-data`) preserves `ferrum-nexus-credentials` (with
  `ferrum-nexus-key-marker`) and `ferrum-postgres-credentials` (plus owned managed-DB URL fallback
  Secrets `ferrum-edge-db`/`ferrum-nexus-db` whenever `ferrum-postgres-credentials` is absent or
  lacks a non-empty `postgres-password` key) alongside their kept data; `destroy --delete-data`
  checks for any surviving `ferrum-nexus` / `ferrum-postgres` PVCs independent of ownership labels
  and preserves those Secrets (including `ferrum-nexus-credentials` and its marker when a backing
  PostgreSQL PVC survives), the marker, and the namespace if PVC deletion fails, an unowned/restored
  PVC survives, or Nexus used a referenced external database or unknown legacy storage (persisted
  via `DeploymentRecord.kubernetes.nexusStorage` even if the stack later edits Nexus's database or
  drops Nexus; keeping credentials solely for a referenced external Nexus DB protects the namespace
  without blocking managed database blueprint teardown with BST-5309).
- `DeploymentRecord.vmHostsRetired` preserves an authoritative empty VM host binding across
  subsequent `provision` runs and follow-up destroys after a data-keeping
  `destroy --retire-vm-host` retires a target's last recorded VM host, preventing fallback to
  external inventory hosts from sibling targets.
- BST-6303: `destroy` checks local state existence (`BST-6301`) against the effective `backend.tf`
  in the OpenTofu working directory (or OpenTofu's initialized `.terraform/terraform.tfstate` when
  `backend "local"` uses HCL interpolation), runs `tofu state list` after `tofu apply` of the
  destroy plan, and fails (keeping local state and the deployment record) if any managed resource
  remains or state cannot be read; a succeeded `tofu apply` is immediately journaled as
  `<target>/infra-destroy-apply` bound to the target's provider, blueprint, SHA-256 of the actual
  rendered `backend.tf` (or local state path), and workspace before `tofu state list` or later
  targets run, so a retry against the same backend after a transient state-read error or
  interruption verifies empty state directly instead of tripping BST-6302. The CLI runner also
  strips inherited `TF_CLI_ARGS*`, `TF_WORKSPACE` and `TF_DATA_DIR`.
- Standalone Kubernetes `deploy.sh` and companion `uninstall.sh` (referenced by `README.md`) both
  honor `KUBE_CONTEXT`, forward `--kubeconfig`, unset `HELM_KUBE*`, `HELM_NAMESPACE`, `HELM_DRIVER`
  and `HELM_DRIVER_SQL_CONNECTION_STRING` to match the CLI runner, and verify release ownership
  labels before acting; relative `kubernetes.kubeconfig`, `vm.inventoryFile`, and
  `products.edge.configFile` paths resolve against the stack directory for execution while `plan`
  and `renderDigest` keep relative (including parent-relative `../...`) paths portable across
  checkout directories. GitLab CI promotion checks pass `BASTION_GITLAB_API_TOKEN` via a mode-0600
  temporary `curl` header file instead of `curl`'s argument vector.
- Legacy state upgrades and incomplete-record repair: `deploy` on a legacy state directory durably
  persists the upgraded `DeploymentRecord` (seeding `identity.infrastructure` and legacy Kubernetes
  inventory) BEFORE `render_deployed` replaces application files; identity checks and `provision`
  also backfill and repair previously written `infraOnly` records that coexist with a preserved
  application render.
- CI templates (GitHub Actions `bastion-reusable.yml`/`example-caller.yml`, GitLab CI, Azure
  DevOps) support persistent shared `BASTION_STATE_DIR` in both `bastion-plan.sh` and
  `bastion-deploy.sh` (with `ferrum-bastion plan` keeping the real `--state-dir` for artifact
  lookups such as `<state>/builds/nexus-<v>.json` while displaying `./.bastion/...` paths before
  serialization so external `--state-dir` paths—including paths containing spaces—and differing
  working directories produce byte-identical approved and deployed plans across step commands and
  `renderDigest`) and, when falling back to staging-history artifact transfer (history only, never
  `.bastion/secrets/`), fail closed if a job rerun attempts to reuse a frozen staging artifact
  (GitHub Actions) or if a newer staging deployment superseded the pipeline (GitLab Deployments
  API via a masked, protected, `production`-scoped `BASTION_GITLAB_API_TOKEN` ignoring unstarted
  `blocked`/`created` rows and unstarted `canceled`/`failed` rows with `deployable.started_at ==
  null`, and Azure DevOps Builds API).
- Terraform hardening: AWS `edge-vm-fleet` accepts `lb_subnet_cidrs` (wired from `aws-vm-fleet`,
  and still resolves subnets when `proxy_protocol_v2` is enabled directly with TCP health checks),
  `aws-vm-fleet` keeps `secret_arns` length plan-time known with integrated RDS, `rds-postgres`
  indexes `from_sg` by static position, Azure `postgres-flexible` keys private DNS VNet links by
  static keys for greenfield plans, and GCP `cloudsql-postgres` / Azure `postgres-flexible` persist
  generated write-only passwords once per version and read them back via `ephemeral` secret
  resources so DB user/server and `database_url` always share the same password across partial
  apply retries.

### Changed

- The evaluation PostgreSQL image is the current build of `postgres:16.16-alpine`: the same PostgreSQL
  16.16 on Alpine Linux 3.25.1 instead of 3.24.4. The pin is shared by all suites, so a lock written
  by a build from source before this change is stale; `ferrum-bastion lock` rewrites it.
- `verify` and `drift` check the last successful deployment, not the stack as edited since. They
  accept a baseline only if the deployment record names it, and when that run could record the
  identity of its cluster or Docker daemon, they inspect only that one. Without a usable baseline, or
  when another cluster or daemon is selected, `verify` exits 4 and `drift` reports `not-checked`;
  neither reports the target in sync. A deployment without a recorded identity (its account may not
  read the `kube-system` namespace, say) is checked in whatever cluster or daemon is selected. A
  target that left the stack without being destroyed is still checked. State written by an earlier
  build has no such baseline until the next successful `deploy` or `apply`.
- `deploy`, `provision` and `apply` start the next target of a wave as soon as a slot is free
  instead of waiting for a whole group of `maxParallel` targets (#112). The run record is saved once
  per step transition, and concurrent targets share saves (#113).
- A failed command whose output Bastion does not parse is explained from the last 1 MiB of each
  output stream; a cut within the lines shown is marked `[earlier output truncated]` (#115).
- A repeat render leaves files that are already as rendered in place (#114). `drift` reads the live
  workloads of a Kubernetes target with one `kubectl` call (#117). `status` and `history` no longer
  hold the whole history in memory; validation compiles the stack schema once and merges each
  environment at most once; redaction values are sorted once per registration (#111, #103, #116).
- New suites start with an empty `upgradeFrom`, and recording an upgrade path no longer changes a
  suite's lock digest. `suite-release.py new` writes nothing unless every value resolves and the
  products form one compatible set, and its checklist always covers every changed product.
- End-to-end and integration tests read their versions, commits and digests from the current suite.
- Linux programs are built for glibc 2.28 or later; macOS programs are tested on macOS 15, on Apple
  silicon and Intel. The bundles archive also contains the documentation, `cloud-native/`, the
  scripts and the tests.
- A rerun of the release workflow completes an interrupted draft, and verifies its checksums,
  signature and provenance.
- The `opus-agents` skill dispatches Claude Opus 5.6 (`claude-opus-5-6[1m]`) instead of Opus 5.5.
- README header: the new Ferrum Bastion logo (`docs/ferrum_bastion.png`; the old `docs/ferrum_bastion.svg` source is
  removed), a bold tagline, status, edition and native-tool badges, quick links, and a Related projects
  section, matching the other Ferrum repositories. `docs/website-integration.md` now describes the published
  ferrumedge.com/bastion page and when to update it.
- The lock's `catalogSha256` is replaced by `suiteCatalogSha256`, a digest of the selected suite
  file, the pinned entry of each member product, `dependencies.yaml` and `providers.yaml`. Adding
  suites or product versions no longer makes other locks stale. Locks written before this change
  report as stale once; run `ferrum-bastion lock`.
- The Kubernetes renderer takes the gateway chart from the lock (the Edge version's
  `charts[].vendoredPath`, BST-4111) instead of a fixed path, so each suite renders its own chart.
- `make catalog` fails when a pin outside `catalog/` is not on the current suite
  (`scripts/suite-release.py sync --check`); `make lint` lints every vendored chart.
- Profile statuses follow ADR-0009 (`qualified`, `partial`, `experimental`, `planned`, `unsupported`)
  instead of `supported`, and every profile lists its `spec.evidence`. `local`, `gateway`,
  `api-management` and `migration-evaluation` are `partial` (recorded runs under `tests/`); the others
  are `experimental`, and `mesh` stays `planned`. The Linux VM target is `partial`.
  `scripts/verify-catalog.py` refuses a `partial` or `qualified` profile without existing `tests/`
  evidence. The `enterprise` profile no longer claims backups.
- Azure `edge-vmss-fleet`/`azure-vmss-fleet` and GCP `edge-mig-fleet`/`gcp-mig-fleet` gain
  `enable_http_listener` and `enable_https_listener` (default `true`, as in the AWS fleet). Only enabled
  listeners get load balancer rules or forwarding-rule ports, NSG/firewall ports and `gateway_endpoints`
  entries (`http3` needs the HTTPS listener and `enable_http3`); a disabled listener gets port `0`. The
  plan now fails when the HTTPS listener is enabled without `FERRUM_FRONTEND_TLS_CERT_*`/`KEY_*` (except
  in dp mode), instead of publishing an HTTPS endpoint Edge never binds: add frontend TLS settings or set
  `enable_https_listener = false`.
- CLI: per-environment names can no longer collide across stacks (with `-`, stack `a-b`/env `c` and
  stack `a`/env `b-c` shared them). State paths are nested (`locks/`, `history/`, `summaries/`
  `<stack>/<env>`, `deployed/<stack>/<env>/`, `outputs/<stack>/<env>/<target>.json`), the default
  Compose project is `<stack>_<env>` and the Kubernetes Lease is `bastion.<stack>.<env>`. Migration:
  state under the old names is not read (move it, or redeploy); keep an existing Compose project with
  `compose.projectName: <stack>-<env>`; an old `bastion-<stack>-<env>` Lease is ignored and can be
  deleted once no old-version deployment runs.
- CLI: Helm releases are installed with the ownership labels (`helm upgrade --labels`). Releases
  installed by earlier versions have none and are refused by `deploy` (BST-5302) and left in place by
  `destroy`; label them once with the same `--labels` (`helm upgrade --reuse-values --labels ...`) to
  keep managing them.
- CLI: `verify` of blueprint-installed VM fleets probes every `gateway_endpoints` entry from the
  operator machine (HTTP(S) request for `http`/`https`, TCP connect otherwise; UDP not probed) instead
  of only reading the output; behind an internal load balancer an unreachable endpoint is `skipped`
  with the reason. A target where no check passed and at least one was skipped is reported as not
  verified (`skipped`) and `verify`/`deploy` exit 4 instead of reporting success. `drift` also compares
  each release's live Deployments/StatefulSets (missing, replicas, images) with its rendered manifest,
  and `--fail-on-drift` also fails when an item could not be checked. Failed deployment steps include
  the error's hint.
- `validate` refuses `spec.backup.enabled: true` (BST-3022): Bastion does not schedule, run or restore
  backups (ADR-0011), so the setting must not look effective. The `enterprise` profile no longer sets
  backup defaults; use the managed database's snapshots and Edge's admin API `GET /backup`.

- Argo CD: the manifests ApplicationSet (`ferrum-manifests`) syncs automatically only outside `prod`,
  like the releases ApplicationSet; production manifests (NetworkPolicies, ExternalSecrets) are synced
  by an operator.
- `ferrum-bastion --help` lists exit 4 for "not verified" and exit 130 (second interrupt).

- `deploy`, `apply` and `provision` write each target's deployment record before their first
  step, marked `pendingRun`: the identity, a Kubernetes target's releases, Secrets and objects
  (merged with earlier ones), and the cluster uid. A failed first deployment is bound to its
  cluster, destroy finds what it may have installed, and a deployment under other names is refused
  (BST-5207) until the attempt is destroyed or its record removed. `status` reports `pendingRun`.

- `doctor` fails closed. A required tool passes only when its version command succeeds within 20 s
  and shows a version at or above the minimum (exit 6 otherwise; for Ansible, the version on its own
  line, not the Python version). The stack must pass `validate`, an unknown `--env` or `--target` is
  an error (BST-1010, BST-1021), and so is a missing stack file once `--stack`, `--env` or `--target`
  is given; without any stack it lists the tools and requires nothing. Required is what the selected
  targets run: not Ansible for hosts a blueprint installs, not Anvil on Kubernetes, and a
  secret-store CLI only for values this machine reads, now including database URLs and the Compose
  TLS key. `DoctorReport` rows gain `problem` (#104, #105).
- `inventory` applies `--target` and refuses an unknown environment or target. Its `waves` are the
  rollout waves `plan` uses, with the targets no wave names last (#108).
- `--stack`, `--env` or `--target` given both before and after the command is a usage error. Only the
  later ones counted, so `--target a deploy --target b` acted on `b` alone.
- `provision` with nothing to do reports an empty `targets` list, as other runs report theirs.
- The CLI reference documents what each nonzero exit prints with `-o json`: nothing, the command's
  own report, or `Error` (#106).

### Fixed

- A run whose record cannot be saved stops with BST-5015 (exit 1) instead of going on unrecorded
  (#113).
- After an interrupt no further target or step starts, and the run exits 1 with BST-6005 also when
  some targets had succeeded; it was exit 4 (#112).
- `drift` reports what it could not read as `not-checked` instead of drifted or missing: a workload
  read incompletely (#117), a Helm call that failed, timed out or returned malformed output, a
  workload list without items, and infrastructure it cannot compare. It compares workloads also when
  the Helm values cannot be read.
- `verify` after a failed run expects the hosts and endpoints of the last successful one.
- Every command refuses a deployment record of another stack, environment or target, such as one
  restored into the wrong place (BST-5013). `status` took it for a deployment.
- Resuming a partly failed run no longer marks the targets it had already deployed as attempts.
- When the files of one target cannot be kept as its baseline (BST-4110), the other targets of the
  run are still recorded.
- A Compose deployment checks the local Nexus image that its rendered `bastion.env` names, so a build
  recorded meanwhile cannot make the check (BST-2006) pass or be skipped.
- A retry after an interrupted deployment is no longer refused with BST-2006 because of files that the
  interrupted run left behind.
- `build nexus` no longer falls back to the current suite when the stack is missing where named
  (also with `--env` alone), unreadable or invalid.
- The upgrade guide: Foundry has no database, Nexus needs an explicit migration with every instance
  stopped, and recovery restores a paired backup, environment by environment in promotion order.
  Blueprint-installed fleets have no in-place upgrade.
- `suite-release.py review` fails on an incomplete upstream comparison instead of reporting a
  partial one, and `new` refuses products tested with another Edge image and entries that name
  another release.
- The pipeline installer works with Bash 3.2, the version macOS ships.
- The Helm hand install has the complete Nexus build command, creates the oauth2-proxy and Ingress
  certificate Secrets, names the cluster in every command, and stops at the first failure.
- Generated YAML quotes strings that YAML 1.1 readers such as Ansible take for another type (`no`,
  `on`, `2026-12-25`, `12:30:45`, `1_000`), and `init` writes the stack and organization names as
  strings (#109).
- The render contract gives the paths `render` writes, and says that a blueprint's `region` comes from
  the target's `region` (#110). Qualification record 43 marks its Ansible results as local evidence
  (#107).
- A cloud-qualification teardown that is canceled while it checks the OpenTofu state now deletes its
  temporary copy of the state before it returns. It could return a moment earlier.
- `init` no longer tells you to run `validate && lock && render` when its own starter does not
  validate. For profile/target pairs that need inputs a starter cannot supply (api-management on
  Compose, enterprise, distributed, hybrid and air-gapped on their non-Compose targets, ai-gateway
  on VMs), it still writes the files but lists the errors, says what to edit, reports
  `ready: false` in `InitResult` and exits as `validate` would (it exited 0). `validate` now refuses
  a managed database on a VM target (BST-3069), which only `render` refused before.
- `init` no longer changes the mode of the directory it writes the stack file to. It set an existing
  directory to 0755, so one restricted to its owner (0700) or its group (0750) became readable by
  every local user. Rendering did the same to an existing target directory
  (`<out>/<stack>/<env>/<target>`), which can also hold OpenTofu state. Existing directories now keep
  their mode, and new ones get the process's default (umask). If you ran an earlier version in a
  restricted directory, check its mode. The state directory (`.bastion`) is still set to 0700.
- A first Ansible run on a host the `edge-cloud-init` module installed in file mode no longer
  repoints Edge at a resources document that was never installed. The `ferrum_edge` role wrote
  `ferrum-edge.env` (`FERRUM_FILE_CONFIG_PATH=/etc/ferrum/resources.yaml`, where cloud-init serves
  `/etc/ferrum/config.yaml`), the binary and the unit before it validated and installed the
  document, so a document that failed `ferrum-edge validate`, or a missing `ferrum_edge_config_src`,
  left a host that could not restart. The role now validates the document with the release the run
  installs (the sha256-verified staged binary, now mode 0700 in the root-only download directory,
  or the pinned image), on a private copy and on every run, and installs it before the binary, the
  unit or the settings change. An unchanged document after a release change, or one already in
  place on the host, is checked too; a directory as `ferrum_edge_config_src` (copied without
  validation before) is refused; and the container validation keeps the document's extension
  (Edge picks its parser by it). On hosts
  the role installed earlier, `drift.yml` reports the staged binary's mode once, until the next
  `site.yml` or `upgrade.yml`. Covered by a cloud-init file-mode scenario in
  `tests/integration/ansible/run.sh`.
- The Ansible roles no longer renumber an existing `ferrum` account. On a host the
  `edge-cloud-init` module installed (system IDs), `upgrade.yml` changed the group to 65532, then
  failed to change the UID under the running Edge, and the next restart could not read the
  configuration. An existing account and group now keep their IDs (`ferrum_edge_uid`/`gid`,
  `ferrum_foundry_gid` and `ferrum_nexus_gid` apply when the role creates them); the container
  method, which runs as those IDs, refuses an account with other IDs before any change. The
  cloud-init installer now uses 65532 when free, and the docs say which module inputs to carry
  forward when an Ansible upgrade takes over a cloud-init host.
- The Kubernetes getting-started guide's teardown section now says what `destroy` keeps: without
  `--delete-data` it keeps `ferrum-postgres-credentials`, `ferrum-nexus-credentials` and
  `ferrum-nexus-key-marker` (and sometimes the `ferrum-edge-db` / `ferrum-nexus-db` URL Secrets)
  next to the PVCs, and with `--delete-data` it keeps a Bastion-created namespace that still holds
  objects Bastion does not own. It said all Bastion-managed Secrets and the namespace were deleted.
- Compose production overlay: signing in to Foundry ended in `502 Bad Gateway` on
  `/oauth2/callback` once oauth2-proxy's session cookies (ID, access and refresh token) pushed the
  response headers past nginx's default 4 KB `proxy_buffer_size`, for example for a user in a few
  more groups. Both nginx locations that proxy oauth2-proxy now use `proxy_buffer_size 32k` and
  `proxy_buffers 8 32k`, and the Foundry server takes `large_client_header_buffers 4 32k`, so
  HTTP/1.1 clients can send those cookies back in one `Cookie` line (nginx answered 400 past 8 KB).
- Migration onboarding: HTTPS-only routes whose source names no certificate (for example Kong routes
  with `protocols: [https]`, or `--tls-only`) stopped at step 5 with "ferrum.conf enables no proxy
  listener", even with `--tls-cert`/`--tls-key`. ferrum-migrate turns plaintext off and leaves the
  certificate paths commented out, so neither listener was on. The evaluation now runs
  `03-config/ferrum.conf`, which adds private certificate paths for the evaluation certificate in that
  case (`02-convert/ferrum.conf` is unchanged), and refuses a `ferrum.conf` that sets only one of the
  two paths.
- Ansible `ferrum_nexus` on SELinux hosts checked that `ferrum_host_dir_id_file` is a plain file
  name only after `ferrum_host` had written that file into the data directory and recorded it in
  `bastion.json`. The check now runs with the other relabeling checks in `selinux_paths.yml` (the
  `site.yml` and `upgrade.yml` preflights and the start of the role), before anything is written,
  as it does for Edge.
- The Ansible bundle's container runtime role installs `python3-debian` on Ubuntu and Debian hosts
  before adding Docker's apt repository. `deb822_repository` needs that library, which minimal
  Ubuntu 24.04 and Debian 12 systems lack, so the first converge of a host running Foundry, Nexus or
  container-method Edge stopped at "Add Docker's apt repository".
- An explicit `--timeout` is no longer extended or replaced. `provision` and the other
  OpenTofu/Terraform steps raised it to at least 1800 s, `build nexus` to at least 3600 s, and the
  environment's `rollout.healthTimeoutSeconds` replaced it for every command of the run; only an
  omitted flag gets those defaults now. A `--timeout` below 10 is a usage error (exit 2) instead of
  being raised to 10 silently. `--help`, the CLI reference and the troubleshooting guide state the
  minimum and the precedence.
- `doctor` checks the Docker Compose version: it runs `version --short` on the detected
  `docker compose` plugin or `docker-compose` binary and reports a `compose` row against the new
  `compose` minimum (2.24) in `catalog/dependencies.yaml`, failing (exit 6) when a stack with a
  Compose target finds an older Compose. It only printed which Compose program it found.
- Compose applies `products.edge.admin.readOnly` and `jwtAudience`, and VM targets apply `readOnly`.
  Both were dropped while `validate` reported no warning. On Compose they go to the runtime env
  files: `FERRUM_ADMIN_READ_ONLY` and `FERRUM_ADMIN_JWT_AUDIENCE` to `edge.env`, and the audience
  also to `foundry.env` (`FERRUM_JWT_AUDIENCE`) and `nexus.env` (`FERRUM_ADMIN_JWT_AUDIENCE`), as on
  VM and Kubernetes targets. `admin.allowedCidrs`, which the Compose bundle cannot apply (its admin
  allowlist is fixed to loopback and the private network), is now refused on Compose targets
  (BST-3110) instead of being dropped.
- On Compose, the `local` profile's Nexus public origin (`FERRUM_NEXUS_PUBLIC_URL`) follows
  `compose.ports.nexus`: the profile pinned `products.nexus.publicUrl` to
  `http://127.0.0.1:8787`, which won over the port-derived default, so Nexus on another host port
  built e-mail links to a port nothing listened on (and `products.nexus.hostname` was ignored).
  The `local` profile on Kubernetes keeps `http://127.0.0.1:8787` when the stack sets neither.
- A stack with Edge in database or CP/DP mode (or Edge disabled) no longer needs the resources
  document its profile names. The `local` profile supplies `configFile: gateway/resources.yaml`, which
  only file mode mounts, yet `plan`, `deploy` and the comparison with the last deployment read and
  hashed it: a database-mode stack copied without `gateway/` failed with BST-9001, and editing the
  unused file changed the render digest and invalidated an approved plan.
- Migration onboarding step 6 with Anvil (`--acceptance auto` with Anvil installed, or `anvil`) probes
  every route again. The generated OpenAPI suite kept one route per path, so a second host on the same
  path was never requested, and it left out refused placeholders, so their required 503 was never
  checked (and a run with only placeholders failed on an empty suite). Routes the suite cannot carry
  are now probed per route with curl, Anvil is not run on an empty suite, and a suite route without
  its own result in the Anvil report fails acceptance (#40, #41). The curl route probes now ignore
  proxy environment variables and fail a route whose transfer breaks after the status line.
- Compose production overlay: Foundry's Sign out looped on `/oauth2/sign_out` and Continue with SSO
  returned to `/oauth2/start` after every login. nginx sent `X-Auth-Request-Redirect: $request_uri`
  to oauth2-proxy under `/oauth2/`, which oauth2-proxy uses as the post-action target when there is
  no `rd`, so each endpoint redirected to itself. nginx now clears the header there, as it already
  did for the `auth_request` subrequest; oauth2-proxy falls back to `/`.

- Compose: every target's private network defaulted to `10.231.0.0/24`, and Docker refuses a second
  network with an overlapping pool, so a second stack or environment on the same Docker host (the
  Compose guide's stack B, or `dev` and `qa`) failed at `deploy` with `Pool overlaps`. Without
  `compose.networkSubnet`, the CLI now renders `10.231.<n>.0/24` with `n` derived from the Compose
  project name (FNV-1a). `validate` refuses overlapping networks of two compose targets in one
  environment (BST-3084) and warns across environments (BST-3085), and a `deploy` refused with
  `Pool overlaps` names the subnet and `compose.networkSubnet`. An existing Compose deployment
  without `compose.networkSubnet` now renders its derived subnet, and Compose may keep the old
  network while Edge allows its admin API from the new range, so `deploy` stops before `up` when
  the project's network has another subnet (BST-6016). Set `compose.networkSubnet: 10.231.0.0/24`
  to keep the old network, or `destroy` the target (volumes are kept) and deploy again.
- The experimental AMI template (`vm/packer/ferrum-edge.pkr.hcl`) installs Edge again: its shell
  provisioner's `execute_command` dropped the provisioner's `environment_vars` (`sudo -E` keeps
  only the caller's environment), so the script stopped at the first command with `ASSET_URL:
  parameter not set`. It now runs `sudo env {{ .Vars }} sh -eu '{{ .Path }}'`.

- `scripts/suite-release.py` turned the commit in Anvil's diagnostic fixture `PIN` (the Alloy that
  produced a stored example report) into an exact `requires.alloy`, so Anvil 1.1.0 required Alloy
  1.0.0 and no 1.1.0 suite candidate could be formed. The fixture is now treated as provenance: new
  Anvil versions get no `requires.alloy`, and the pairing is listed under "verify by hand" with the
  fixture's producer (upstream proposal 18). Existing catalog entries are unchanged (#35).
- The rendered Kubernetes `deploy.sh` now rolls the Edge pods when `FERRUM_EDGE_CONFIG_FILE`
  changed after `render`. It updated the resources ConfigMap but passed Helm the render-time
  `bastion.ferrumedge.com/config-sha256` annotation, so Edge kept serving the old routes (exit 0)
  until a pod restarted. The script now copies the document once, before any change, builds the
  ConfigMap from that copy and passes its digest to Helm (`--set-string`).

- VM targets: `ansible/playbooks/site.yml` (what `deploy` runs) converged every Edge host of a target
  in parallel, so a suite upgrade, a setting change or a secret rotation restarted all of a target's
  gateways in the same handler flush and took them offline together. The Edge control-plane and
  gateway/data-plane plays now roll one host at a time (`serial`, `-e bastion_deploy_serial` widens
  it by hand) with `max_fail_percentage: 0`; the role's `/health` ready wait gates each host. A large
  fleet converges more slowly, and the first failed host stops the run. `deploy` allows `site.yml`
  the command timeout (`--timeout` or `rollout.healthTimeoutSeconds`) once per host of the target.
- `examples/aws-vm-fleet` plans again: the blueprint's HTTPS listener is on by default and needs
  frontend TLS, which the example did not supply, so the first `provision` plan failed with
  `enable_https_listener needs frontend TLS`. The example now passes placeholder
  `FERRUM_FRONTEND_TLS_CERT_SOURCE` / `FERRUM_FRONTEND_TLS_KEY_SOURCE` Secrets Manager references
  and lists that secret in `secret_arns`, and `tests/terraform/aws/run.sh` plans and applies the
  blueprint (mocked provider) with the example's rendered inputs.

- Kubernetes: `observability.prometheus.serviceMonitor: true` on an Edge release without Foundry or
  Nexus (standalone gateway, data planes, control planes of distributed and hybrid stacks) rendered
  values the gateway chart refuses (`metrics.serviceMonitor.enabled=true requires
  admin.service.enabled=true`), so `deploy` failed after creating Certificates and ExternalSecrets.
  With admin TLS the admin ClusterIP Service is now enabled for the monitor; without admin TLS the
  ServiceMonitor is disabled with BST-4106. Stacks without a monitor keep the loopback admin
  listener. New golden fixtures `kubernetes-gateway-monitoring` and `distributed-monitoring` are
  rendered through Helm by `tests/e2e/kubernetes/static.sh`.
- `drift` no longer reports a clean ESO-backed Nexus release as changed. The deploy pins
  `NEXUS_SECRET_KEY` with `--set secretKeySecret=ferrum-nexus-key-<fp12>`, which drift compared
  against the rendered values without it, so `drift --fail-on-drift` exited 1 after every such
  apply. Drift now expects the pinned Secret named from the recorded key fingerprint (the
  deployment record of an ESO deploy, else `ConfigMap/ferrum-bastion-target`); a different
  reference still drifts, and with no fingerprint the release is reported `not-checked`.

- `validate` compares remote states where OpenTofu's default workspace keeps them: an s3
  `workspace_key_prefix` no longer makes two states look distinct (BST-3025).
- VM cp-dp: `ferrum_edge_cp_grpc_urls` is generated only when it can be derived from inline
  control-plane hosts, so an external inventory's value is kept, and `validate` reports BST-3072
  for a data plane that would get no control-plane URL.
- Edge rendered by the CLI for the `enterprise` (and `air-gapped`, "as enterprise") profile on
  Kubernetes now gets the profile's disruption budget and zone spread: `minAvailable` of one less
  than the replicas (2 for the default 3) and a soft `topology.kubernetes.io/zone` spread, as in
  `kubernetes/helm/values-profiles/enterprise/ferrum-edge.yaml`. Before, the chart default
  (`minAvailable: 1`) let two of three replicas be evicted at once.

- Foundry on Kubernetes: `foundry.oidc.roleClaim` and `namespacesClaim` (and a custom `userClaim`)
  never reached Foundry, because oauth2-proxy v7 keeps only the claims named in a provider's
  `additionalClaims` in the session; sign-in ended in HTTP 401. The chart lists every custom claim
  name there (#13).
- Cloud qualification bounds its checkout, toolchain and credential steps; the job timeout is
  `ttl_minutes + 145`, so setup cannot consume the teardown's 45 minutes.
- Compose applies `products.nexus.smtp`. The stack accepted the block and the Nexus service started
  without any mail settings. `nexus.env` now carries `NEXUS_SMTP_HOST`, `NEXUS_SMTP_PORT` (default
  587), `NEXUS_SMTP_SECURE` (default `false`) and `NEXUS_EMAIL_FROM`, plus `NEXUS_SMTP_USER` and
  `NEXUS_SMTP_PASSWORD` when `smtp.username` is set, as on VM and Kubernetes targets. The password is
  resolved only for a relay with a username, and the bundle's `compose.yaml` sets no mail keys, so a
  relay kept in a hand-written `nexus.env` still applies. The rendered `README.md` lists the five
  non-secret mail settings with their values, so `plan`, `diff` and the render digest show a change
  of relay; the password is listed by name only.
- The CLI build no longer embeds `.terraform.lock.hcl` files that a local `tofu init` (for example
  `make lint`) left in `terraform/`; they are also git-ignored.
- `make lint` (yamllint) passes again: over-long catalog and profile lines are folded (the parsed data
  is unchanged) and the byte-exact golden render outputs under `cli/tests/golden/` are no longer linted.
- Kubernetes `ferrum-nexus` chart: the retained SQLite `PersistentVolumeClaim` also carries
  `argocd.argoproj.io/compare-options: IgnoreExtraneous` (merged with any custom compare options),
  so after switching Nexus from SQLite to PostgreSQL the kept claim no longer holds the Argo CD
  Application `OutOfSync` and blocks `argocd app wait --sync --health`. `Prune=false` and
  `helm.sh/resource-policy: keep` are unchanged. Sync this chart revision before switching storage.
- CLI: blueprint-installed VM fleets (aws-vm-fleet, azure-vmss-fleet, gcp-mig-fleet) silently dropped
  the Edge file-mode resources document: `resources_yaml` is now the content of
  `products.edge.configFile`, and the blueprint's Edge mode variable (`edge_mode` / `mode`) is set
  from `products.edge.mode`. A second `resources_yaml` (BST-3019) or a conflicting mode (BST-3021) in
  `infrastructure.variables` is a validation error.
- `make security` (the CI security job) passes on a clean checkout. False positives carry their reason
  next to the resource (`# checkov:skip=` comments, `checkov.io/skipN` annotations on the Alloy
  sample, the optional Secret-reader RoleBinding and the `bastion-postgres` StatefulSet,
  `gitleaks:allow` on two test stand-in keys and a public Azure role ID). Bastion's own charts are
  scanned in a separate Helm run without CKV_K8S_21 (checkov renders charts into `default`); the
  generated kustomize base joins the vendored chart in `skip-path`; the entropy-only CKV_SECRET_6
  is off (it flagged Secret names; gitleaks scans values). The `ferrum-foundry` and `ferrum-nexus`
  charts do not render with their default values, so checkov does not scan them.
- Kubernetes data-plane pods no longer mount the control plane's gRPC server Secret (and its private
  key) with `grpcTls.mode` cert-manager or existing: the new `grpcTls.caKubernetesSecret` names a
  CA-only Secret (BST-3077, BST-3078; render BST-4112). `existing` without `kubernetesSecret` on a
  Kubernetes control plane no longer renders plaintext gRPC.
- Compose: after a port collision during `up` (`port is already allocated`), Docker left Edge
  created but attached to no network, and every `deploy --resume` kept that container (Compose saw no
  configuration change), so Edge restarted without name resolution and Foundry never became ready.
  Before `up`, `deploy` now removes the project's containers that carry this target's ownership
  labels and are attached to no network, so Compose creates them again; it reports them as
  `recreated <container>` and leaves volumes and every other container alone. CLI Compose e2e
  scenario 7 blocks and releases the proxy port, resumes, and checks Edge, Foundry, the unchanged
  PostgreSQL container and volume, and that a second deploy recreates nothing.
- Foundry OIDC on Kubernetes renders values the bridge chart accepts (`oauth2Proxy.role`,
  `namespaces`); new `foundry.oidc.role`, `roleClaim` and `namespacesClaim`. Validation checks the
  callback URL and `emailDomains` (BST-3086) and the oauth2-proxy cookie secret length (BST-3087,
  BST-6112); generated cookie secrets default to 32 characters. A cookie secret generated earlier
  at 48 characters fails deploy with BST-6112: delete its `generated.env` line and the
  `ferrum-foundry-oauth2-proxy` Secret to regenerate it.
- The `ferrum-nexus` chart's `bootstrap-token` Secret reference is optional, as upstream treats
  `NEXUS_BOOTSTRAP_TOKEN`.
- An omitted `externalSecret.storeKind` / `issuerRef.kind` renders as `ClusterSecretStore` /
  `ClusterIssuer`, the schema defaults (was `SecretStore` / `Issuer`).
- `validate` reports `frontendTls.mode: cert-manager` on Kubernetes targets (BST-4104) instead of
  leaving it to `render`.
- `tests/integration/foundry-oidc/run.sh` (`make test-foundry-oidc`): signs in through the
  `ferrum-foundry` chart's rendered oauth2-proxy configuration with the catalog-pinned oauth2-proxy
  image and a test OIDC provider, and checks the identity headers Foundry receives (one case per
  file under `cases/`).
- Foundry on Kubernetes: the fixed `role` and `namespaces` of `foundry.oidc` reached Foundry
  base64-encoded (`dmlld2Vy` for `viewer`), so every sign-in without `roleClaim` ended in HTTP 401
  from `/api/auth/session`. oauth2-proxy v7 forwards `secretSource.value` bytes as written; the chart
  now passes the fixed values as plain `FOUNDRY_IDENTITY_ROLE` / `FOUNDRY_IDENTITY_NAMESPACES`
  environment variables of the oauth2-proxy container and injects them with `fromEnv` (#12).
- `--resume` plans and gates infrastructure again before applying, and every run uses its own plan
  file (`bastion-<run-id>.tfplan`), so a resumed run never applies a plan that was not gated.
  Resuming a provision whose apply had failed now reaches apply.
- `promotesFrom` needs every target of the source environment to have a successful deployment
  recorded under the current lock digest; a `--target` subset is no longer promotion evidence
  (BST-5103 lists the missing targets).
- With `vm.inventoryFile`, generated group variables are written to `playbooks/group_vars/`, where
  Ansible finds them.
- Targets running in the same wave no longer share an Anvil runtime directory or collide on
  atomic-write temporary files.
- Compose renders `products.edge.backendAllowIps` and `products.nexus.allowPrivateUpstreams`
  (`FERRUM_EDGE_BACKEND_ALLOW_IPS`, `FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS` in `bastion.env`), and
  BST-3009/BST-3012 cover Compose (where an unset `allowPrivateUpstreams` keeps the bundle's
  default, `true`).
- Generated TLS server certificates (admin API, frontend, cp-dp gRPC) carry an Authority Key
  Identifier, so clients that verify in X.509 strict mode accept them. Python 3.13 and later enable
  that mode in `ssl.create_default_context()` and rejected the generated chain with `Missing
  Authority Key Identifier`. Certificates generated before this change are not re-issued
  automatically; see `docs/security/secrets.md` (#14).
- Argo CD staging and production use separate destinations; a static check
  (`check-gitops-destinations.py`, run by `tests/e2e/kubernetes/static.sh`) rejects a destination
  shared by two environments.
- The cloud-qualification endpoint probe parsed its endpoints with invalid Python; the parsing is
  now in helpers with offline tests (`tests/unit/qualification_helpers.sh`, `make test-unit`).
- Cloud-qualification teardown takes a fresh AWS OIDC session within a computed job timeout, so slow
  deletes cannot outlive the deploy session.
- The CI lint job installs a pinned, checksum-verified actionlint (`make lint` requires it under
  `STRICT=1`).
- `docs/STATUS.md` describes the GitForgeOps bootstrap script (dry run by default; `--execute` never
  run); the GitForgeOps README points the drift-check key at `spec.secrets.edgeAdminJwtViewer`.
- Kubernetes destroy stops removing a target's claims, Secrets, ConfigMap and namespace when a Helm
  uninstall fails.
- The Kubernetes Lease is released only at the resourceVersion that run read; a Lease another run
  took over is left in place.
- `scripts/suite-release.py new` regenerates the generated docs after writing a candidate suite, so
  `make catalog` (CI) no longer fails on an out-of-date `docs/matrices/compatibility.md` until
  `make docs` is run by hand. A failing generator fails the command.
- `destroy --delete-data` checks every namespaced type the API server can list (RBAC objects,
  NetworkPolicies, custom resources) before deleting a namespace, and keeps it when discovery or a
  listing fails.
- BST-3072 no longer suggests a second Kubernetes target in the control plane's namespace (BST-3066
  refuses it): a Kubernetes data-plane-only target needs VM control planes, otherwise use one target
  with role `all`. Render refuses a data plane with no control-plane URL (BST-4113).
- A repeated destroy of local-state infrastructure no longer fails with BST-6301 after a succeeded
  destroy; destroy renders selected targets that have no rendered directory.
- Promotion evidence (`promotesFrom`, BST-5103) comes from the latest run that changed each source
  target: a later `provision`, `destroy` or failed deployment takes it away until the target is
  deployed and verified again, and a VM fleet whose blueprint installs Edge counts its
  infrastructure apply as its deployment (it could never supply evidence before).
- `--resume` refuses a run that already succeeded or that another run of the environment followed
  (BST-5012): resuming it recorded old results as a new success without running anything.
- In cp-dp mode a VM target with inline hosts is validated by what its hosts' groups run, so a
  `role: all` target whose hosts are all data planes needs a reachable control plane (BST-3070,
  BST-3072) and rollout waves order it as a data plane.
- VM cp-dp: `products.edge.dataPlane.configMaxStaleSeconds` and `configStaleAction` reach the data
  planes as `FERRUM_DP_CONFIG_MAX_STALE_SECONDS` and `FERRUM_DP_CONFIG_STALE_ACTION`, as they
  already did on Kubernetes; the VM render accepted and silently dropped them. The CLI writes them
  to `group_vars/ferrum_dp/bastion.yml` as the new `ferrum_edge` role variables
  `ferrum_edge_dp_config_max_stale_seconds` / `ferrum_edge_dp_config_stale_action`, which the role
  adds to the environment of dp hosts only (over the same names in `ferrum_edge_env`, which
  hand-written inventories may still use).
- `kubernetes.createNamespace: false` stops `destroy --delete-data` from deleting a namespace an
  earlier deployment created (reported `skipped`), as documented.
- Destroy keeps an ExternalSecret or Certificate whose output Secret cannot be read, so a later
  destroy can still label and remove both.
- The documented race window for deleting a Bastion-created namespace covers the whole final
  listing (one API request per resource type), not one round trip: writers must be stopped for
  the whole destroy.
- Destroy removes a destroyed target's deployed render together with its record, so a targeted or
  partial destroy no longer leaves a render that blocks a later whole-environment destroy
  (BST-5206) or shows as deployed in `status`, `drift` and `diff`.
- `destroy --delete-data` on VM targets after a destroy that kept data deletes that data through
  this stack's kept-data markers; a host whose data is unmarked or another stack's, or that holds
  a Ferrum installation Bastion did not record, is refused, and each data directory is deleted
  only when the ownership record or its marker proves it is this stack's.
- Migration onboarding's cutover plan no longer says GitForgeOps v1.0.1 validates the tree imported from
  every bundled example. It does for NGINX and Traefik only: Envoy, Istio and Kong import, then fail
  `gitforgeops validate` on `retry.backoff` (GitForgeOps #800, fixed after v1.0.1). The plan now names the
  converted proxies that carry a retry policy and, for a GitForgeOps hand-off, a pre-check that
  `gitforgeops validate` passed on the tree imported from this conversion; the migration guide and integration
  case I cover the NGINX, Traefik, Envoy, Istio and Kong examples (#39).
- A VM host in both `ferrum_cp` and `ferrum_dp` is refused (BST-3065), and VM roles and the
  generated CP gRPC URLs follow what `site.yml` runs: a host in `ferrum_cp` runs a control plane
  only.
- `gitops/gitforgeops/bootstrap.sh --execute`: a failing command inside step 1 (for example
  `template_update.py detect-baseline --write`), step 3 (the settings plan before `--apply`) or step 4 no
  longer goes unnoticed. Those steps ran as `( ... ) || step_fail`, where Bash ignores errexit, so only each
  group's last command counted and the run could apply settings, set `FERRUM_GATEWAY_URL`, open the
  configuration pull request and exit 0. Each step now runs with errexit in force and exits 5 at the first
  failure. The test suite covers this with stubbed tools (T8).
- Every deploy, provision, apply and destroy journals its start in the history (status `running`)
  under the deployment lock before it changes anything, and deploy records its end before
  releasing the lock. A run cut off before its end takes promotion evidence away (BST-5103) and
  counts as a later run for `--resume`, which also refuses after a deployment lock another run
  left (BST-5012). Planning no longer marks a run `succeeded`, so a run refused at its plan gate
  can be resumed.

- A destroy without `--delete-data` records the releases the deployed render installs and the
  cluster uid, so the later `destroy --delete-data` acts on the same cluster and finds every claim.
- `provision` renders and records only targets with managed infrastructure, so a target it does not
  deploy no longer reads as deployed or blocks a destroy of the environment (BST-5206).
- CLI Compose e2e (scenario 6): the Anvil HTTP/3 check read `outcome.protocol_status.protocol` (the
  protocol family, `http`) and a per-attempt `response.status` that Anvil records do not have, so it
  failed every successful HTTP/3 200. It now requires a completed transport, `response.http_version`
  `HTTP/3` with status 200 and an `h3` attempt with `response_status` 200
  (`tests/e2e/cli/anvil_h3_check.py`), tested offline in `make test-unit` against reduced records.
- `provision` updates only `infrastructure/` in the deployed render (preserving any deployed
  application render such as a VM target's `inventory.yml`) and records only the `infrastructure`
  identity part (`infraOnly` when no application was deployed, preserving legacy application
  renders' identity and Kubernetes inventory when no record exists yet); `deploy` updates only the
  application files (preserving any provisioned `infrastructure/` even if `infrastructure` was
  removed from the stack) and records only the application identity part, and `destroy` compares
  only the recorded identity parts and never skips application teardown while an application render
  is present.
- Updated `serde_json` to `1.0.157` in `Cargo.lock` (addresses RUSTSEC-2026-0649).
- `deploy`, `apply`, `provision` and `destroy` re-check deployment identity (and `destroy`
  re-checks deployment evidence) after acquiring the deployment lock, preventing an interactive
  destroy paused at confirmation from acting on stale state.
- `validate` refuses an inline VM host in `ferrum_foundry` or `ferrum_nexus` that is not also in
  `ferrum_edge` (`ferrum_cp` in cp-dp mode) (BST-3079). Foundry and Nexus reach the Edge admin API on
  their own host's loopback and Bastion exposes it nowhere else, so such a split inventory passed
  `validate`, `lock` and `render` and then always failed `deploy` at Foundry's readiness gate. The
  check applies whether or not the product is enabled, since `site.yml` runs the role on every host in
  the group; `destroy` still runs for such a stack so an earlier deploy can be torn down.
- `destroy` checks Kubernetes cluster/namespace aliasing (BST-5210) before any removal, including
  for an unrecorded target selected with `--target`.
- The sample `kubernetes/manifests/resourcequota-example.yaml` refused the api-management gateway
  Service: it allowed two LoadBalancers but `services.nodeports: "0"`, and a LoadBalancer Service is
  also allocated a NodePort per port. It now allows six (two LoadBalancers with http, https and
  https-quic), `kubernetes/README.md` explains the sizing, and `tests/e2e/kubernetes/static.sh` checks
  the quota against the profile's rendered Services (#36).
- Legacy Kubernetes state without per-attempt records reads the preserved deployed render's
  releases (`values/*.yaml`) and Bastion-managed Secrets (`README.md` / `values/*.yaml`) before
  teardown and persists them into kept-data records; repeated data-keeping destroys also store any
  newly readable `clusterUid` even when the render was reconstructed.
- Ansible `ferrum_edge` container method on SELinux hosts (RHEL family, Podman or Docker): the
  `ferrum-edge validate` candidate, the resources document and the state directory are mounted
  with a private container label (`Z`) when the host reports SELinux enabled, so file-mode
  deployments no longer fail validation with "Configuration file not found" (#9). Hosts without
  SELinux keep the unlabeled mounts and an unchanged unit. Before relabeling, the role refuses a
  symlinked state directory, one whose name needs escaping, a mount nested in it, an overlap with
  the Nexus data directory, and a resources path that names a directory; the unit itself refuses to
  start while a filesystem is mounted inside the (resolved) state directory or the resources
  document is not a regular file.
- Ansible `ferrum_edge` container method on SELinux hosts: the check before relabeling no longer
  falls back to the configured state directory when it cannot resolve it (a failure stops the run),
  and it now compares the state directory with every Nexus data directory the host knows of
  (configured, recorded in `bastion.json`, or mounted by an installed `ferrum-nexus.service`)
  through symlinks, bind mounts and overmounts, and refuses a resources document inside one (also
  where a symlink at the resources path would be replaced by the document) and an identity file
  name (`ferrum_host_dir_id_file`) that is not a plain name, or a resources path at the state
  directory or its identity file or named, where configured or where it resolves, with characters
  the unit cannot carry unquoted. The configured Nexus directory counts on Nexus hosts and, on
  Edge-only hosts, where it holds kept data or an identity file other than Edge's recorded one. It runs before the state directory is created and in the `site.yml` and `upgrade.yml` preflights,
  before any product changes. The unit also refuses to start unless the state directory still
  resolves to the checked path and holds the `.bastion-id` recorded for Edge, or when the resources
  document is a symlink or resolves elsewhere than the role checked. `ansible/README.md` no longer claims `python3-libselinux` is needed for
  Ansible to detect SELinux.
- `--resume` verifies the run's saved `renderDigest` (catching edits to external inputs such as
  `products.edge.configFile` under the same lock, BST-5012), refusing on a recovered deployment
  lock keeps that lock record intact for retries, and the infrastructure planning phase never
  persists a terminal `succeeded` status on disk before apply.
- VM cp-dp control planes started on no path: Edge refuses plaintext CP/DP gRPC on a non-loopback
  address without `FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT`, and Bastion delivers no gRPC certificate to VM
  hosts. With `grpcTls.mode: disabled` (non-protected environments) the VM render now sets
  `FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT=true`, as the Kubernetes path sets `grpc.allowPlaintext`; `validate`
  refuses gRPC TLS for a VM target that runs a control plane (BST-3088; BST-3074 is suppressed while
  BST-3088 applies) instead of a render warning that pointed at Ansible role variables that do not
  exist (`destroy` still accepts such a stack, so an earlier deployment can be removed). BST-4109 now
  covers admin TLS only (#34).
- `ansible/roles/ferrum_host/tasks/remove.yml` writes kept-data markers before deleting
  `bastion.json`, so an interrupted removal keeps host ownership proof for retry.
- `ferrum_edge` container method, file mode: a changed resources document restarts the service
  instead of sending SIGHUP. The unit bind-mounts the single file and the validated swap renames a
  new file over it, so the running container kept the previous document and `apply`/`verify`
  reported success while the old routes were still served. Every run also restarts a running
  container whose mounted document is not the live file (another inode), which repairs hosts an
  earlier run left serving a replaced document. The binary method keeps the SIGHUP reload.
- Ansible `ferrum_nexus` on SELinux hosts (RHEL family, Podman or Docker): the data directory is
  mounted at `/app/data` with a private container label (`Z`) when the host reports SELinux enabled,
  so Nexus no longer crash-loops with `SqliteError: unable to open database file` on an enforcing
  host (the container could not create its SQLite database in a `var_lib_t` directory). Hosts
  without SELinux keep the unlabeled mount and an unchanged unit. Before any product changes,
  `site.yml` and `upgrade.yml` (and the role) refuse a data directory whose name needs escaping, has
  a filesystem mounted inside it, or overlaps an Edge state directory (configured, recorded in
  `bastion.json` or named by an installed Edge unit; by resolved path, by path inside the filesystem
  per the visible mount, so bind mounts count, also binds inside the Edge directory, and by device
  and inode); the unit itself refuses to start unless the data directory still resolves to the
  checked path and holds the `.bastion-id` recorded for it (another filesystem mounted there, or a
  missing data volume), and while a filesystem is mounted inside it.
- A Kubernetes redeploy with Helm 4 restores a workload someone scaled by hand (issue #33). Helm 4
  installs releases with server-side apply, so after `kubectl scale` the next upgrade failed with
  BST-6004 (`conflict with "kubectl" with subresource "scale" ... .spec.replicas`), left the
  Deployment below the configured replica count, and every retry failed the same way. `deploy`
  and the rendered `deploy.sh` now read `helm get metadata` before each upgrade and pass
  `--force-conflicts` when Helm reports the release as server-side applied (`applyMethod: ssa`),
  so the rendered values win as they do with Helm 3's three-way merge. Helm 3 and releases Helm
  last applied client-side never get the flag (Helm 3 does not know it and Helm 4 rejects it for
  them). Metadata that cannot be read (other than a release not installed yet) is retried, then
  stops the deploy before the upgrade (BST-6004). Only fields the charts render are forced; fields they do not render (for example
  `replicas` when the Edge chart's own `autoscaling.enabled` is set) stay with their other managers.

### Security

- Schema errors no longer repeat the rejected value, in text or JSON. A credential written where a
  secret reference belongs (`edgeAdminJwt: <value>`) was printed by every command that reads the
  stack. The message names the path and what the schema expects.
- Kubernetes data planes no longer hold the control plane's admin credentials or reach its admin
  API. The `ferrum-dp` release reads its admin JWT key from its own Secret
  `ferrum-edge-dp-credentials` (new `spec.secrets.edgeDpAdminJwt`, generated by default in the
  `distributed` and `hybrid` profiles, and refused when its reference or, at deploy, its value
  equals that of `edgeAdminJwt`, `edgeCpDpJwt` or `edgeAdminJwtViewer`, or when it is read from
  `ferrum-edge-credentials`), no longer receives the viewer key, no longer mounts `ferrum-edge-admin-tls`
  (its admin API stays on loopback), and the `ferrum-cp` NetworkPolicy no longer lists data-plane
  pods: Bastion's NetworkPolicy `ferrum-cp-grpc-from-dp` (`manifests/network-policies.yaml`)
  admits them to the control plane's gRPC port (50051) only. A namespace that runs only data
  planes no longer receives the control plane's admin or viewer key in `ferrum-edge-credentials`;
  on upgrade, the control plane's admin and viewer keys that Bastion wrote there earlier
  (managed-keys annotation) are removed with a JSON patch once the target's last release has
  rolled out, also when the Secret is re-applied in the same run or holds no generated key; they
  also leave the deployment record. They
  are kept while a `ferrum-cp` or `ferrum-edge` release the layout no longer lists is still
  installed in the namespace. Other keys a layout stops placing are left in place, keys a
  `kubernetes:` reference reads are kept,
  the patch applies only while the Secret still carries the stack's ownership labels, and a deploy
  that cannot read the Secret for this check fails instead of reporting success. `verify` probes a
  data plane over plaintext loopback and falls back to TLS for one not yet redeployed. `destroy` does not require `edgeDpAdminJwt`, so stacks deployed
  before it existed can be torn down unchanged. The hand-usable
  `kubernetes/helm/values-profiles/distributed` profile follows suit: `ferrum-dp` reads
  `ferrum-edge-dp-credentials` and trusts the control plane through the CA-only Secret
  `ferrum-cp-grpc-ca` (no longer `ferrum-cp-grpc-tls`, which holds the control plane's gRPC
  private key), the `ferrum-cp` selectors admit Foundry only, and the new
  `kubernetes/manifests/networkpolicy-distributed-cp-grpc.yaml` admits data planes to gRPC only.
  - **Breaking:** a `custom`-profile cp-dp stack with a Kubernetes data plane must declare
    `spec.secrets.edgeDpAdminJwt` (BST-3040), with a value different from the control plane's keys.
  - **Breaking:** with `observability.prometheus.serviceMonitor`, the data-plane release no longer
    renders a ServiceMonitor (BST-4106): data planes keep their admin API on loopback and hold no
    admin TLS key, so Prometheus no longer scrapes data planes through a ServiceMonitor on these
    stacks. The control plane's ServiceMonitor is unchanged.
  - **Breaking (hand-usable `distributed` profile only):** before upgrading `ferrum-cp`, apply
    `kubernetes/manifests/networkpolicy-distributed-cp-grpc.yaml`, because the upgraded `ferrum-cp`
    NetworkPolicy no longer admits data planes and they would lose the control plane's gRPC port.
    Before upgrading `ferrum-dp`, create `ferrum-edge-dp-credentials` (key `admin-jwt-secret`, a
    value of its own) and `ferrum-cp-grpc-ca` (key `ca.crt` only) in the data planes' namespace;
    the new pods do not start without them.
  - **Standalone bundle (`deploy.sh`):** create `ferrum-edge-dp-credentials` before running it. The
    bundle does not remove keys from an existing Secret: in a namespace that runs only data planes,
    delete `admin-jwt-secret` and `admin-jwt-viewer-secret` from `ferrum-edge-credentials` by hand
    once the data planes run the new release.
  - **After upgrading, rotate credentials the data planes held:** every Kubernetes data plane of a
    cp-dp stack had the control plane's admin JWT key and admin TLS private key, so treat
    `edgeAdminJwt` (shared with Foundry and Nexus) and the Edge admin TLS certificate and key
    (`ferrum-edge-admin-tls`) as exposed to the data-plane tier and replace them once every data
    plane runs the new release; rotate `edgeAdminJwtViewer` too if declared. With the hand-usable
    `distributed` profile, also replace the control plane's gRPC server key (`ferrum-cp-grpc-tls`).
    Bastion does not rotate secrets itself (`docs/security/secrets.md`, "Rotation").
- VM hosts: each product's secret settings file (`/etc/ferrum/<service>.secrets.env`) is now readable
  by root only (mode 0600, owner and group root; it was 0640 with the shared group `ferrum`).
  systemd reads it as root, so no service account needs it. `site.yml` (the CLI's `deploy`) corrects
  the files an earlier version wrote, also those of a product the host no longer lists, and
  `verify.yml` requires the new owner and mode. `vm/cloud-init/ferrum-edge.yaml` sets the same.
  - Foundry on a VM now runs as a system account of its own, `ferrum-foundry` (UID/GID 65530), which
    the role creates, instead of the image's UID 65532, the `ferrum` account Edge runs as. Set
    `ferrum_foundry_uid` / `ferrum_foundry_gid_runtime` if another account or group already holds
    65530: the role refuses the host before Foundry changes.
  - **Upgrade:** the first `deploy` restarts Edge, Foundry and Nexus once each. Until it has run,
    `verify` fails on a host an earlier version set up. Something of yours that reads a secret
    settings file through the `ferrum` group needs access of its own. On a host that also runs
    Edge, rotate the Foundry and Nexus secrets that can be replaced after the first `deploy`
    (`docs/security/secrets.md`, "Rotation"; `NEXUS_SECRET_KEY` cannot be replaced in place).
    A product the host no longer lists, for example Foundry on a data-plane host, keeps its old unit
    and account until you stop and disable it there.
- VM data planes no longer receive the control plane's admin JWT keys, as Kubernetes data planes no
  longer do. In dp mode the `ferrum_edge` role takes the `FERRUM_ADMIN_JWT_SECRET` Edge requires from
  a key of the data planes' own, `spec.secrets.edgeDpAdminJwt` (`BASTION_SECRET_EDGE_DP_ADMIN_JWT`,
  or a native reference in the new `ferrum_edge_dp_admin_jwt_ref`; generated by default in the
  `distributed` and `hybrid` profiles), never writes the viewer key, and refuses a key equal to the
  control plane's admin, viewer or CP/DP key before it changes the host. The CLI resolves the
  control plane's admin and viewer keys, and Foundry's and Nexus's secrets, only for VM targets that
  run a control plane, and refuses (BST-3045) an `edgeDpAdminJwt` whose value is one of the control
  plane's keys. The role also leaves out secrets a mode does not use (`FERRUM_DB_URL` in file mode,
  `FERRUM_CP_DP_GRPC_JWT_SECRET` in file and database mode), and `site.yml` and `upgrade.yml` refuse
  a data-plane host that is also in `ferrum_foundry` or `ferrum_nexus`. The next deploy rewrites the
  settings files of existing data-plane hosts without the control plane's keys and restarts Edge
  there, one host at a time. `destroy` does not require `edgeDpAdminJwt`.
  - **Breaking:** a `custom`-profile cp-dp stack with an Ansible-managed VM data plane must declare
    `spec.secrets.edgeDpAdminJwt` (BST-3040), with a value different from the control plane's keys.
    In a protected environment it cannot be `generate`, the default of the `distributed` and
    `hybrid` profiles (BST-3031), and it cannot be a `kubernetes` or `externalSecret` reference
    (BST-3041).
  - **Breaking (Ansible bundle used by hand):** export `BASTION_SECRET_EDGE_DP_ADMIN_JWT`, or set
    `ferrum_edge_dp_admin_jwt_ref`, before running `site.yml` or `upgrade.yml` on `ferrum_dp` hosts;
    `BASTION_SECRET_EDGE_ADMIN_JWT` and `ferrum_edge_secret_refs.FERRUM_ADMIN_JWT_SECRET` are not
    used there.
  - **After upgrading, rotate credentials the data-plane hosts held:** once every VM data plane runs
    the new configuration, replace `edgeAdminJwt` (shared with Foundry and Nexus), and
    `edgeAdminJwtViewer` if declared, if data-plane hosts are less trusted than the control plane.
- The Ansible roles run their inline Python helpers (as root) with `python3 -I` from `/`
  (`chdir: /`), so a `json.py` or similar file in the connecting user's working directory, or a
  `PYTHON*` variable, can no longer change what they import. `tests/unit/test_ansible_python_helpers.py`
  fails on any Python helper in `ansible/` that runs without both.
- `ferrum-foundry` chart: the bundled oauth2-proxy now always strips a client-supplied
  `X-Ferrum-Namespaces` header. When neither `oauth2Proxy.namespaces` nor
  `oauth2Proxy.namespacesClaim` was set (for example a role taken from `oauth2Proxy.roleClaim`),
  the header was not listed in `injectRequestHeaders`, so oauth2-proxy forwarded a copy the client
  sent and a signed-in viewer or operator could choose its own Foundry namespace grant. The entry is
  now always present with `preserveRequestValue: false`, injecting nothing when no namespace source
  is configured. Stacks rendered by `ferrum-bastion` always set one of the two and were not
  affected.
- VM data planes no longer receive the Edge database URL. The `ferrum_edge` role leaves
  `FERRUM_DB_URL` (value and native reference) out of a `dp` host's settings files and container
  environment, and the CLI resolves `BASTION_SECRET_EDGE_DB_URL` (and renders its native
  reference) only for VM targets that run an Edge control plane or a database-mode Edge. The next
  deploy removes the value from existing data-plane hosts. Those hosts held the database
  credentials until then: rotate them after redeploying if data-plane hosts are less trusted than
  the control plane.
- Deploy refuses ExternalSecrets and Certificates Bastion did not create (BST-5305) and Secrets
  their controllers would overwrite (BST-5306), and applies its manifests object by object;
  destroy removes Bastion's own ExternalSecrets and Certificates and the Secrets written for them.
- Foundry's oauth2-proxy (Compose production overlay and the `ferrum-foundry` chart) now refreshes
  sessions with the identity provider after a minute (`--cookie-refresh=1m`) and lets cookies lapse
  8 hours after the last refresh (`--cookie-expire=8h`); before, a session was never re-checked and
  stayed valid for 168 hours, so a user disabled at the provider or removed from an allowed group
  kept their Foundry role. The chart exposes `oauth2Proxy.cookieRefresh` / `cookieExpire` (refresh
  must be shorter); the overlay's nginx passes the re-issued cookie, split or not, to the browser
  and keeps the 32 kB header buffers for oauth2-proxy responses and browser requests. Without a
  refresh token from the provider (some need `offline_access`), a session ends when the earlier of
  its access token and ID token expires, at most 8 hours after sign-in; group changes need a
  provider that returns a new ID token on refresh (chart and Compose READMEs). Compose: recreate
  the `proxy` container after updating the bundle (nginx reads `config/nginx/` only at start); with
  the old nginx configuration the refreshed cookie never reaches the browser.
- VM Nexus (`ferrum_nexus` role) runs as `ferrum-nexus` (UID/GID 65531), a system account without
  a login shell that the role creates, instead of the image's UID 1000, which on most hosts is the
  first login account and so owned the portal's SQLite database. The role refuses a UID or GID
  another account or group holds, so an inventory that sets `ferrum_nexus_uid: 1000` is now refused
  where a login account holds that UID. On the first run after the upgrade Nexus is briefly down:
  the role stops it and moves the existing data directory's UID 1000 entries to `ferrum-nexus`,
  changing ownership without following links and on the directory's filesystem only, removing
  their POSIX ACLs and group and other write bits, and starts it again with the new unit. Checks
  that do not need Nexus stopped (mounts below the directory, hard-linked files of the old owner,
  subdirectories others may write to, a container runtime that cannot be reached) refuse before it
  stops; a process of another account with files below the directory open refuses the move once it
  has. A move interrupted, or refused after it has started, leaves the directory to root alone and
  is finished by the next run; Nexus stays stopped until then. See the upgrade note in `ansible/README.md` (a reboot
  after the upgrade is recommended).
- Compose deploy and destroy refuse a project holding containers, networks or volumes without this
  stack environment's ownership labels (BST-5307).
- Each target's last successful deployment is recorded in
  `.bastion/deployments/<stack>/<env>/<target>.json`: its identity (Compose project, kube context
  and namespace, VM inventory file, infrastructure blueprint) and, on Kubernetes, the releases,
  Secrets, ConfigMap and `manifests/` objects it installed. A deployment that fails, at its
  preflight or at any step, does not replace it. Destroy refuses when the stack no longer names
  what was deployed (BST-5206), stops on an unreadable record (BST-5013), and fails when nothing
  was deployed from the state directory (BST-7002) instead of reporting success.
- Kubernetes destroy also removes the Helm releases, Secrets, ConfigMap and `manifests/` objects
  that earlier deployments installed and the stack has since dropped, each after its ownership
  labels were read.
- Destroy of managed infrastructure in a remote state backend (s3, azurerm, gcs) works from a fresh
  state directory, guarded by the destroy-plan owner check: the cloud-qualification
  `mode: teardown` dispatch can remove an interrupted run. BST-7002 still applies to local state.
- An infrastructure destroy plan that deletes nothing while a provision of the target is on record
  fails (BST-6302) instead of reporting success; destroy records `<target>/infra-destroy`.
- A target whose application teardown failed keeps its managed infrastructure until a later
  destroy removes the application.
- `deploy`, `apply` and `provision` refuse a target whose last successful deployment runs under
  other names (Compose project, kube context or namespace, VM inventory file, infrastructure
  provider or blueprint) than the stack gives (BST-5207): the first deployment would keep running
  with nothing that tracks it.
- The Compose `up`/`down` ownership check also matches networks and volumes by the exact names the
  rendered Compose files give them, whatever Compose project label they carry (BST-5307).
- A Kubernetes coordination Lease without this stack environment's ownership labels is never
  acquired, renewed or deleted, even when expired or with `--force-unlock` (BST-5308).
- `destroy` labels a cert-manager Certificate's Secret as Bastion's before deleting the
  Certificate, so a retried destroy still removes the Secret.
- The rendered Kubernetes `deploy.sh` refuses ExternalSecrets, Certificates and controller-written
  Secrets that Bastion does not own (the BST-5305/5306 checks), and creates absent ones without
  replacing anything before applying.
- `destroy --delete-data` deletes a Bastion-created namespace right after the listing that found
  it clean; the remaining one-round-trip race is documented as a residual risk.
- `--resume` refuses a run started by another command or with another target selection
  (BST-5012). Promotion (`promotesFrom`, BST-5103) credits a source target only when its latest
  successful `deploy` or `apply` records that target's own deployment and verify steps as
  succeeded.
- `lock` refuses a suite downgrade (BST-2005) before it reads `upgradeFrom`: an older suite that
  lists a newer one does not permit a move to it.
- `ferrum_host` refuses a host with no ownership record that already has files at the product
  roles' configured paths or an installed Ferrum unit (stopped or disabled included). Hosts built
  from the Packer image need `-e bastion_adopt_host=true` once.
- `infrastructure.backend.config` accepts only the documented non-secret parameters of each backend
  type: credential keys (BST-3023) and unknown keys (BST-3024) are refused before `backend.tf` is
  written. Authenticate state backends natively.
- Infrastructure destroy reads the saved destroy plan and applies it only when the state belongs to
  this stack, environment and target (BST-5204), refusing a state whose owner cannot be
  established (BST-5205). Blueprints take `target_name` and tag every resource `bastion-target`. Two targets may not share a remote state (BST-3025).
- Azure provisioning with `ARM_USE_OIDC` (or a backend's `use_oidc`) passes the GitHub Actions OIDC
  request variables to OpenTofu only; the token is redacted and never printed or put in argv.
- Ansible `site.yml` refuses a host without an ownership record that already holds a Ferrum
  installation (files, a running service, a Foundry or Nexus container) unless
  `-e bastion_adopt_host=true`; data kept by this stack's own `remove.yml` is marked and taken back.
- Destroying an Azure PostgreSQL server refuses while its deletion lock exists
  (`prevent_destroy`); the two-step removal is documented.
- Environment overrides may not set `products.nexus.image`: the lockfile pins one Nexus image per
  stack (BST-3026).
- CLI `destroy` refuses a target with managed infrastructure unless `--delete-data` is given (BST-5203,
  before any confirmation or removal): `tofu destroy` removes the whole blueprint, including a database
  and disks it holds, and has no data-keeping variant. Previously the blueprint was destroyed without
  `--delete-data`, contrary to the documentation.
- CLI `--update-lock` is refused in protected environments also when the lock is current (BST-4003),
  not only when it is missing or stale.

- Ansible `ferrum_host` reads `/etc/ferrum/bastion.json` before changing a host and refuses one recorded
  for another stack or environment (or not `managed`) instead of overwriting the record; take a host over
  deliberately with `-e bastion_adopt_host=true`. `upgrade.yml` now also requires a matching record.
- CI templates: pull-request plans run with no cloud identity (GitHub plan job without `id-token`, the
  `plan-cloud` job removed; GitLab plan jobs without ID tokens; Azure DevOps plan without a service
  connection, `serviceConnectionPlan` removed). Cloud login happens only in approval-gated deploy jobs.
  `BASTION_AWS_PLAN_ROLE_ARN` is no longer used.
- GitHub Actions version comments now name the exact release (`actions/upload-artifact` v7.0.2,
  `actions/download-artifact` v8.0.2, `Swatinem/rust-cache` v2.9.3); `dtolnay/rust-toolchain` publishes
  no release tags, so its pin is annotated as the `stable` branch commit it is.
- AWS edge fleet and the CloudFormation single instance grant Session Manager through an inline policy
  with only `ssm:UpdateInstanceInformation` and the four `ssmmessages` channel actions instead of
  `AmazonSSMManagedInstanceCore` (which also allows `ssm:GetParameter(s)` on every parameter). Existing
  fleets: the plan replaces the policy attachment with an inline role policy.
- CloudFormation `SecretArns` and `SecretKmsKeyArns` accept full ARNs only (no `*`).
- `cloud-native/aws/render.sh` reads the tfvars file with `-var-file` against edge-cloud-init's own
  variable declarations instead of pasting it into HCL, so it cannot add blocks or call functions.
- Admin and SSH CIDR inputs of the AWS, Azure and GCP fleets reject prefixes shorter than `/8` (IPv4)
  or `/32` (IPv6) (accidental-exposure guard, not a security boundary).
- GCP fleet refuses the Compute Engine and App Engine default service accounts as
  `existing_service_account_email`.
- Azure cloud-native render accepts only Key Vault hosts as `key_vault_uri` (public cloud vaults in
  this render).
- Documented known limitations with tightening steps: database TLS `require` (AWS blueprint, GCP fleet)
  and the Cloud SQL Edge user's `cloudsqlsuperuser` membership (`docs/security/shared-responsibility.md`).
- Opt-in real-cloud qualification: `.github/workflows/cloud-qualification.yml` (manual dispatch only,
  authorization phrase, protected environment with reviewers, OIDC, hard time limit, unconditional
  teardown with an empty-state check) and `tests/qualification/cloud/`. No run has been recorded.
- CLI Kubernetes ownership: `deploy` refuses an existing namespace (BST-5301, use
  `kubernetes.createNamespace: false`), Helm release (BST-5302, adoption is not implemented), Secret
  (BST-5303) or file-mode resources ConfigMap (BST-5304) of the same name that lacks this stack
  environment's ownership labels instead of taking it over. A new read-only first step, `preflight`,
  runs these checks before anything changes. `destroy` takes the deployment Lease, uninstalls only
  releases `helm list --selector` returns (and removes nothing when that listing fails), deletes Secrets
  and the ConfigMap by name after a label check (no more label-selector deletes for them), and with
  `--delete-data` deletes the PostgreSQL and Nexus PVCs that carry this stack environment's ownership
  labels (also when an earlier destroy without `--delete-data` kept them; the `bastion-postgres` claim
  template now carries `commonLabels`) and a Bastion-created namespace only when no object without the
  labels remains in it; everything else is reported `skipped`.
- CLI Kubernetes Lease taken atomically (`kubectl create -f -`, or `kubectl replace -f -` with the
  observed `resourceVersion`) by `deploy` and `destroy`, and renewed before every step; a lost race or
  a Lease lost during the run is BST-5002 and stops the run, an unparsable Lease BST-5003 (never
  treated as free). The Lease is deleted only after a fresh read shows this run still holds it, also
  when the Lease step itself failed or the run was interrupted.
- CLI protected environments: a saved infrastructure plan that destroys or replaces resources (or
  whose summary cannot be read) is applied only with the new `--allow-destroy` on `provision`/`apply`
  or a second typed confirmation (BST-5105); experimental components (profile, target types,
  infrastructure providers/blueprints; ADR-0009) need the new `--allow-experimental` on
  `provision`/`deploy`/`apply` (BST-5106); managed infrastructure needs a remote state backend
  (BST-3094).
- CLI `destroy` with local Terraform state reports `failed` (BST-6301, resources may still exist)
  when the state file is missing although the history records a succeeded provision.
- CLI validation refuses `{{`, `{%` and `{#` in stack values that reach the Ansible inventory or
  group_vars (BST-3018), which Ansible would evaluate on the controller.
- CLI redaction: values are registered as resolved and trimmed, each also base64-encoded, and each
  line (16 characters or more, PEM armor lines excepted) of a multi-line value, so indented, CRLF and
  JSON-escaped renderings are caught; tool output is redacted before it is truncated, and every
  report, error and progress line (human and JSON) is redacted again as printed.
- CLI timeouts kill the whole process group of the timed-out command (grandchildren included) and no
  longer wait for output pipes held open by a surviving grandchild. Because each command runs in
  its own process group, Bastion forwards Ctrl-C, SIGTERM and SIGHUP to it as one SIGINT (so
  `tofu apply` or `helm upgrade` can stop cleanly), starts no further step and exits 1 with BST-6005;
  the command is killed if it has not exited 60 s later. A second interrupt kills it and exits 130 at
  once. The Kubernetes Lease is still released after an interrupt. Tools run without a terminal and
  cannot prompt: Ansible's ssh gets `-o BatchMode=yes` (appended to `ANSIBLE_SSH_EXTRA_ARGS`) and every
  tool `GIT_TERMINAL_PROMPT=0`, so a missing credential or unknown host key fails instead of hanging.
- Destroy no longer deletes managed infrastructure while the application teardown left an object
  in place that is still there (a release or object with Bastion's names but without the ownership
  labels, or whose ownership cannot be read): the target fails with BST-5309.
- `docker compose` gets no `COMPOSE_*` variable from the caller's environment, so an exported
  `COMPOSE_FILE` or `COMPOSE_PROFILES` can no longer make Compose load files the BST-5307 ownership
  check never read.
- The rendered Kubernetes `deploy.sh` sets the stack's kube context (and every other stack value)
  as a shell-quoted literal; a context holding shell syntax was expanded as the default of
  `${KUBE_CONTEXT:-…}`.
- The rendered `deploy.sh` refuses an existing Helm release without this stack environment's
  ownership labels (BST-5302, checked before anything changes and again before each upgrade) and an
  existing resources ConfigMap without them (BST-5304), and creates the ConfigMap create-only with
  the labels before updating it.
- `provision` and `apply` read their saved plan (`tofu show -json`) and refuse, before `tofu apply`,
  a state that another stack, environment or target owns (BST-5204), or a non-empty state of
  unknown ownership that the plan would change (BST-5205), such as a second stack file pointed at
  the same state key.
- A destroy without `--delete-data` keeps the target's deployment record, marked `dataKeptBy`
  (and writes one from the render for a deployment that never succeeded), so a later
  `destroy --delete-data` still finds the kept claims, even of a release the stack has dropped,
  and a deployment under other names is refused (BST-5207). `status` reports `dataKeptBy`.
- `deploy`, `apply` and `provision` refuse other names than the render of a failed first
  deployment (BST-5207), so what that attempt installed is not left untracked.
- Kubernetes deployment records name the cluster (`clusterUid`, the uid of its `kube-system`
  namespace). Deploy refuses (BST-5207), and destroy fails the target with BST-5206 and removes
  nothing, when the kube context now reaches another cluster or the cluster cannot be identified.
- Kubernetes destroy removes nothing of a target (no uninstall, PersistentVolumeClaim, Secret,
  ConfigMap, manifest object or namespace) while a Helm release of its names exists without this
  stack environment's ownership labels (BST-5302): that release may use the claims and Secrets
  destroy would delete.
- helm no longer gets the caller's `HELM_KUBE*` connection overrides, `HELM_NAMESPACE` or
  `HELM_DRIVER` (`HELM_DRIVER_SQL_CONNECTION_STRING`): it reaches the same cluster, namespace and
  release records as kubectl, through the same kubeconfig and context.
- `gcp-mig-fleet` refuses `dns_managed_zone` unless `dns_record_replaces_existing = true`:
  `google_dns_record_set` replaces an existing record set of that name and type on apply (which
  no saved-plan owner check can see) and deletes it on destroy.
