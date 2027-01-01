# Installing Ferrum Anvil for Bastion acceptance tests

Bastion uses the headless `anvil` CLI from the official release `anvil-v1.7.0` (commit
`d8137cf0b80e1b9a4a257de8ffb30185a74524ad`). This page installs the GitHub release assets, whose
checksums are in `catalog/products/anvil.yaml`. There is no container image. Anvil 1.0.0 is on no package
index; later releases are also on crates.io (`ferrum-anvil-cli`) and in the Homebrew tap
`ferrum-edge/tap`.

> **Anvil is never a server workload.** Neither the desktop app nor the CLI is deployed as a service,
> daemon, sidecar or Kubernetes workload by Bastion, and neither should be. The CLI is a short-lived
> process on a workstation or CI runner; the desktop app is an end-user application. Anvil's own release
> test REL-005 asserts that the desktop app and its load worker hold no socket to a non-loopback address
> (ferrum-anvil `docs/release.md:840`), and no telemetry code was found in the source.

## CLI archives (what Bastion pins)

Release URL: `https://github.com/ferrum-edge/ferrum-anvil/releases/download/anvil-v1.7.0/`

| Platform | Asset | SHA-256 |
|---|---|---|
| Linux x86_64 (glibc) | `anvil-cli-1.7.0-x86_64-unknown-linux-gnu.tar.gz` | `7bdee5c242d63043b13a98ef224180efd599445f00b5ac9ef954e7324adfccf7` |
| macOS arm64 | `anvil-cli-1.7.0-aarch64-apple-darwin.tar.gz` | `db64d25de310394a57da4edc5b858b36b8419eacf062117617feacd068146dd3` |
| macOS x86_64 | `anvil-cli-1.7.0-x86_64-apple-darwin.tar.gz` | `b231164184baf3b884c7d1f6ed7b7302d3db02ae7a9148b107381a1b82c63bf7` |
| Windows x86_64 | `anvil-cli-1.7.0-x86_64-pc-windows-msvc.zip` | `d5498b696287672727c8f22b7c6e5157ceead7f8b37cd01f3fc6b14769fd0da6` |

Not published: Linux arm64, Linux musl, Windows arm64, any container image. Each archive holds
`anvil-cli-1.7.0-<target>/anvil` (`anvil.exe` on Windows) plus `LICENSE`, `LICENSE-COMMERCIAL.md` and
`THIRD_PARTY_LICENSES.md`; the load worker is the same binary re-launched (`docs/release.md:122-126`).
Each archive has a CycloneDX SBOM asset `anvil-cli-1.7.0-<target>.cdx.json`.

**Integrity.** The release states that installers are not code-signed and that downloads are verified
with `SHA256SUMS`; Linux has no platform code signing at all (`docs/release.md:384-404`). `SHA256SUMS`
comes from the same release as the archive, so it detects corruption but is not an independent
signature: also compare the value with the table above (recorded in Bastion's catalog when the release
was audited). The macOS CLI binary carries only an ad-hoc signature (observed with `codesign -dv`:
`Signature=adhoc`), so it is not notarized.

### Linux x86_64

```bash
asset=anvil-cli-1.7.0-x86_64-unknown-linux-gnu.tar.gz
gh release download anvil-v1.7.0 -R ferrum-edge/ferrum-anvil -p "$asset" -p SHA256SUMS
#   (or: curl -fLO https://github.com/ferrum-edge/ferrum-anvil/releases/download/anvil-v1.7.0/{$asset,SHA256SUMS})
grep -F "  $asset" SHA256SUMS | sha256sum --strict -c -
echo "7bdee5c242d63043b13a98ef224180efd599445f00b5ac9ef954e7324adfccf7  $asset" | sha256sum --strict -c -
tar -xzf "$asset"
sudo install -m 0755 anvil-cli-1.7.0-x86_64-unknown-linux-gnu/anvil /usr/local/bin/anvil
anvil --version          # anvil 1.7.0
```

glibc baseline: the Linux release is built on Ubuntu 26.04, and upstream says installers "may require
its newer glibc"; Ubuntu 22.04 and 24.04 are no longer release targets (`docs/release.md:342-345`).
Use a workstation, CI runner or job container whose glibc is at least that of Ubuntu 26.04
(`ldd --version`). Bastion has not run the Linux build on older distributions.

### macOS (arm64 or x86_64)

```bash
asset=anvil-cli-1.7.0-aarch64-apple-darwin.tar.gz      # x86_64: anvil-cli-1.7.0-x86_64-apple-darwin.tar.gz
gh release download anvil-v1.7.0 -R ferrum-edge/ferrum-anvil -p "$asset" -p SHA256SUMS
grep -F "  $asset" SHA256SUMS | shasum -a 256 -c -
echo "db64d25de310394a57da4edc5b858b36b8419eacf062117617feacd068146dd3  $asset" | shasum -a 256 -c -
tar -xzf "$asset"
sudo install -m 0755 anvil-cli-1.7.0-aarch64-apple-darwin/anvil /usr/local/bin/anvil
anvil --version
```

