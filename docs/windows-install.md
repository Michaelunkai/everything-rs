# Windows installer and CI packaging

The existing `everything-rs.exe` remains the portable application. The installer packages that same Rust executable, preserving its GUI, CLI, indexing, cache, and search behavior.

## Installer behavior

`installer/windows.iss` builds an x64 Inno Setup installer. The directory wizard lets the user select the destination. The default is a per-user install, with no UAC prompt. The installer also offers an all-users mode, which requires administrator approval; the selected destination must be writable in the chosen mode. Inno Setup creates a standard uninstall entry, and the Windows smoke test checks that both the installed executable and entry are removed.

The package contains only `everything-rs.exe` from this repository. It does not include Everything binaries, proprietary code, assets, or branding. Inno Setup's compiler is installed only on the hosted build runner; no installer compiler or extra application runtime is bundled with the app.

## Windows workflow

`.github/workflows/windows.yml` runs on pushes, pull requests, and manual dispatch. It checks Rust formatting, runs `cargo test --locked --all-targets`, builds the portable release EXE, compiles the setup EXE, and performs a silent smoke test on a hosted Windows runner. The smoke test installs into an explicit temporary custom directory, checks the per-user uninstall registry entry, uninstalls, then verifies both are removed. Both EXEs are uploaded as a 14-day GitHub Actions artifact named `windows-packages-<version>`.

A pushed tag must match the Cargo package version as `v<version>`. For example, if `Cargo.toml` says `1.0.0`, the tag is `v1.0.0`. After the Windows job passes, the workflow creates a GitHub Release and attaches the portable EXE and setup EXE.

Verification status: this workflow and installer have not yet run in GitHub Actions. Do not describe the installer as tested or working until a successful Windows workflow run records the build, install, and uninstall checks.

## Local Windows commands

From the repository root, on Windows x64 with Rust and Inno Setup installed and `ISCC.exe` available on `PATH`:

```powershell
cargo fmt --all -- --check
cargo test --locked --all-targets
cargo build --locked --release
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\everything-rs.exe dist\everything-rs.exe
$version = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages | Where-Object { $_.name -eq 'everything-rs' } | Select-Object -First 1 -ExpandProperty version
ISCC.exe "/DAppVersion=$version" "/O$PWD\dist" installer\windows.iss
.\scripts\test-installer.ps1 -SetupPath "dist\everything-rs-setup-$version.exe"
```

The commands above describe the local route; they have not been executed on Michael's PC.
