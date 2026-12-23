# Packaging & Release with Hydraulic Conveyor

Alchitry Labs V2.1 packages both the GPUI desktop app (`alchitry-labs`) and the CLI (`alchitry`) using [Hydraulic Conveyor](https://conveyor.hydraulic.dev/), mirroring the `stable` and `beta` distribution channels from the `master` branch.

Unlike the Kotlin/JVM build on `master`, the Rust rewrite compiles native binaries per OS/architecture, so release builds compile on native GitHub Actions runners (`linux-x64`, `linux-arm64`, `darwin-arm64`, `windows-x64`) and then hand off the staged binaries to Conveyor on a single Linux runner to package, sign, notarize, and publish.

## Configuration Files

- `conveyor.conf` — Shared base config (metadata, `.alp` file associations, native binary staging inputs, MSVC runtime DLLs for Windows, Linux udev rules + `alchitry` CLI symlink + `libvulkan1` Debian dependency, macOS `Info.plist`). Version is read automatically from `[workspace.package].version` in `Cargo.toml` via `packaging/print-version.py`.
- `stable.conf` — Stable channel (`Alchitry Labs`, `com.alchitry.labs2`, `github.com/alchitry/Alchitry-Labs-V2`, `icons/icon.svg`, optional `conveyor-local.conf`).
- `beta.conf` — Beta channel (`Alchitry Labs Beta`, `com.alchitry.labs2.beta`, `github.com/alchitry/Alchitry-Labs-V2-Beta`, `icons/preview_icon.svg`, optional `conveyor-local-beta.conf`).
- `install/99-alchitry.rules` — Linux udev rules installed to `/etc/udev/rules.d/99-alchitry.rules`.

## GitHub Actions Release Workflow

Run **Actions -> Release** (`.github/workflows/release.yml`) with:

- `channel`: `beta` or `stable`
- `action`:
  - `site`: Build all 4 platforms, run `conveyor make site`, and upload `output/` as a workflow artifact (dry run).
  - `copied-site`: Build all 4 platforms and run `conveyor make copied-site` (creates GitHub Release and updates `gh-pages`).
  - `publish`: Runs `copied-site`, `ms-store-release` (if MS Store config is present), and `update-aur` (if `AUR_SSH_PRIVATE_KEY` is set).
- `version`: Optional override (defaults to `Cargo.toml`).

### GitHub Secrets (Repository or `stable` / `beta` Environments)

| Secret | Required | Purpose |
|---|---|---|
| `CONVEYOR_SIGNING_KEY` | Yes | Conveyor root signing key from `defaults.conf` (`app.signing-key`, e.g. `<24 words>/YYYY-MM-DDTHH:MM:SSZ` or encrypted key blob). |
| `CONVEYOR_PASSPHRASE` | Optional | Passphrase for decrypting an encrypted root signing key or `.p12`/`.pfx` key (passed via `--passphrase=env:CONVEYOR_PASSPHRASE`). |
| `CONVEYOR_GITHUB_TOKEN` | Required for `beta` (optional for `stable`) | GitHub PAT with `repo` scope to publish releases and `gh-pages` (falls back to `GITHUB_TOKEN` for `stable`). |
| `CONVEYOR_LOCAL_CONF` | Optional | Raw contents of your existing `conveyor-local.conf` (in `stable` env) or `conveyor-local-beta.conf` (in `beta` env), including `app.windows.store` and any custom signing settings. |
| `MAC_CERTIFICATE`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_SPECIFIC_PASSWORD` | Optional | Apple Developer ID certificate and notarization credentials (alternative to setting them in `CONVEYOR_LOCAL_CONF`). |
| `WINDOWS_CERTIFICATE` | Optional | Windows code-signing certificate (alternative to `CONVEYOR_LOCAL_CONF`). |
| `MS_STORE_IDENTITY_NAME`, `MS_STORE_PUBLISHER`, `MS_STORE_PUBLISHER_DISPLAY_NAME`, `MS_STORE_STORE_ID`, `MS_STORE_CLIENT_ID`, `MS_STORE_CLIENT_SECRET`, `MS_STORE_TENANT_ID` | Optional | Microsoft Store publishing credentials (alternative to `CONVEYOR_LOCAL_CONF`). |
| `AUR_SSH_PRIVATE_KEY` | Optional | SSH key for pushing `alchitry-labs-bin` / `alchitry-labs-beta-bin` to AUR when `action=publish`. |
| `ALCHITRY_APTABASE_KEY` | Optional | Aptabase app key (`A-US-...`, `A-EU-...`, etc.) embedded at compile time for opt-in usage analytics. |
| `ALCHITRY_APTABASE_HOST` | Optional | Custom Aptabase host URL override (only needed for self-hosted Aptabase instances). |
| `ALCHITRY_SENTRY_DSN` | Optional | Sentry DSN embedded at compile time for opt-in crash and error reporting. |

## Local Commands (`cargo xtask`)

Local packaging mirrors the Gradle tasks from `master`:

```bash
# 1. Build and stage host release binaries into dist/stage/<host-platform>/
cargo xtask stage

# 2. Run Conveyor for the host machine (or all machines once all 4 are staged in dist/stage/)
cargo xtask conveyor app -- -Kapp.machines=linux.amd64.glibc
cargo xtask conveyor site
cargo xtask conveyor copied-site --beta
cargo xtask conveyor ms-store-release
cargo xtask conveyor debian-package

# 3. Update local AUR checkout (~/AUR/alchitry-labs-bin or ~/AUR/alchitry-labs-beta-bin)
cargo xtask update-aur
cargo xtask update-aur --beta

# 4. Full publish sequence (copied-site -> ms-store-release -> update-aur)
cargo xtask publish
cargo xtask publish --beta
```

Local secrets follow the same gitignored files as `master`:
- `secrets.properties`: `conveyorRootKey=YOUR_ROOT_KEY` (or set `CONVEYOR_SIGNING_KEY` env var), plus optional telemetry fallbacks (`ALCHITRY_APTABASE_KEY`, `ALCHITRY_APTABASE_HOST`, `ALCHITRY_SENTRY_DSN`, `ALCHITRY_RELEASE_CHANNEL`) read by `crates/alchitry_analytics/build.rs` when the corresponding env vars are unset
- `conveyor-local.conf` / `conveyor-local-beta.conf`: `app.site.github.oauth-token`, `app.windows.store`, etc.
