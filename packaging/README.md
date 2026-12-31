# Packaging & Release with Hydraulic Conveyor

Alchitry Labs V2.1 packages both the GPUI desktop app (`alchitry-labs`) and the CLI (`alchitry`) using [Hydraulic Conveyor](https://conveyor.hydraulic.dev/), mirroring the `stable` and `beta` distribution channels from the `kotlin-v2.0.x` branch plus a dedicated `nightly` channel for GitHub Releases / GitHub Pages testing.

Unlike the Kotlin/JVM build on `kotlin-v2.0.x`, the Rust rewrite compiles native binaries per OS/architecture, so release builds compile on native GitHub Actions runners (`linux-x64`, `linux-arm64`, `darwin-arm64`, `windows-x64`) and then hand off the staged binaries to Conveyor on a single Linux runner to package, sign, notarize, and publish.

## Configuration Files

- `conveyor.conf` — Shared base config (metadata, `.alp` file associations, native binary staging inputs, MSVC runtime DLLs for Windows, Linux udev rules + `alchitry` CLI symlink + `libvulkan1` Debian dependency, macOS `Info.plist`). Version is read automatically from `[workspace.package].version` in `Cargo.toml` via `packaging/print-version.py`.
- `stable.conf` — Stable channel (`Alchitry Labs`, `com.alchitry.labs2`, `github.com/alchitry/Alchitry-Labs-V2`, `icons/icon.svg`, optional `conveyor-local.conf`).
- `beta.conf` — Beta channel (`Alchitry Labs Beta`, `com.alchitry.labs2.beta`, `github.com/alchitry/Alchitry-Labs-V2-Beta`, `icons/preview_icon.svg`, optional `conveyor-local-beta.conf`).
- `nightly.conf` — Nightly channel (`Alchitry Labs Nightly`, `com.alchitry.labs2.nightly`, `github.com/alchitry/Alchitry-Labs-V2-Nightly`, `icons/preview_icon.svg`, optional `conveyor-local-nightly.conf`). Publishes to GitHub Releases + `gh-pages` (and AUR `alchitry-labs-nightly-bin` when `AUR_SSH_PRIVATE_KEY` is configured), never Microsoft Store.
- `packaging/nightly-version.py` — Computes and validates monotonically increasing 4-part MSIX-compatible nightly versions (`<Cargo.toml version>.<rev>`, each component `<= 65535`).
- `packaging/extract-vscode-binaries.py` — Extracts the Conveyor-signed Windows `alchitry.exe` (+ MSVC runtime DLLs) and macOS `alchitry` binaries alongside the staged Linux `alchitry` binaries for platform-specific VS Code `.vsix` packaging.
- `packaging/package-vscode.py` — Packages and verifies platform-specific (`linux-x64`, `linux-arm64`, `darwin-arm64`, `win32-x64`) and universal fallback `.vsix` archives for `editors/vscode`.
- `install/99-alchitry.rules` — Linux udev rules installed to `/etc/udev/rules.d/99-alchitry.rules`.

## GitHub Actions Release Workflow

Run **Actions -> Release** (`.github/workflows/release.yml`) with:

- `channel`: `nightly`, `beta`, or `stable`
- `action`:
  - `site`: Build all 4 platforms, run `conveyor make site`, package the 4 platform-specific + universal VS Code `.vsix` archives using the Conveyor-signed `alchitry` binaries, and upload both `output/` and `dist/vscode/*.vsix` as workflow artifacts (dry run).
  - `copied-site`: Build all 4 platforms, run `conveyor make copied-site` (creates GitHub Release and updates `gh-pages`), and attach all 5 VS Code `.vsix` files to that GitHub Release. For `nightly`, also runs `update-aur` for `alchitry-labs-nightly-bin` if `AUR_SSH_PRIVATE_KEY` is set.
  - `publish`: Runs `copied-site`, `ms-store-release` (if MS Store config is present), `update-aur` (if `AUR_SSH_PRIVATE_KEY` is set), and `publish-vscode` to push the `.vsix` packages to Visual Studio Marketplace and Open VSX (`stable` as a normal Release, `beta` as `--pre-release`). Disallowed for `nightly` (which never publishes to Microsoft Store or VS Code registries).
- `version`: Optional override (defaults to `Cargo.toml`; also embedded via `ALCHITRY_APP_VERSION` into the app UI and telemetry). For `stable` and `beta`, this must be strict 3-part SemVer (`MAJOR.MINOR.PATCH`) and must not reuse an already-published Marketplace/Open VSX version across channels (e.g. `2.1.0`–`2.1.3` on `beta`, `2.1.4` on `stable`, `2.1.5` on `beta`). For `nightly`, 4-part versions like `2.1.0.6` are mapped to `2.1.0-nightly.6` inside the GitHub-Release-only `.vsix` packages.
- `build_date`: Optional build date (`YYYY-MM-DD`, embedded via `ALCHITRY_BUILD_DATE` for nightly toolbar/badge display; set to the `America/Denver` date by `nightly.yml`, or auto-populated with today's UTC date for local `ALCHITRY_RELEASE_CHANNEL=nightly` builds).

## VS Code Extension Registry Setup

The `publish-vscode` job uses **Trusted Publishing (GitHub Actions OIDC)** with no `environment:` so a single registration covers both `stable` and `beta` publishes. Both registries are opt-in via repository-level variables/secrets so desktop releases succeed even before registry accounts are configured.

### 1. Visual Studio Marketplace (VS Code)

1. Sign in at `https://marketplace.visualstudio.com/manage` with a Microsoft account and click **Create publisher**:
   - **ID:** `alchitry` (must match `"publisher"` in `editors/vscode/package.json`)
   - **Name:** `Alchitry`
   - *(Optional)* Under **Details -> Verified domain**, verify `alchitry.com` via DNS TXT record to earn the verified publisher badge.
2. Open the `alchitry` publisher -> **Trusted Publishing** -> **Create**:
   - **Repository owner:** `alchitry`
   - **Repository:** `Alchitry-Labs-V2`
   - **Workflow:** `release.yml`
   - **Environment:** *(leave empty)*
3. In GitHub (**Settings -> Secrets and variables -> Actions -> Variables -> Repository variables**), add `VSCODE_MARKETPLACE_PUBLISH` = `true`.
4. Run **Actions -> Release** with `channel: beta` (or `stable`) and `action: publish`. `@vscode/vsce` creates the `alchitry.alchitry-hdl` listing automatically on the first publish over OIDC (no PAT needed).

### 2. Open VSX Registry (Cursor, Windsurf, VSCodium, etc.)

Open VSX requires the extension to have at least one published version before a Trusted Publisher can be attached, so the very first publish uses a temporary `OVSX_PAT`:

1. Sign in at `https://open-vsx.org/` with GitHub, open **Settings -> Profile**, link an Eclipse Foundation account (same GitHub username), and sign the **Eclipse Publisher Agreement**.
2. Claim/create the `alchitry` namespace (run `npx ovsx create-namespace alchitry -p <token>` once using a temporary token from **Settings -> Access Tokens**, or claim ownership via Eclipse's namespace request workflow).
3. Add that temporary token as a **Repository secret** named `OVSX_PAT` in GitHub (**Settings -> Secrets and variables -> Actions -> Secrets**), then run your first `action: publish` release (`beta` or `stable`).
4. Once `alchitry.alchitry-hdl` appears on `open-vsx.org`, go to **Settings -> Trusted Publishers** on Open VSX and register a GitHub Actions publisher for `alchitry.alchitry-hdl`:
   - **Organization / User:** `alchitry`
   - **Repository:** `Alchitry-Labs-V2`
   - **Workflow filename:** `release.yml`
   - **Environment name:** *(leave empty)*
5. Delete the temporary `OVSX_PAT` secret (and revoke the token on `open-vsx.org`), and add **Repository variable** `OPEN_VSX_PUBLISH` = `true`. Subsequent `action: publish` runs will authenticate via OIDC automatically.

## Automated Nightly Builds

**Actions -> Nightly** (`.github/workflows/nightly.yml`) runs at `04:17 UTC` daily (`9:17 PM MST` / `10:17 PM MDT`, `America/Denver`) or on demand via `workflow_dispatch`:

1. Checks the latest release on `alchitry/Alchitry-Labs-V2-Nightly` and skips the build if `HEAD` matches the last nightly's `Source-Commit:` (unless `force: true` or `action: site`).
2. Computes the next monotonically increasing MSIX-compatible version (`<base>.<rev>`) via `packaging/nightly-version.py` and captures a single shared `America/Denver` `build_date`.
3. Invokes `.github/workflows/release.yml` with `channel: nightly`, `action: copied-site` (or `site` for a dry run), `version`, and `build_date`, never touching Microsoft Store or VS Code registries (attaches nightly `.vsix` files to the GitHub Release and updates AUR `alchitry-labs-nightly-bin` on `copied-site` when `AUR_SSH_PRIVATE_KEY` is configured).
4. Annotates the GitHub Release in `alchitry/Alchitry-Labs-V2-Nightly` with the source commit link and `Source-Commit:` marker.

### One-Time Nightly Setup

1. Create a public GitHub repository `alchitry/Alchitry-Labs-V2-Nightly` and enable GitHub Pages from the `gh-pages` branch (created automatically on the first `copied-site` run).
2. Ensure `CONVEYOR_GITHUB_TOKEN` has write access to `alchitry/Alchitry-Labs-V2-Nightly` (releases + `gh-pages`).
3. Create a `nightly` GitHub Environment on `alchitry/Alchitry-Labs-V2` (optional if all signing secrets are at the repo level) and add only your code-signing / notarization secrets (`MAC_CERTIFICATE`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, Azure Artifact Signing secrets or `WINDOWS_CERTIFICATE`, or `CONVEYOR_LOCAL_CONF` without any `app.windows.store` block), plus `AUR_SSH_PRIVATE_KEY` once `alchitry-labs-nightly-bin` has been initialized on the AUR with a `PKGBUILD` and `.SRCINFO`. Do not add Microsoft Store secrets to `nightly`.

### GitHub Secrets and Variables (Repository or `stable` / `beta` / `nightly` Environments)

| Secret / Variable | Required | Purpose |
|---|---|---|
| `CONVEYOR_SIGNING_KEY` | Yes | Raw Conveyor `app.signing-key` value (`<24 words>/YYYY-MM-DDTHH:MM:SSZ`, without surrounding quotes) from Conveyor's per-user `defaults.conf` (or exported from macOS Keychain Access under `Hydraulic Conveyor Root Key` when `defaults.conf` uses `"keyring"`). Note: this is **not** `conveyorRootKey` from `secrets.properties`. |
| `CONVEYOR_PASSPHRASE` | Optional | Passphrase for decrypting a passphrase-protected root signing key or `.p12`/`.pfx` key (passed via `--passphrase=env:CONVEYOR_PASSPHRASE`). Matches `conveyorRootKey` in local `secrets.properties`. |
| `CONVEYOR_GITHUB_TOKEN` | Required for `beta` and `nightly` (optional for `stable`) | GitHub PAT with `repo` scope to publish releases and `gh-pages` (falls back to `GITHUB_TOKEN` for `stable`). |
| `CONVEYOR_LOCAL_CONF` | Optional | Raw contents of your existing `conveyor-local.conf` (`stable`), `conveyor-local-beta.conf` (`beta`), or `conveyor-local-nightly.conf` (`nightly`). For `nightly`, omit `app.windows.store`. |
| `MAC_CERTIFICATE`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_SPECIFIC_PASSWORD` | Optional | Apple Developer ID certificate and notarization credentials (alternative to setting them in `CONVEYOR_LOCAL_CONF`). |
| `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_SIGNING_PROFILE`, `AZURE_TENANT_ID`, `AZURE_CLIENT_ID` | Optional | Azure Artifact Signing (Conveyor `azure-trusted-signing`) endpoint hostname (e.g. `eus.codesigning.azure.net`), account name, certificate profile name, and Entra App Registration tenant/client IDs (may be set as GitHub Secrets or Variables). The App Registration must be assigned the `Artifact Signing Certificate Profile Signer` role on the Artifact Signing account. Uses OIDC federated credentials automatically when `AZURE_CLIENT_SECRET` is unset (configure federated credentials for `repo:alchitry/Alchitry-Labs-V2:environment:<channel>` for `nightly`, `beta`, and/or `stable`), and takes precedence over `WINDOWS_CERTIFICATE`. |
| `AZURE_CLIENT_SECRET` | Optional | Entra App Registration client secret for Azure Artifact Signing. Omit when using GitHub OIDC federated credentials (recommended). |
| `WINDOWS_CERTIFICATE` | Optional | Windows code-signing certificate (used only when Azure Artifact Signing is not configured). |
| `MS_STORE_IDENTITY_NAME`, `MS_STORE_PUBLISHER`, `MS_STORE_PUBLISHER_DISPLAY_NAME`, `MS_STORE_STORE_ID`, `MS_STORE_CLIENT_ID`, `MS_STORE_CLIENT_SECRET`, `MS_STORE_TENANT_ID` | Optional (`stable`/`beta` only) | Microsoft Store publishing credentials (alternative to `CONVEYOR_LOCAL_CONF`; ignored for `nightly`). |
| `AUR_SSH_PRIVATE_KEY` | Optional | SSH key for pushing `alchitry-labs-bin` (`stable`, `action=publish`), `alchitry-labs-beta-bin` (`beta`, `action=publish`), or `alchitry-labs-nightly-bin` (`nightly`, `action=copied-site`) to the AUR. |
| `VSCODE_MARKETPLACE_PUBLISH` *(Repository Variable)* | Optional (`stable`/`beta` only) | Set to `true` to publish VS Code `.vsix` packages to Visual Studio Marketplace via OIDC Trusted Publishing on `action=publish`. |
| `OPEN_VSX_PUBLISH` *(Repository Variable)* | Optional (`stable`/`beta` only) | Set to `true` to publish VS Code `.vsix` packages to Open VSX via OIDC Trusted Publishing on `action=publish`. |
| `OVSX_PAT` *(Repository Secret)* | Optional (Open VSX first publish only) | Temporary Open VSX access token used for the initial publish before registering Open VSX Trusted Publishing. Remove once `OPEN_VSX_PUBLISH=true` is enabled. |
| `VSCE_PAT` *(Repository Secret)* | Optional (fallback only) | Legacy Visual Studio Marketplace PAT fallback; prefer `VSCODE_MARKETPLACE_PUBLISH=true` with OIDC Trusted Publishing. |
| `ALCHITRY_APTABASE_KEY` | Optional | Aptabase app key (`A-US-...`, `A-EU-...`, etc.) embedded at compile time for opt-in usage analytics. |
| `ALCHITRY_APTABASE_HOST` | Optional | Custom Aptabase host URL override (only needed for self-hosted Aptabase instances). |
| `ALCHITRY_SENTRY_DSN` | Optional | Sentry DSN embedded at compile time for opt-in crash and error reporting. |

## Local Commands (`cargo xtask`)

Local packaging mirrors the Gradle tasks from `kotlin-v2.0.x`:

```bash
# 1. Build and stage host release binaries into dist/stage/<host-platform>/
cargo xtask stage

# 2. Run Conveyor for the host machine (or all machines once all 4 are staged in dist/stage/)
cargo xtask conveyor app -- -Kapp.machines=linux.amd64.glibc
cargo xtask conveyor site
cargo xtask conveyor copied-site --beta
cargo xtask conveyor copied-site --nightly -- -Kapp.version=2.1.0.1
cargo xtask conveyor ms-store-release
cargo xtask conveyor debian-package

# 3. Update local AUR checkout (~/AUR/alchitry-labs-bin, ~/AUR/alchitry-labs-beta-bin, or ~/AUR/alchitry-labs-nightly-bin)
cargo xtask update-aur
cargo xtask update-aur --beta
cargo xtask update-aur --nightly --version 2.1.0.1

# 4. Full publish sequence (copied-site -> ms-store-release -> update-aur; stable/beta only)
cargo xtask publish
cargo xtask publish --beta
```

Local secrets follow the same gitignored files as `kotlin-v2.0.x`:
- `secrets.properties`: `conveyorRootKey=YOUR_CONVEYOR_PASSPHRASE` (passed by `cargo xtask conveyor` as `--passphrase=...` to unlock the `app.signing-key` in Conveyor's per-user `defaults.conf`; if unset, `cargo xtask conveyor` falls back to passing `CONVEYOR_SIGNING_KEY` via `-Kapp.signing-key=...`), plus optional telemetry fallbacks (`ALCHITRY_APTABASE_KEY`, `ALCHITRY_APTABASE_HOST`, `ALCHITRY_SENTRY_DSN`, `ALCHITRY_RELEASE_CHANNEL`, `ALCHITRY_APP_VERSION`, `ALCHITRY_BUILD_DATE`) read by `crates/alchitry_analytics/build.rs` when the corresponding env vars are unset
- `conveyor-local.conf` / `conveyor-local-beta.conf` / `conveyor-local-nightly.conf`: `app.site.github.oauth-token`, signing settings, and (for `stable`/`beta`) `app.windows.store`.
