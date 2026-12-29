# Website integration (ferrumedge.com)

Bastion has a product page on [ferrumedge.com/bastion](https://ferrumedge.com/bastion). It describes 1.5.0
since [ferrum-edge/ferrumedge#229](https://github.com/ferrum-edge/ferrumedge/pull/229).
The page lives in the `ferrum-edge/ferrumedge` repository; Bastion does not change that repository, so keep it in
step with this one through a reviewed pull request there.

## What the site shows

- `bastion.html`, a Ferrum Family tool page with the shared layout (`tests/tool-pages.test.js` in the site
  repository enforces the section order). Its claims follow [`STATUS.md`](STATUS.md),
  [`catalog/providers.yaml`](../catalog/providers.yaml) and the README at tag `v1.5.0`: Compose, Kubernetes and VM
  targets are `partial`; AWS, Azure and Google Cloud are `experimental`; no target is `qualified`; Bastion offers
  only the suite upgrades that the project has rehearsed; and suite `2026.12.2` pins the 1.5.0 product releases.
- The page's install block, which is the one between the `release notes` markers of
  [guides/installation.md](guides/installation.md) at that tag, followed by the Compose quick start from the extracted
  bundles directory.
- A `TOOLS` entry in `assets/js/components.js` (Products menu, footer and family strip) with the release tag as its
  status, a row on the download page, a "Deploy" card in the why-ferrum suite grid, rows on the licensing and security
  pages, and a "Deploying the whole suite?" note on the install overview. Bastion is not a row of the compatibility
  matrix, because it pins its own set of products.
- Brand assets `assets/images/brand/bastion-logo.jpg` (from [`ferrum_bastion.png`](ferrum_bastion.png)) and
  `assets/images/brand/bastion-mark.png` (the keep, cropped square).

## When to update the site

- **A new release**, only after its draft is published ([releasing](guides/releasing.md)): update the version, the
  commit and the date wherever the page names them, the links to files at the release tag, the `TOOLS` status, the
  download and licensing rows, and the install block if [guides/installation.md](guides/installation.md) changed. The
  three cloud providers stay labelled `experimental`.
- **A target changes status, or new deployment evidence is recorded**: update the targets table, the "Targets" and
  "Clouds" facts, the status notice (which says no target is qualified and no cloud provider has been applied for
  real), the "Built With" entries that name targets (the OpenTofu / Terraform entry labels all three cloud providers
  experimental together), plus the why-ferrum suite card. The page shows the status word next to every target and
  cloud; when targets or providers that share a label reach different statuses, give each its own label.
- **A new suite release becomes current**: update the "Suite" hero chip, the "Deploys" fact and the status notice,
  which name the suite and the product versions it pins.

## Claims to avoid

- No compliance certifications (SOC 2, HIPAA, PCI DSS, FedRAMP).
- No "supports AWS/Azure/GCP" without the qualification status next to it.
- No performance or footprint figures that are not in [`benchmarks.md`](benchmarks.md) with their environment.
