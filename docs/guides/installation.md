# Installing the CLI from a release

A release has two parts: the `ferrum-bastion` program for your platform, and one *bundles* archive
with the example stacks, the native bundles (Compose, Helm, Ansible, OpenTofu/Terraform), the catalog
and this documentation. You need no Git checkout and no Rust toolchain.

A version exists only when it is listed on the
[releases page](https://github.com/ferrum-edge/ferrum-bastion/releases). The first public release is
1.4.0. Until it is listed there, and for anything newer than the latest release,
[build from source](#build-from-source).

## Supported platforms

| Asset | Minimum system | How the minimum is checked for every release |
|---|---|---|
| `ferrum-bastion-linux-x86_64` | glibc 2.28 (for example RHEL and AlmaLinux 8, Debian 10, Ubuntu 20.04) | linked against glibc 2.28, its symbol versions inspected, and run on AlmaLinux 8 |
| `ferrum-bastion-linux-aarch64` | glibc 2.28, 64-bit Arm | the same, on an Arm machine |
| `ferrum-bastion-macos-aarch64` | macOS 15, Apple silicon | run on macOS 15 |
| `ferrum-bastion-macos-x86_64` | macOS 15, Intel | run on macOS 15 on an Intel machine |

- Linux needs only the C library and `libgcc_s`, which these distributions install by default.
  Distributions built on musl (Alpine) are not supported.
- The macOS programs are compiled for macOS 11 and may start on 11 to 14, but nothing tests that.
- There is no Windows build. WSL 2 is Linux; it has not been tested.
- The tools the CLI runs (Docker, Helm, kubectl, Ansible, OpenTofu) are separate:
  see [what each target needs](../../README.md#installation).

## Download, verify and install

You need `curl`, `tar`, [`cosign`](https://docs.sigstore.dev/cosign/system_config/installation/) 3 or
later and the [GitHub CLI](https://cli.github.com/), signed in with `gh auth login`. Work in an empty
directory.

<!-- BEGIN release notes -->
Set the version, and paste the whole block into a terminal (Bash or zsh). It downloads the program for
your platform, the bundles and the signed list of checksums, verifies them, and installs the program
for your user. Any failure stops it before anything is extracted or run, and leaves your shell open:

```bash
VERSION=1.4.0
(
  set -eu
  case "$(uname -s)-$(uname -m)" in
    (Linux-x86_64) PLATFORM=linux-x86_64 ;;
    (Linux-aarch64) PLATFORM=linux-aarch64 ;;
    (Darwin-arm64) PLATFORM=macos-aarch64 ;;
    (Darwin-x86_64) PLATFORM=macos-x86_64 ;;
    (*) echo "there is no release for this platform" >&2; exit 1 ;;
  esac
  REPO=ferrum-edge/ferrum-bastion
  CLI="ferrum-bastion-$PLATFORM-$VERSION"
  BUNDLES="ferrum-bastion-bundles-$VERSION"

  for f in "$CLI.tar.gz" "$BUNDLES.tar.gz" SHA256SUMS SHA256SUMS.sigstore.json; do
    rm -f "$f"
    curl -fsSLO --proto "=https" "https://github.com/$REPO/releases/download/v$VERSION/$f"
  done

  cosign verify-blob --bundle SHA256SUMS.sigstore.json \
    --certificate-identity "https://github.com/$REPO/.github/workflows/release.yml@refs/tags/v$VERSION" \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com SHA256SUMS
  for f in "$CLI.tar.gz" "$BUNDLES.tar.gz"; do
    awk -v f="$f" '$2 == f { print; n++ } END { exit n != 1 }' SHA256SUMS > "$f.sha256"
    if command -v sha256sum >/dev/null; then sha256sum -c "$f.sha256"; else shasum -a 256 -c "$f.sha256"; fi
    gh attestation verify "$f" --repo "$REPO" \
      --signer-workflow "$REPO/.github/workflows/release.yml" --source-ref "refs/tags/v$VERSION"
  done

  tar -xzf "$CLI.tar.gz"
  tar -xzf "$BUNDLES.tar.gz"
  mkdir -p "$HOME/.local/bin"
  install -m 0755 "$CLI/ferrum-bastion" "$HOME/.local/bin/ferrum-bastion"
  "$HOME/.local/bin/ferrum-bastion" --version
  echo "ferrum-bastion $VERSION is verified and installed"
)
```

Continue only if the last line says `verified and installed`. Then enter the extracted bundles, where
the quick starts begin:

```bash
export PATH="$HOME/.local/bin:$PATH"
cd "ferrum-bastion-bundles-$VERSION"
```

What the block proves: this repository's release workflow signed `SHA256SUMS` for exactly this tag, that
list has exactly one checksum for each downloaded archive and it matches, and the same workflow built
each archive.
<!-- END release notes -->

- If the shell does not find `ferrum-bastion` in a new terminal, add `$HOME/.local/bin` to `PATH` in
  your shell's profile. For all users, install to `/usr/local/bin` with `sudo` instead.
- The macOS programs are not notarized by Apple. macOS blocks such a program only when a browser
  downloaded it; `curl` does not mark the file. If you used a browser, verify the file first and then
  run `xattr -d com.apple.quarantine "$HOME/.local/bin/ferrum-bastion"`.
- Without the GitHub CLI you can delete the `gh attestation verify` command. The signature and the
  checksums still authenticate the files; you lose the separate proof of how each one was built.
- Every release also has a CycloneDX SBOM per program (`ferrum-bastion-<platform>-<version>.cdx.json`), listed in `SHA256SUMS`.
- In CI, [`pipelines/scripts/install-ferrum-bastion.sh`](../../pipelines/scripts/install-ferrum-bastion.sh)
  installs one asset with a checksum you pinned after verifying it as above.

Next:

- [Docker Compose](getting-started-compose.md): Edge and Foundry on one workstation.
- [Kubernetes](getting-started-kubernetes.md): Edge and Foundry in a cluster you already run.

## Update and uninstall

Installing another version over the old one replaces the program. The CLI embeds its catalog and
bundles, so after an update `ferrum-bastion lock --check` can report a stale lock (exit 3): run
`ferrum-bastion lock` and review the change. The [support policy](../support-policy.md) says what stays
compatible. To uninstall, delete the program; deployments keep running, and each stack directory keeps
its `.bastion/` state.

## Build from source

You need Git and a stable Rust toolchain (1.89 or later):

```bash
git clone https://github.com/ferrum-edge/ferrum-bastion.git
cd ferrum-bastion
cargo build --release --locked          # writes target/release/ferrum-bastion
export PATH="$PWD/target/release:$PATH"
```

The build embeds `catalog/`, `profiles/`, `schemas/` and the native bundles into the program, so
rebuild after you pull changes to any of them. The checkout takes the place of the bundles archive: run
the quick starts from its root.