`gh release download` and `curl` do not set the `com.apple.quarantine` attribute. A copy downloaded with
a browser is quarantined and, being ad-hoc signed only, may be blocked by Gatekeeper ("unsigned
installers … macOS Gatekeeper … will warn", release notes). Verify the checksum first; whether to allow
the binary is your organization's policy decision (for example, distribute the verified binary through
your MDM).

### Windows x86_64 (PowerShell)

```powershell
$asset = 'anvil-cli-1.7.0-x86_64-pc-windows-msvc.zip'
gh release download anvil-v1.7.0 -R ferrum-edge/ferrum-anvil -p $asset -p SHA256SUMS
$expected = ((Select-String -Path SHA256SUMS -SimpleMatch "  $asset").Line -split '\s+')[0]
$actual   = (Get-FileHash $asset -Algorithm SHA256).Hash.ToLower()
if ($actual -ne $expected -or $actual -ne 'd5498b696287672727c8f22b7c6e5157ceead7f8b37cd01f3fc6b14769fd0da6') { throw "checksum mismatch" }
Expand-Archive $asset -DestinationPath "$env:LOCALAPPDATA\Programs\ferrum-anvil-cli"
# add "$env:LOCALAPPDATA\Programs\ferrum-anvil-cli\anvil-cli-1.7.0-x86_64-pc-windows-msvc" to PATH
anvil --version
```

### After installing

- `anvil doctor` prints the data directory, the system trust store and profiles (no network access).
- Default data directories: macOS `~/Library/Application Support/Ferrum Anvil/`, Windows
  `%APPDATA%\Ferrum Anvil\`, Linux `$XDG_DATA_HOME/Ferrum Anvil/` (`docs/storage-and-recovery.md:5-11`).
  `integrations/anvil/run-acceptance.sh` never uses them: it creates a throwaway `ANVIL_DATA_DIR`.
- Proxies are workspace proxy profiles; `HTTP_PROXY`/`HTTPS_PROXY` are not read. Runners that need an
  egress proxy to reach the gateway are not supported by the bundled suites.
- In CI, point `ANVIL_BIN` at the extracted binary instead of installing system-wide; cache the archive
  by its SHA-256, never by a mutable name.

## Desktop app: enterprise distribution

The desktop app is optional for Bastion (it is where hand-built suites with assertions are authored).
Release `anvil-v1.7.0` ships, all listed in `SHA256SUMS`:

| Platform | Installer | Unattended install (upstream release tests) |
|---|---|---|
| Windows x86_64 | `Ferrum-Anvil_1.7.0_x64-setup.exe` (NSIS) | `Ferrum-Anvil_1.7.0_x64-setup.exe /S`: **per-user** install |
| Windows x86_64 | `Ferrum-Anvil_1.7.0_x64_en-US.msi` | `msiexec /i Ferrum-Anvil_1.7.0_x64_en-US.msi /qn`: **per-machine** install |
| macOS arm64 / x86_64 | `Ferrum-Anvil_1.7.0_aarch64.dmg` / `Ferrum-Anvil_1.7.0_x64.dmg` | `hdiutil attach`, then `ditto` the `.app` to `/Applications` |
| Linux x86_64 | `Ferrum-Anvil_1.7.0_amd64.deb`, `Ferrum-Anvil-1.7.0-1.x86_64.rpm`, `Ferrum-Anvil_1.7.0_amd64.AppImage` | `apt-get install ./…deb`, `dnf install ./…rpm` |

Sources: `docs/release.md:862-866` and `:928-938` (silent switches and install methods used by the
release smoke tests; NSIS install-mode templating `apps/desktop/src-tauri/windows/installer.nsi:105-128`).
Upstream publishes no MDM, Intune or Jamf guidance; build packages for those tools from the verified
installers above. Bundle identifier `com.ferrumedge.anvil`; macOS minimum 11.0 (`tauri.conf.json`).

**Updates.** The in-app update check is off by default (`check_for_updates: false`,
`crates/anvil-domain/src/settings.rs:471`). When a user enables it, the app fetches
`https://github.com/ferrum-edge/ferrum-anvil/releases/latest/download/latest.json` and accepts only
minisign-signed updates (`requireSignedVersion: true`, `apps/desktop/src-tauri/tauri.conf.json:63-66`;
release key `BFE08514FEC0E65A`). `.deb` and `.rpm` installs are never updated in-app
(`docs/release.md:750`). Upstream has no administrative policy key that forces the update check off; if
your organization manages versions centrally, leave the default and roll out new installers yourself.

Licensing: Anvil releases up to and including 1.7.0 are PolyForm Noncommercial 1.0.0; commercial use
needs a license from Ferrum Edge LLC (`LICENSE-COMMERCIAL.md` in their archives). Later releases are
Apache-2.0, and their archives have no `LICENSE-COMMERCIAL.md`.
