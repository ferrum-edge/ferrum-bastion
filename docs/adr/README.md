# Architecture decision records

- [ADR-0001](0001-compose-official-artifacts.md): Compose official artifacts; render native parameters; no runtime agent
- [ADR-0002](0002-rust-cli.md): Implement the orchestrator as a Rust CLI
- [ADR-0003](0003-stack-specification.md): Versioned declarative stack specification
- [ADR-0004](0004-suite-releases-and-lockfile.md): Suite releases, compatibility enforcement and lockfiles
- [ADR-0005](0005-ownership-and-gitforgeops-boundary.md): Infrastructure ownership model and the GitForgeOps boundary
- [ADR-0006](0006-secrets.md): Secrets are references; values never enter rendered artifacts
- [ADR-0007](0007-vendored-charts-and-bridge-artifacts.md): Vendor upstream charts; ship bridge charts and a Nexus image build
- [ADR-0008](0008-terraform-blueprints.md): Provider-native Terraform/OpenTofu modules and blueprints
- [ADR-0009](0009-qualification-status.md): Honest qualification status for providers and profiles
- [ADR-0010](0010-licensing.md): License Bastion like the rest of the Ferrum suite (pending legal confirmation)
- [ADR-0011](0011-lifecycle-through-the-stack-file.md): Lifecycle changes go through the stack file, not dedicated commands
- [ADR-0012](0012-suite-release-automation.md): Several suite releases in one catalog, and a tool that adopts new upstream releases
- [ADR-0013](0013-public-compatibility-contract.md): The public compatibility contract from the first release
