# Publishing to the Microsoft Store

The Store signs what it distributes, so people who install from it see no "unknown publisher" warning. An individual developer account is free. This page is the order of steps; only the first two need the account owner.

## 1. Open a developer account (owner, once)

1. Go to Partner Center (https://partner.microsoft.com) and choose the individual account. You need a Microsoft account and an identity check.
2. Wait for the account to be approved. It can take a few days.

## 2. Reserve the name and copy the identity (owner, once)

1. In Partner Center: Apps and games, New product, MSIX or PWA app. Reserve the name **Prodigy Brain** (or the name you choose).
2. Open Product management, **Product identity**. Copy three values:

| In Partner Center | Passed to the script as |
|---|---|
| Package/Identity/Name | `--identity-name` |
| Package/Identity/Publisher | `--publisher` |
| Package/Properties/PublisherDisplayName | `--publisher-display` |

These are not secret, but they are yours and the package is rejected if any of them differs.

## 3. Build the package

Build the app first (see `scripts/README.md`), then from the repository root:

```powershell
python scripts\pack_msix.py --identity-name "<Name>" --publisher "<CN=...>" --publisher-display "<Display name>" --version 0.9.1 --out dist\ProdigyBrain_0.9.1_x64.msix
```

The version must match the app's version (`app/src-tauri/tauri.conf.json`), with three numbers. The script uses `makeappx.exe` from the Windows SDK, which checks the package; it stops if a file is missing or the identity looks wrong.

## 4. Submit

In Partner Center, start a submission and fill in:

| Section | What to put |
|---|---|
| Pricing and availability | Free, all markets, or as decided. |
| Properties | Category Productivity. Privacy policy URL: link to `docs/what-leaves-your-computer.md` on GitHub until there is a website. |
| Age ratings | The questionnaire: no user-generated content shared with others, no purchases in the app. |
| Packages | Upload the `.msix`. |
| Store listings | Description, at least one screenshot (1366×768 or larger), short description. |
| Submission options, restricted capabilities | The package asks for **runFullTrust**, which every desktop app packaged this way needs. Explain: "A desktop app built with Tauri; it reads and writes the user's chosen notes folder and runs a local helper program." |

Certification usually takes one to three working days.

## 5. Each new version

Build the app at the new version, run the script with the new `--version`, and upload the package in a new submission. The Store updates installed copies by itself.

## What is different in the Store version

- **Start at login** uses the Windows Run key, which a Store package cannot use. Users can switch it on in Windows Settings, Apps, Startup. The app's own switch has no effect there.
- **Settings and data** live in the package's own copy of AppData, so a Store install and an installer install on one PC do not share settings. The notes folder is the same either way.
- **Not yet tested:** the package has been built and checked with `makeappx`, but not installed, because installing an unsigned package needs a test certificate on the PC. The first Store build should be installed from the Store (or from a test flight) and tried before it is announced.
