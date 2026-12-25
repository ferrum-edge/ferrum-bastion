# Website integration (ferrumedge.com)

Bastion has a product page on [ferrumedge.com/bastion](https://ferrumedge.com/bastion), added in
[ferrum-edge/ferrumedge#161](https://github.com/ferrum-edge/ferrumedge/pull/161) before Bastion's first tagged release.
The page lives in the `ferrum-edge/ferrumedge` repository; Bastion does not change that repository, so keep it in
step with this one through a reviewed pull request there.

## What the site shows

- `bastion.html`, a Ferrum Family tool page with the shared layout (`tests/tool-pages.test.js` in the site
  repository enforces the section order). Its claims follow [`STATUS.md`](STATUS.md),
  [`catalog/providers.yaml`](../catalog/providers.yaml) and this README at `main` commit
  `e9823e5734f3ae31af8e1512620bb803ba00bb81`: Bastion is built from source with no published release; Compose,
  Kubernetes and VM targets are `partial`; AWS, Azure and Google Cloud are `experimental`; no target is `qualified`;
  and suite `2026.12.0` pins the 1.0 product releases.
- A `TOOLS` entry in `assets/js/components.js` (Products menu, footer and family strip) with the status
  `Build from source`, a "Deploy" card in the why-ferrum suite grid, rows on the licensing and security pages, and a
  "Deploying the whole suite?" note on the install overview.
- Brand assets `assets/images/brand/bastion-logo.jpg` (from [`ferrum_bastion.png`](ferrum_bastion.png)) and
  `assets/images/brand/bastion-mark.png` (the keep, cropped square).

## When to update the site

- **First published release (1.4.0)**, only after the draft is published
  ([releasing](guides/releasing.md)): change the page's status fact, the "Build from source" hero chip and the
  status notice to the release tag and the [releases page](https://github.com/ferrum-edge/ferrum-bastion/releases), set
  the `TOOLS` status to the tag, update the why-ferrum suite card, the licensing row and the install-overview note, and
  replace the build-from-source quick start with the published install path: the block of
  [guides/installation.md](guides/installation.md) that downloads, verifies and installs, then the Compose quick start
  from the extracted bundles directory. State the supported platforms from the same guide, and link the
  [support policy](support-policy.md). The three cloud providers stay labelled `experimental`.
- **Later releases**: update the version wherever the page names it.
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
