# Contributing to Ferrum Bastion

Thank you for helping. Read [CLAUDE.md](CLAUDE.md) (the contributor and agent guide) first; it holds the
non-negotiable boundaries and engineering rules.

## Ground rules

- Every product fact in `catalog/` must cite its upstream source and be re-verified when changed
  (`scripts/verify-catalog.py`, `make catalog`). Never invent environment variables, endpoints, versions or image names.
- Native bundles must stay usable without the CLI. Change `docs/architecture/render-contract.md` in the
  same pull request as any interface change.
- No success-shaped stubs. Unfinished functionality is absent or reports itself as unavailable, and
  `docs/STATUS.md` says so.
- Update `CHANGELOG.md` `[Unreleased]` and the relevant docs in the same pull request.

## Pull requests

Each pull request needs a summary, the list of changes, and a test plan with the commands you ran and
their results. Keep pull requests focused. Commit messages use concise imperative mood.

## Local checks

```bash
make check
```

It runs the checks of CI that need no containers, the Terraform tests included. Tools that are not
installed are skipped and listed at the end; `STRICT=1 make check` makes a missing one an error. Not part
of it: the end-to-end and Ansible suites, and `zizmor`, which CI runs over the workflows.

`make help` lists the individual targets (CLI tests, linters, compose and kind end-to-end tests,
Terraform tests). End-to-end tests start real containers and clusters; they clean up after themselves.

## Adding a deployment provider

See [docs/guides/adding-a-provider.md](docs/guides/adding-a-provider.md).

## Adding a Ferrum product

See [docs/guides/adding-a-product.md](docs/guides/adding-a-product.md).

## License

By contributing you agree that your contributions are licensed under the repository's
[license](LICENSE) terms.
