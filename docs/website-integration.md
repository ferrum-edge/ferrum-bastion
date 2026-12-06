# Website integration proposal (ferrumedge.com)

This is a proposal for the `ferrum-edge/ferrumedge` repository. Bastion does not change that
repository; the change should be a separate, reviewed pull request there, opened **after** Bastion's
first tagged release, and its claims must match `docs/STATUS.md` at that release.

Verified against `ferrumedge@0bd34378` (2026-12-06).

## 1. Register Bastion as a Ferrum Family tool

`assets/js/components.js` drives the navigation, footer and tool-family grid from one `TOOLS` array
(name and role follow each product's README). Add one entry after `migration`:

```js
{ slug: 'bastion', name: 'Bastion', role: 'Deployment orchestrator', mark: 'assets/images/brand/bastion-mark.png', status: 'v0.1.0' },
```

and the route in the active-section map:

```js
'/bastion': 'tools',
```

`status` must be the released tag, never `main` or an unreleased version.

## 2. Add `bastion.html`

Every tool page shares one layout, enforced by `tests/tool-pages.test.js` (section order
`tool-hero`, `tool-facts`, "On this page", `tool-showcase`, `#features`, `#how-it-works`, `#stack`,
`#quick-start`, `#tool-family`, `#license`; `<h1>Ferrum Bastion</h1>`; no inline `<style>`; sized,
captioned images). Proposed content, all taken from this repository:

| Section | Content source |
|---|---|
| Hero | "Ferrum Bastion — Deploy anywhere. Orchestrate everything." Logo from `docs/ferrum_bastion.png`. |
| Facts | Targets and their qualification status from `catalog/providers.yaml` (show the status word, not just a checkmark); suite release `2026.12.0`; license PolyForm Noncommercial. |
| Showcase | A terminal capture of `ferrum-bastion plan` and the deployment summary from a recorded e2e run. |
| Features | One declarative `ferrum-stack.yaml`; suite releases and lockfile; native tools (Compose, Helm, Ansible, OpenTofu); fleet waves with approvals; brownfield adoption with ownership classes; no agent, no telemetry. |
| How it works | The pipeline diagram from `docs/architecture/overview.md` (validate → lock → render → plan → execute → verify). |
| Stack | Rust CLI (edition 2024); OpenTofu/Terraform; Helm; Ansible; Docker Compose. |
| Quick start | The local walkthrough (`docs/getting-started/local.md`), verbatim commands. |
| License | Same text as the other tool pages. |

Add `data-*-claim`-style markers only if the site later grows a Bastion claim checker like Anvil's.

## 3. Register the page and assets for publication

`scripts/stage_pages.py` publishes only listed files. Add `bastion.html`,
`assets/images/brand/bastion-logo.jpg` (from `docs/ferrum_bastion.png`) and
`assets/images/brand/bastion-mark.png` (the tower alone, square, transparent background), and add
Bastion to the `TOOLS` list in `tests/tool-pages.test.js`.

## 4. Cross-link from install pages

`install/docker.html`, `install/kubernetes.html` and `install/linux.html` describe manual
installation of Ferrum Edge. Each can gain one short "Deploying the whole suite?" callout linking to
`bastion.html`, without changing the manual instructions, which stay the reference for Edge alone.

## 5. Claims to avoid

- No compliance certifications (SOC 2, HIPAA, PCI DSS, FedRAMP).
- No "supports AWS/Azure/GCP" without the qualification status next to it.
- No performance or footprint figures that are not in `docs/benchmarks.md` with their environment.
