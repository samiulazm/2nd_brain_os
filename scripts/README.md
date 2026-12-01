# Scripts

| Script | What it does |
|---|---|
| `build-mcp-sidecar.sh` | Builds the MCP server in release mode and copies it to `app/src-tauri/binaries/`, where the app bundles it. Run it from Git Bash before building the app. |
| `release.sh <x.y.z>` | Sets the version in every file that carries it (the version test in `mcp-server/tests/version_sync.rs` checks them), commits, tags and pushes. It does not build anything. |
| `checksums.sh <tag>` | Writes SHA-256 checksums for a release's files and attaches them to the release. |
| `pack_msix.py` | Builds a Microsoft Store package (MSIX) from the release build. Needs the identity Partner Center gives you; see `docs/microsoft-store.md`. |
| `build-mcpb.sh` | Packs the MCP server as an `.mcpb` bundle for AI apps that install those. |
| `build-mac.sh`, `build-mas.sh`, `build-ios.sh`, `build-android.sh`, `build-flatpak.sh`, `build-linux-glibc228.sh` | Builds for other platforms, kept from the project this app was forked from. **None of them has been run for Prodigy Brain.** They need your own signing identity, team id and bundle id; several still name the old bundle id and must be updated first. |
| `dev/`, `regress/` | Test helpers kept from the original project. |

## Building the Windows installer

From Git Bash in the repository:

```bash
bash scripts/build-mcp-sidecar.sh
```

Then from PowerShell in `app/`:

```powershell
pnpm tauri build --bundles nsis --config ..\..\prodigy-skip-sidecar.json
```

The config file only sets `"beforeBundleCommand": ""`. It is needed because from PowerShell `bash` is a different program than Git Bash, and the bundle step would try to run the sidecar script with it. The installer is written to `app/src-tauri/target/release/bundle/nsis/`. It is not signed.

## Removed

Scripts that published to the original author's accounts were removed: App Store Connect uploads and review submissions, the Gitee and AtomGit mirrors, Homebrew, Chocolatey, winget and AUR packages, the crates.io publish, download counting and the sponsor list. They are in the Git history if a version of them is ever needed under this project's own accounts.
