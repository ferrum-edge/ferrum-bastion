# Licensing

## Ferrum Bastion

Ferrum Bastion is source-available under the [PolyForm Noncommercial License 1.0.0](../LICENSE), the
same terms as every other Ferrum Edge LLC repository except Ferrum Alloy and Ferrum Anvil. Commercial
use requires a separate license from Ferrum Edge LLC ([LICENSE-COMMERCIAL.md](../LICENSE-COMMERCIAL.md), contact@ferrumedge.com).

Required Notice: Copyright Ferrum Edge LLC (https://github.com/ferrum-edge)

## Evaluation versus commercial deployment

| Use | What you need |
|---|---|
| Personal, research, education, nonprofit evaluation | Nothing beyond the license terms of each product and of Bastion. |
| Use in a for-profit company's infrastructure, a paid product, or a hosted service | A commercial license from Ferrum Edge LLC covering the PolyForm-licensed Ferrum products you use **and** Bastion. |

Ferrum Alloy and Ferrum Anvil are Apache-2.0 on `main` and in every release after 1.7.0, so those need
no commercial license. Releases up to and including 1.7.0, which are the ones the suites pin, are
PolyForm Noncommercial: using them commercially, for example running Anvil in your CI, needs one.

No Ferrum product implements license keys or activation (verified in each product's source,
2026-12-06), so Bastion has no license-key configuration and never collects, transmits or exposes a
license key. If a product adds an official licensing mechanism, Bastion will support it only through
that product's documented interface.

## Orchestrated third-party tools

Bastion invokes these tools as separate programs; it does not bundle, link or redistribute them.

| Tool | License | Notes |
|---|---|---|
| OpenTofu | MPL-2.0 | Default infrastructure engine. |
| Terraform | BUSL-1.1 | Supported when your organization already uses it under its own terms. |
| Helm, kubectl, Docker | Apache-2.0 | |
| Ansible (ansible-core) | GPL-3.0-or-later | Run as an external program; Bastion roles are data consumed by Ansible. |
| Terraform providers (aws, azurerm, google, cloudinit, random) | MPL-2.0 | Downloaded by `tofu init` from their registries. |
| oauth2-proxy (image) | MIT | Referenced by digest. |
| nginx (image) | BSD-2-Clause | Referenced by digest. |
| PostgreSQL (image) | PostgreSQL License | Evaluation only. |

Rust crate licenses used by the CLI are enforced by `cargo deny` (`deny.toml`).

## Open questions for Ferrum Edge LLC

1. Should deployment tooling carry a more permissive license (for example Apache-2.0) so that customers
   can freely modify and retain generated infrastructure code? Bastion currently follows the
   organization convention and does not change legal terms on its own (ADR-0010).
2. Do rendered artifacts (generated Helm values, tfvars, inventories) need an explicit license grant
   distinct from the templates they are derived from?
