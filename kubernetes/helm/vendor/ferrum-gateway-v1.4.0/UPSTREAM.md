# ferrum-gateway (vendored upstream chart, DO NOT EDIT)

This directory is a byte-for-byte copy of `charts/ferrum-gateway` from the Ferrum Edge repository.
Local edits are forbidden (ADR-0007). Re-vendor with `scripts/vendor-upstream-charts.sh`
and verify with `scripts/verify-vendored-charts.sh`. Customize through values files only.

| Field | Value |
|---|---|
| Repository | https://github.com/ferrum-edge/ferrum-edge |
| Path | `charts/ferrum-gateway` |
| Tag | `v1.4.0` |
| Commit | `51db83be5d135b3d0351914a5555d52622a98865` |
| Commit date | 2026-12-25T14:55:41-05:00 |
| Chart version / appVersion | `0.1.0` / `1.4.0` |
| Vendored on | 2026-12-26 |
| Files | 29 |

## File checksums (sha256)

Paths are relative to this directory. `UPSTREAM.md` itself is not listed.

```text
d7709a67305a6ad917cc74ab6edb886c18d7df4f201ba8bd78502b6afab7cbcf  Chart.yaml
9cfb8e1313e1844c139b3a7be84ba799e5bc861bdcd3ba425f195f3386c62e11  README.md
764a0c1d99f6db8f1608bb752cb0a4b4504f018468f2476f3d0822ad2215d87d  dashboards/gateway-overview.json
0e5b3806994c594bde25c7beae18d4b242367edad49bf363ebe6e97fd987a1b4  examples/audit-spool-values.yaml
aee223025adafd6aa90c0f1d41e5abc0bcec2a90cfb36f60f031a4f8a685417c  examples/cp-values.yaml
89fc9c27a4a4c32fce91d586a6c1fb8708ddcb19dc76579091c8af2ad818dc12  examples/database-values.yaml
f70418645eebcff01b54ff7f90c34bcbe760a9b8747cda76fae4038887097b55  examples/dp-values.yaml
8250237743b66aca14302bf332afaced85592f10b83962365ba40baef7272a7d  examples/file-values.yaml
e44d497259f402e369c55ba3663e12d4fd777a8ef457a1bdfcf53f3dce1fc677  examples/migrate-job-config.yaml
fe774b58bb3a3ee2acb8e7f0c26635ef203ef92c546fe736398c51e5edbf2889  examples/migrate-job-status.yaml
c68c4a528096c7b481f363746b5d9f923afdac4b8b5a279914901c96b2b6dd12  examples/migrate-job-up-dry-run.yaml
a263f5e8961bca2f185d6c761605e95ca9b71aef4068a9996117ad8d6de99eea  examples/migrate-job-up.yaml
dde2b3f64c063d52a71d4004024c5d381947cb7330c312c12a7b7b9b36d8a8e3  templates/NOTES.txt
5eefe6b766a3039c78824fd7339775690697279a6be72910177bd193736ce149  templates/_helpers.tpl
d322cec26720a498f4f8398690e6ac046703a11bafed730aeb7e624717ba3e60  templates/configmap.yaml
dca6496b863be546cf77aa4e985eeaaf4db261fb2ed37f937f8caf0c1011a9a2  templates/deployment.yaml
f45a2b437e0812e64c3d75d604d64470d0e803e48a4d055c205f2be6c988eb96  templates/gateway-api-secret-reader.yaml
e1f39034c30baf8098a75e3ce134041651845a43f5499b6f9c0e2bdac3133d00  templates/hpa.yaml
a799236bbf82d319330a87215900d2fb89dde6c10f64e1f5d4358c9ec02f61ea  templates/metrics-prometheusrule.yaml
693c78bce246482310ee6fea434efd96a62bb25e29bbd7dfedf8def28e697591  templates/metrics-servicemonitor.yaml
f849e8a40ef37ced981291f7e55fe3297f2ebb76a97f37474a3c538b24f856bd  templates/networkpolicy.yaml
3c1e5836c33d5190ab72010218687d09e465996c3b574857b0106923c43d4b28  templates/observability-dashboards-configmap.yaml
6a0a91aaec8d2b2accd313f968e1f06bce1c9ac48e1f2f63b8704f23e7ad4ed7  templates/pdb.yaml
56c5a8dd734c9110039f5d471b813c0bbca384a164f6a0979be2ed152057ef8b  templates/service-admin.yaml
c1c3e749efce524632ea3beec98c041b33c1c05bcc393c0fda27ae951f4b5211  templates/service-cp-grpc.yaml
72289cb99d1af2eb7efa13bd09acf626ba6e67b5071202de469c5a6f3cdbf667  templates/service.yaml
0ec184031cabf8dd5c0279a7864e0b4852a17035711b3c590091049b38b5c7e1  templates/serviceaccount.yaml
1551d93949538b547aec8184fc4cee82ba8bebf6795d6b1e6184eb2a4d517e15  values.schema.json
b97d1e91409074a8a977a60de9462414633472e7a2297da5cd036dce4fa41cca  values.yaml
```
