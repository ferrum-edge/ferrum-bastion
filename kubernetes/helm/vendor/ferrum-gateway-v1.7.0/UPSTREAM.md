# ferrum-gateway (vendored upstream chart, DO NOT EDIT)

This directory is a byte-for-byte copy of `charts/ferrum-gateway` from the Ferrum Edge repository.
Local edits are forbidden (ADR-0007). Re-vendor with `scripts/vendor-upstream-charts.sh`
and verify with `scripts/verify-vendored-charts.sh`. Customize through values files only.

| Field | Value |
|---|---|
| Repository | https://github.com/ferrum-edge/ferrum-edge |
| Path | `charts/ferrum-gateway` |
| Tag | `v1.7.0` |
| Commit | `4b510626b22ca87b3625f7d3db5a550a617899a8` |
| Commit date | 2026-12-31T03:21:58-05:00 |
| Chart version / appVersion | `0.1.0` / `1.7.0` |
| Vendored on | 2026-12-31 |
| Files | 29 |

## File checksums (sha256)

Paths are relative to this directory. `UPSTREAM.md` itself is not listed.

```text
dbbc815902c1906e9b7fca5a6aa5447a11f91f89e56d204200d6f9a9207ee691  Chart.yaml
606e58b449fdd0ed0954bb09d2c839605495ee9d36bc185efff45b9fee7e9a4f  README.md
764a0c1d99f6db8f1608bb752cb0a4b4504f018468f2476f3d0822ad2215d87d  dashboards/gateway-overview.json
0e5b3806994c594bde25c7beae18d4b242367edad49bf363ebe6e97fd987a1b4  examples/audit-spool-values.yaml
aee223025adafd6aa90c0f1d41e5abc0bcec2a90cfb36f60f031a4f8a685417c  examples/cp-values.yaml
89fc9c27a4a4c32fce91d586a6c1fb8708ddcb19dc76579091c8af2ad818dc12  examples/database-values.yaml
f70418645eebcff01b54ff7f90c34bcbe760a9b8747cda76fae4038887097b55  examples/dp-values.yaml
8250237743b66aca14302bf332afaced85592f10b83962365ba40baef7272a7d  examples/file-values.yaml
31e4e4ea9508cce00892313aa6ac50da9cc1827987ff07d0e1279b38f0c2850a  examples/migrate-job-config.yaml
4bff98d5e296a6244e475c1a42c86bc9a4d3884e6092f8222480ab41343b92e6  examples/migrate-job-status.yaml
380c4c6580bf267ca5e2095812b72c06a6559c51517bbdec520dcd33217cc97b  examples/migrate-job-up-dry-run.yaml
8ae970ed69f6183ee93df7642587ab160646bddbf9132fa2bb7c86ca922d5e95  examples/migrate-job-up.yaml
01b5b3fa93e282d2f418282512ba895425d19270b3f5015a6d21e3806dddd22f  templates/NOTES.txt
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
0c3943a830b72b43ba4cc9f0919b87ab17efbf2a1e67ab9d3529e60d19eb6e63  values.yaml
```
