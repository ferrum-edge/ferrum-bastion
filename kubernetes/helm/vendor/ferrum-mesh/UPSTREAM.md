# ferrum-mesh (vendored upstream chart, DO NOT EDIT)

This directory is a byte-for-byte copy of `charts/ferrum-mesh` from the Ferrum Edge repository.
Local edits are forbidden (ADR-0007). Re-vendor with `scripts/vendor-upstream-charts.sh`
and verify with `scripts/verify-vendored-charts.sh`. Customize through values files only.

| Field | Value |
|---|---|
| Repository | https://github.com/ferrum-edge/ferrum-edge |
| Path | `charts/ferrum-mesh` |
| Tag | `v1.0.1` |
| Commit | `a2974b9f1594de32fec3722612f899946486a8ab` |
| Commit date | 2026-12-04T13:34:47-05:00 |
| Chart version / appVersion | `0.1.0` / `1.0.1` |
| Vendored on | 2026-12-06 |
| Files | 35 |

## File checksums (sha256)

Paths are relative to this directory. `UPSTREAM.md` itself is not listed.

```text
6d44fe3c0535a78c404868dd9473f0a3e33bcb601dfd8b4ccc6c0d4d73764491  Chart.yaml
068523fe528c0f2db7a969202a8844e524d56709e336ca13ccebcec0c3eab64e  README.md
c4cc86dba60c79c10ba01229ac8c24a95011340616802cddee194f8341a71d1c  crds/README.md
2ad62dd1372f56e42a0d8e17b91e39e9c801b28c44df8a93a52dc4e5610f6be5  dashboards/README.md
c7bc2f7e4b2bb6f8d28c95a58295d2896742263af1f0fb6fa267f1c91fb931e5  dashboards/certificate-posture.json
b66d61aea1786966ac9dd050e1055e92ae1304e1ae7ae6f765a3c51c021995bf  dashboards/egress-scope.json
d2f5045e83b5fd3bae678e8ee43a6e99dc2f1642f36d00baac0b33ac21037c53  dashboards/gateway-overview.json
9a31e5cc63c2793aa3112e01eeaee68d76c9ad29f624fc614753d59166e8e8c6  dashboards/mesh-overview.json
25e8e7fa404bd66047ed88b4d53b8083e0f18a24548c76f23fde07878878f0d5  dashboards/policy-deny.json
46b2e21ff632fe769ed25c0de938009a6b27172a45a6aca6ab9c7b8920ad8057  examples/development-values.yaml
9a727184089dadb5f5f791cbd2caa9099c9ad2a91eed5f6b02177ca3e7b1f5da  examples/production-existing-secrets-values.yaml
b0186950c02fe923bd6a9580515f36ca23105336ae37db31094cfa599470326a  templates/NOTES.txt
c7a1dc97d44d56bdb967487099c2035f87084fa51bbfd9ede4602d8701cca0e5  templates/_helpers.tpl
d7f4edc2b39c05a099f30600b741a2d49abdcd4cf5898f2232fbbf8b9b111a96  templates/alerts-prometheusrule.yaml
3d803fafed8805ee66de95ca0d62b6df0036069c875c4066b0db9fe98811d7f8  templates/ambient-daemonset.yaml
d54f70c19a07b15864b6a1cf5a8400e57b864486d3092f14af8356427eeda1b7  templates/ambient-rbac.yaml
d7860268322230babfcf4e5f5676ecfc1a74e4a5d339937345d7f144b13157e0  templates/cni-cleanup-rbac.yaml
f32fb3a1621e64f52b08c5e15d3239112c92ea4027fa9150371933bd2958e919  templates/cni-uninstall-hook.yaml
6d669e3f66a4653534cc30b6a8bbd0eb173bdf5e7a868c0ce3a99448828a24bd  templates/control-plane-deployment.yaml
593f1d5a1692077711f9a8f8caad1bac56f93775681a58db2b3bc3b6e658babe  templates/control-plane-rbac.yaml
f7cbe1dff3b447b6a2d21ba9ddd806dfa0161c98b3fb92198a640ac0dbdfb08a  templates/crds-udpresponseamplificationpolicy.yaml
05d5b1b52137d31a17921cce503ca5a08f511374bcbffa77660f0c7f98856d4b  templates/east-west-gateway-deployment.yaml
e80b324092c4be88d450f864864805ea2dc44d16b74385c3e59e49b6410b9f16  templates/gatewayclass.yaml
35f3cafa2efe0286c837e31cf24982d5b332fa9dfdde12e308d2b205e4351463  templates/injector-deployment.yaml
09e53ea4e5d4693768aa7f9c2f7be88d239dce8a20ea60e34308a3c9b1a19502  templates/metrics-podmonitor.yaml
dce05a36e8e55d4ca96499fb2ccbc9895f6b12c841abe830b80955486920e370  templates/metrics-servicemonitor.yaml
14eb950bc7fdefef41426026df4184be0762d507e74cfe7686f71e19462a9498  templates/node-agent-daemonset.yaml
15016614da3c08e2a49f81b7b21fbb1ed5e2072316231136440231edccdd92e3  templates/node-agent-rbac.yaml
678d23301f42582f29c385a941ab827da02e9f1d8087c747a03599f6c2a1eb8f  templates/observability-dashboards-configmap.yaml
2b6c7a38be9e94422977e89a4f4e6a61ae6fd78e52d6ff9db636a4bef2d476b2  templates/pdb.yaml
06a6fb93c78d262e4d3dce5c839afd919a27c410a86181f20bf5d3c7a1ae1a3c  templates/serviceaccount.yaml
90bf5fafb921ff04b2e3b1ce13e165d9ef315c74a51d8341e091abfde822e707  templates/udp-placement-contract.yaml
bda24691515296e00bfaa537a9b774f0858905ec1a91dea439b06c217a4c3588  templates/validation.yaml
cea5e536f8362ad35833203483616f49a9070786af3a7598777f949057b40b6a  values.schema.json
900cb28dfdce3064219d9094267f9093f3d950b1cb8e7bd7fe6bf8f5dbbfc49a  values.yaml
```
