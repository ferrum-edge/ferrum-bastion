# ferrum-gateway (vendored upstream chart, DO NOT EDIT)

This directory is a byte-for-byte copy of `charts/ferrum-gateway` from the Ferrum Edge repository.
Local edits are forbidden (ADR-0007). Re-vendor with `scripts/vendor-upstream-charts.sh`
and verify with `scripts/verify-vendored-charts.sh`. Customize through values files only.

| Field | Value |
|---|---|
| Repository | https://github.com/ferrum-edge/ferrum-edge |
| Path | `charts/ferrum-gateway` |
| Tag | `v1.0.1` |
| Commit | `a2974b9f1594de32fec3722612f899946486a8ab` |
| Commit date | 2026-12-04T13:34:47-05:00 |
| Chart version / appVersion | `0.1.0` / `1.0.1` |
| Vendored on | 2026-12-06 |
| Files | 28 |

## File checksums (sha256)

Paths are relative to this directory. `UPSTREAM.md` itself is not listed.

```text
85ce2b3a3eaebf42a100d9d2ffa6b94d170d08aa7d1cdddfb1b38cc105a80a9e  Chart.yaml
5040ee0c9718dc41217480e559a4476b50d543e9f533bbbd4a42e4716045f250  README.md
24a990189421a2538c84c772326fbbf47606a26c0bdfc712285028fa79453d08  dashboards/gateway-overview.json
96ad9d51cc0210d4752929c2c1dac46859628043a7fa1b4a6e63fcd017f4af2d  examples/audit-spool-values.yaml
0ecf1ece19ef04d4dad91f2760fdf0fd5f29b39cbedbf1cda5379eb0785141bb  examples/cp-values.yaml
89fc9c27a4a4c32fce91d586a6c1fb8708ddcb19dc76579091c8af2ad818dc12  examples/database-values.yaml
39cb591a906c241356d39a7ca66eaee89b3db24b01f95467f4306b35b3b1392b  examples/dp-values.yaml
8250237743b66aca14302bf332afaced85592f10b83962365ba40baef7272a7d  examples/file-values.yaml
ebfb6bb8a585512f0a3372487a057e1c907545012d4556711498310a4fe8f648  examples/migrate-job-config.yaml
5f43728b0c3ab6b88c53fb06d1e150655103a86c5c294b258c84dafaec290975  examples/migrate-job-status.yaml
e798e1f38b9348c268d0db230d5b03ae350f09360d1cc2634774f681e6976d45  examples/migrate-job-up-dry-run.yaml
02b565499aab19f418822a16dcad4d5e6c25b628e9fdade21a147a35a3a8af10  examples/migrate-job-up.yaml
3bdcc5a9edd9ecaa88657856d9339f2b214ce6aab026553f8875fa033395c922  templates/NOTES.txt
a7c414ad4e96bce25a73c46aebd7ccb1154db628acc7699068c43c212b9b0475  templates/_helpers.tpl
d322cec26720a498f4f8398690e6ac046703a11bafed730aeb7e624717ba3e60  templates/configmap.yaml
de8a68d0976b70f6474b52f57acfb8a9f66ec68347b4d84b7cd4c20f9e9a3e79  templates/deployment.yaml
e1f39034c30baf8098a75e3ce134041651845a43f5499b6f9c0e2bdac3133d00  templates/hpa.yaml
eb5a3dcb608a8ecb3944b203ed89a0998500785b47e5384af5f89647cb9fe39c  templates/metrics-prometheusrule.yaml
693c78bce246482310ee6fea434efd96a62bb25e29bbd7dfedf8def28e697591  templates/metrics-servicemonitor.yaml
973658bd474959a0ba109a158f04fa923f7c37e71c54825af84c05f45fd47821  templates/networkpolicy.yaml
3c1e5836c33d5190ab72010218687d09e465996c3b574857b0106923c43d4b28  templates/observability-dashboards-configmap.yaml
6a0a91aaec8d2b2accd313f968e1f06bce1c9ac48e1f2f63b8704f23e7ad4ed7  templates/pdb.yaml
fcdc67c540e332bc393eaa8df53072e24977d30d626404967a4648c92cc2154a  templates/service-admin.yaml
c1c3e749efce524632ea3beec98c041b33c1c05bcc393c0fda27ae951f4b5211  templates/service-cp-grpc.yaml
f56bacfb77b7d8798899a988fdbc79d5f3e4d91868e7b84d6b4163eaeaaf8eea  templates/service.yaml
0ec184031cabf8dd5c0279a7864e0b4852a17035711b3c590091049b38b5c7e1  templates/serviceaccount.yaml
760e8abf275fcc5eb04fb622fbdcb6281344c76d3aab620397df4d4ca80eeb94  values.schema.json
ac23749c6e10715aec90dcb6067096f467ae773592acec54dd9145933232cbe6  values.yaml
```
