# ferrum-mesh (vendored upstream chart, DO NOT EDIT)

This directory is a byte-for-byte copy of `charts/ferrum-mesh` from the Ferrum Edge repository.
Local edits are forbidden (ADR-0007). Re-vendor with `scripts/vendor-upstream-charts.sh`
and verify with `scripts/verify-vendored-charts.sh`. Customize through values files only.

| Field | Value |
|---|---|
| Repository | https://github.com/ferrum-edge/ferrum-edge |
| Path | `charts/ferrum-mesh` |
| Tag | `v1.4.0` |
| Commit | `51db83be5d135b3d0351914a5555d52622a98865` |
| Commit date | 2026-12-25T14:55:41-05:00 |
| Chart version / appVersion | `0.1.0` / `1.4.0` |
| Vendored on | 2026-12-26 |
| Files | 36 |

## File checksums (sha256)

Paths are relative to this directory. `UPSTREAM.md` itself is not listed.

```text
aa27757f85778b4696d6da3e947faa25f7f35e1b9292463c6f5aa49ed3896216  Chart.yaml
a841a5cd65455974ffb9d5e214433b5f2ea31dcef7473dcc890b7c9c35b1b44f  README.md
c4cc86dba60c79c10ba01229ac8c24a95011340616802cddee194f8341a71d1c  crds/README.md
94906ae46b9dd210bbbe7b41aae59ced580544c7b246a4a11cc57c0f576d9430  dashboards/README.md
c7bc2f7e4b2bb6f8d28c95a58295d2896742263af1f0fb6fa267f1c91fb931e5  dashboards/certificate-posture.json
9b6825cff8c74e8d5c1168934c2dd85a9c055bf65dfc478a3152ebf62fb45a93  dashboards/egress-scope.json
19ea0f47e070eaa8df65851eab81317354d922d1874119e2804a4633f501faaf  dashboards/gateway-overview.json
5862ac0744618740cf7922576ab0b7351ce94719e8c3bb80b0743083cf633483  dashboards/mesh-overview.json
aa668ba91787c6642ce1f7b760b858c98d4c1080586cd4a457a153eed72e0f10  dashboards/policy-deny.json
2b5b6251d30a3d86d63af6e1bfc81afa9b1e15586b1150dbfb71d658cb29a2c3  examples/development-values.yaml
dba496fa10a567c21e1b2caec1b5620bdf77f1f5a034f294a08baa54dc102570  examples/production-existing-secrets-values.yaml
493c1d85ad6242b858b59e8aa2e09deebdfc09a584a468f9fbd1d52457b55e72  templates/NOTES.txt
d1fc48dfd84a0c349ccbe698f17dad7749782ebf651f4c2373437d9b59551f8c  templates/_helpers.tpl
ce3507703999850e6fd04136db962d5a599bcd76ab58c0e6e2bccf6721341c3c  templates/alerts-prometheusrule.yaml
a1694e6007b770e506c11ec8af73397fc6e457808314f9797d55636b79b0ad8f  templates/ambient-daemonset.yaml
d54f70c19a07b15864b6a1cf5a8400e57b864486d3092f14af8356427eeda1b7  templates/ambient-rbac.yaml
d06793ed57e235ddefbee87190bc490d5fb5b06490869a33bf92801bc97b3350  templates/cni-cleanup-rbac.yaml
e7ec67a1c65c13c74d2473bbcc589015b45bf0b43111340b8cfe42465002e520  templates/cni-uninstall-hook.yaml
6d669e3f66a4653534cc30b6a8bbd0eb173bdf5e7a868c0ce3a99448828a24bd  templates/control-plane-deployment.yaml
fde7e112b30ddc0d9ed628dcfaf0b98570cf173d2eb25e1198a777d50dc84a58  templates/control-plane-rbac.yaml
f7cbe1dff3b447b6a2d21ba9ddd806dfa0161c98b3fb92198a640ac0dbdfb08a  templates/crds-udpresponseamplificationpolicy.yaml
e2217b1a9a2bb10a67e024b12edf2b50abd0c43c4960870279ab6bb3389e0de9  templates/east-west-gateway-deployment.yaml
e80b324092c4be88d450f864864805ea2dc44d16b74385c3e59e49b6410b9f16  templates/gatewayclass.yaml
565ad58fed8b7f373c896e1a149c6ecdfe1437093bc4e41290943baedcb5ca54  templates/injector-deployment.yaml
cd386141ea7553177cc850bed353ea947ac4737ae3e7f71e9c15a1d42e8e52fe  templates/metrics-podmonitor-sidecars.yaml
09e53ea4e5d4693768aa7f9c2f7be88d239dce8a20ea60e34308a3c9b1a19502  templates/metrics-podmonitor.yaml
c66e70b267894fed834758bd1bd97f5cf5443a0db573b3f6dfa6f6f93200592b  templates/metrics-servicemonitor.yaml
dd2f83f85fe8e044caf9afa84c95d297d623939adefe5f5a56c70ff1ebf6b0f8  templates/node-agent-daemonset.yaml
15016614da3c08e2a49f81b7b21fbb1ed5e2072316231136440231edccdd92e3  templates/node-agent-rbac.yaml
678d23301f42582f29c385a941ab827da02e9f1d8087c747a03599f6c2a1eb8f  templates/observability-dashboards-configmap.yaml
2b6c7a38be9e94422977e89a4f4e6a61ae6fd78e52d6ff9db636a4bef2d476b2  templates/pdb.yaml
06a6fb93c78d262e4d3dce5c839afd919a27c410a86181f20bf5d3c7a1ae1a3c  templates/serviceaccount.yaml
90bf5fafb921ff04b2e3b1ce13e165d9ef315c74a51d8341e091abfde822e707  templates/udp-placement-contract.yaml
ed85ebb042730bbc24efc556e1990fdf75c02eed5f0eb1a8bed989f0b176737b  templates/validation.yaml
783b01eb461ba8001fe66580acaa65c1ca25692a6c7130ca78759564468807de  values.schema.json
8b65f87644c878ce17276aa5158f6c23a133ac313c11986a6bd905b7249a4905  values.yaml
```
