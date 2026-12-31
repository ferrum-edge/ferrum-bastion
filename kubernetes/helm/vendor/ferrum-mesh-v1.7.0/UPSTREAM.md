# ferrum-mesh (vendored upstream chart, DO NOT EDIT)

This directory is a byte-for-byte copy of `charts/ferrum-mesh` from the Ferrum Edge repository.
Local edits are forbidden (ADR-0007). Re-vendor with `scripts/vendor-upstream-charts.sh`
and verify with `scripts/verify-vendored-charts.sh`. Customize through values files only.

| Field | Value |
|---|---|
| Repository | https://github.com/ferrum-edge/ferrum-edge |
| Path | `charts/ferrum-mesh` |
| Tag | `v1.7.0` |
| Commit | `4b510626b22ca87b3625f7d3db5a550a617899a8` |
| Commit date | 2026-12-31T03:21:58-05:00 |
| Chart version / appVersion | `0.1.0` / `1.7.0` |
| Vendored on | 2026-12-31 |
| Files | 36 |

## File checksums (sha256)

Paths are relative to this directory. `UPSTREAM.md` itself is not listed.

```text
662d1d8b444fd3e5e1e8f7c82d759eaafa29f57233af3e2ca8a5879a418986bd  Chart.yaml
98886203d7a1b0e36dcf3642c5d975a530f7516170bf9208195b6ba3b04b3864  README.md
c4cc86dba60c79c10ba01229ac8c24a95011340616802cddee194f8341a71d1c  crds/README.md
5f39e1908f6a1ec171180e05b60464e75f3b3361293545faf7bb8a1c13483de6  dashboards/README.md
09c2df30e4ef3bbcf57316a1a1bf7f4655a48456c1eba84a2e13d3b8ac865a8d  dashboards/certificate-posture.json
7b196c7ce0061df413fd5bcc3971b3445420e09dea138f17b5f80579e7a71b29  dashboards/egress-scope.json
19ea0f47e070eaa8df65851eab81317354d922d1874119e2804a4633f501faaf  dashboards/gateway-overview.json
9c310545699ba93cc8c77d7bbb0a50fd6da41fa16b52c7a8751c64ae81f76b9f  dashboards/mesh-overview.json
aa668ba91787c6642ce1f7b760b858c98d4c1080586cd4a457a153eed72e0f10  dashboards/policy-deny.json
2b5b6251d30a3d86d63af6e1bfc81afa9b1e15586b1150dbfb71d658cb29a2c3  examples/development-values.yaml
dba496fa10a567c21e1b2caec1b5620bdf77f1f5a034f294a08baa54dc102570  examples/production-existing-secrets-values.yaml
29d1c570430557630efe2aa29a369fdc7be2b0dd722c82f3ee9dd1ea70b5d53f  templates/NOTES.txt
12f70d57294b9625d8db3d0c4760b5227a2d64a019e97d77a834b7e86f6ec497  templates/_helpers.tpl
43659f4a7e68d2394f93d2ab6f4b74c921801286905614015e7b2ca07b4bd294  templates/alerts-prometheusrule.yaml
33c5814e11dfdbb9c8159b5138db728ce7a2987bce56b2becf7c45b5e65c5254  templates/ambient-daemonset.yaml
d54f70c19a07b15864b6a1cf5a8400e57b864486d3092f14af8356427eeda1b7  templates/ambient-rbac.yaml
d06793ed57e235ddefbee87190bc490d5fb5b06490869a33bf92801bc97b3350  templates/cni-cleanup-rbac.yaml
e7ec67a1c65c13c74d2473bbcc589015b45bf0b43111340b8cfe42465002e520  templates/cni-uninstall-hook.yaml
6d669e3f66a4653534cc30b6a8bbd0eb173bdf5e7a868c0ce3a99448828a24bd  templates/control-plane-deployment.yaml
fde7e112b30ddc0d9ed628dcfaf0b98570cf173d2eb25e1198a777d50dc84a58  templates/control-plane-rbac.yaml
f7cbe1dff3b447b6a2d21ba9ddd806dfa0161c98b3fb92198a640ac0dbdfb08a  templates/crds-udpresponseamplificationpolicy.yaml
630a6cde97b093f990ca7eb672ae407eaf97e1a7652d67f9d85576d1a255ed7f  templates/east-west-gateway-deployment.yaml
e80b324092c4be88d450f864864805ea2dc44d16b74385c3e59e49b6410b9f16  templates/gatewayclass.yaml
565ad58fed8b7f373c896e1a149c6ecdfe1437093bc4e41290943baedcb5ca54  templates/injector-deployment.yaml
cd386141ea7553177cc850bed353ea947ac4737ae3e7f71e9c15a1d42e8e52fe  templates/metrics-podmonitor-sidecars.yaml
09e53ea4e5d4693768aa7f9c2f7be88d239dce8a20ea60e34308a3c9b1a19502  templates/metrics-podmonitor.yaml
c66e70b267894fed834758bd1bd97f5cf5443a0db573b3f6dfa6f6f93200592b  templates/metrics-servicemonitor.yaml
333a39ce38ff1027e3e1bc85663c83aa81d75bcd3ffbb8b6c7116288fa8cdba8  templates/node-agent-daemonset.yaml
15016614da3c08e2a49f81b7b21fbb1ed5e2072316231136440231edccdd92e3  templates/node-agent-rbac.yaml
678d23301f42582f29c385a941ab827da02e9f1d8087c747a03599f6c2a1eb8f  templates/observability-dashboards-configmap.yaml
2b6c7a38be9e94422977e89a4f4e6a61ae6fd78e52d6ff9db636a4bef2d476b2  templates/pdb.yaml
06a6fb93c78d262e4d3dce5c839afd919a27c410a86181f20bf5d3c7a1ae1a3c  templates/serviceaccount.yaml
90bf5fafb921ff04b2e3b1ce13e165d9ef315c74a51d8341e091abfde822e707  templates/udp-placement-contract.yaml
ed85ebb042730bbc24efc556e1990fdf75c02eed5f0eb1a8bed989f0b176737b  templates/validation.yaml
398986d706fe0afebd1d343334bf3664d1b868577a264b5bf9de13162c8cf862  values.schema.json
622fb91a874804f54a803d7955b02c51e61bf6239d528e3e61922e96f4f8e57d  values.yaml
```
