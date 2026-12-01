#!/usr/bin/env python3
"""
Build a Microsoft Store package (MSIX) of the Windows app.

Why the Store: Microsoft signs what the Store distributes, so a Store
install shows no "unknown publisher" warning, and an individual developer
account is free. The package uploaded to the Store does not need to be
signed by us.

The identity is not ours to invent. Partner Center gives it when the app's
name is reserved (Product management, Product identity):

    Package/Identity/Name                      e.g. 12345YourName.ProdigyBrain
    Package/Identity/Publisher                 e.g. CN=1A2B3C4D-....
    Package/Properties/PublisherDisplayName    e.g. Your Name

Pass all three. A package whose identity does not match is rejected.

    python scripts/pack_msix.py \\
        --identity-name 12345YourName.ProdigyBrain \\
        --publisher "CN=1A2B3C4D-1234-5678-9ABC-DEF012345678" \\
        --publisher-display "Your Name" \\
        --version 0.9.1 --out dist/ProdigyBrain_0.9.1_x64.msix

The payload is the release build in app/src-tauri/target/release: the
program, the bundled MCP server, the file icon and the spelling
dictionaries, the same files the NSIS installer installs. Build it first
(see scripts/README.md).

On Windows the package is made by makeappx.exe from the Windows SDK, which
also checks the manifest. Elsewhere, or with --no-makeappx, the package is
written directly as a zip with its block map, which is what the Store's
validator reads.

Known limits of the packaged app: "Start at login" uses the Windows Run key,
which does not apply to a Store package; Windows offers its own switch in
Settings, Apps, Startup.
"""

import argparse
import base64
import glob
import hashlib
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
from xml.sax.saxutils import escape

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
RELEASE = os.path.join(REPO, "app", "src-tauri", "target", "release")
ICON_DIR = os.path.join(REPO, "app", "src-tauri", "icons")

DISPLAY_NAME = "Prodigy Brain"
DESCRIPTION = "Reads your Markdown notes, finds what you promised and what you are waiting for, and writes a brief each morning."
BACKGROUND_COLOR = "#121110"
EXECUTABLE = "ProdigyBrain.exe"
BLOCK = 64 * 1024

#: Files of the release build that go into the package, relative to target/release.
PAYLOAD = [
    EXECUTABLE,
    "solomd-mcp.exe",
    "icons/file_icon.ico",
    "resources/dicts/en_US.aff",
    "resources/dicts/en_US.dic",
]

ICONS = {
    "Assets/Square44x44Logo.png": "Square44x44Logo.png",
    "Assets/Square150x150Logo.png": "Square150x150Logo.png",
    "Assets/StoreLogo.png": "StoreLogo.png",
}

CONTENT_TYPES = """<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/vnd.ms-appx.manifest+xml" />
  <Default Extension="png" ContentType="image/png" />
  <Default Extension="exe" ContentType="application/octet-stream" />
  <Default Extension="ico" ContentType="application/octet-stream" />
  <Default Extension="dic" ContentType="application/octet-stream" />
  <Default Extension="aff" ContentType="application/octet-stream" />
  <Override PartName="/AppxBlockMap.xml" ContentType="application/vnd.ms-appx.blockmap+xml" />
</Types>
"""

#: COFF machine types, keyed by the MSIX ProcessorArchitecture they belong to.
PE_MACHINE = {"x64": 0x8664, "arm64": 0xAA64, "x86": 0x014C}


def pe_machine(path: str) -> int:
    """A PE file's COFF machine type: e_lfanew at 0x3C points at the
    signature, and the machine word follows it."""
    with open(path, "rb") as fh:
        fh.seek(0x3C)
        offset = struct.unpack("<I", fh.read(4))[0]
        fh.seek(offset)
        if fh.read(4) != b"PE\0\0":
            raise ValueError("not a PE image")
        return struct.unpack("<H", fh.read(2))[0]


def check_identity(name: str, publisher: str):
    """Catch the common copy-paste mistakes before the Store does."""
    if not re.fullmatch(r"[A-Za-z0-9.\-]{3,50}", name):
        sys.exit(f"ERROR: --identity-name {name!r} is not a package name (letters, digits, dots, dashes).")
    if not publisher.startswith("CN="):
        sys.exit(f"ERROR: --publisher must start with CN=, as Partner Center shows it. Got {publisher!r}.")


def manifest(name, publisher, publisher_display, version, arch) -> str:
    # The fourth version part must be 0; the Store rejects any other revision.
    return f"""<?xml version="1.0" encoding="utf-8"?>
<Package
  xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
  xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
  xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
  IgnorableNamespaces="uap rescap">
  <Identity Name="{escape(name)}"
            Publisher="{escape(publisher)}"
            Version="{version}.0"
            ProcessorArchitecture="{arch}" />
  <Properties>
    <DisplayName>{escape(DISPLAY_NAME)}</DisplayName>
    <PublisherDisplayName>{escape(publisher_display)}</PublisherDisplayName>
    <Logo>Assets\\StoreLogo.png</Logo>
    <Description>{escape(DESCRIPTION)}</Description>
  </Properties>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.17763.0"
                        MaxVersionTested="10.0.26100.0" />
  </Dependencies>
  <Resources>
    <Resource Language="en-us" />
  </Resources>
  <Applications>
    <Application Id="ProdigyBrain" Executable="{EXECUTABLE}" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements
        DisplayName="{escape(DISPLAY_NAME)}"
        Description="{escape(DESCRIPTION)}"
        BackgroundColor="{BACKGROUND_COLOR}"
        Square150x150Logo="Assets\\Square150x150Logo.png"
        Square44x44Logo="Assets\\Square44x44Logo.png" />
      <Extensions>
        <uap:Extension Category="windows.fileTypeAssociation">
          <uap:FileTypeAssociation Name="markdown">
            <uap:DisplayName>Markdown Document</uap:DisplayName>
            <uap:SupportedFileTypes>
              <uap:FileType>.md</uap:FileType>
              <uap:FileType>.markdown</uap:FileType>
            </uap:SupportedFileTypes>
          </uap:FileTypeAssociation>
        </uap:Extension>
      </Extensions>
    </Application>
  </Applications>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
  </Capabilities>
</Package>
"""


def blockmap(files) -> str:
    """One <File> per part, split into 64 KB blocks hashed with SHA-256.
    Every entry is STORED, so a block needs no compressed size. LfhSize is
    the local file header: 30 bytes plus the UTF-8 name."""
    out = ['<?xml version="1.0" encoding="UTF-8"?>',
           '<BlockMap xmlns="http://schemas.microsoft.com/appx/2010/blockmap" '
           'HashMethod="http://www.w3.org/2001/04/xmlenc#sha256">']
    for name, data in files:
        win = name.replace("/", "\\")
        lfh = 30 + len(name.encode("utf-8"))
        out.append(f'  <File Name="{escape(win)}" Size="{len(data)}" LfhSize="{lfh}">')
        for i in range(0, max(len(data), 1), BLOCK):
            digest = base64.b64encode(hashlib.sha256(data[i:i + BLOCK]).digest()).decode()
            out.append(f'    <Block Hash="{digest}" />')
        out.append("  </File>")
    out.append("</BlockMap>")
    return "\n".join(out) + "\n"


def find_makeappx():
    found = shutil.which("makeappx")
    if found:
        return found
    hits = sorted(glob.glob(r"C:\Program Files (x86)\Windows Kits\10\bin\*\x64\makeappx.exe"))
    return hits[-1] if hits else None


def stage(args, into):
    """Lay out the package directory: payload, logos, manifest."""
    for rel in PAYLOAD:
        src = os.path.join(RELEASE, rel.replace("/", os.sep))
        if not os.path.isfile(src):
            sys.exit(f"ERROR: {src} is missing. Build the app and the MCP server first (scripts/README.md).")
        dst = os.path.join(into, rel.replace("/", os.sep))
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copyfile(src, dst)
        if rel.endswith(".exe"):
            got = pe_machine(src)
            if got != PE_MACHINE[args.arch]:
                names = {v: k for k, v in PE_MACHINE.items()}
                sys.exit(f"ERROR: {rel} is {names.get(got, hex(got))}, but the package declares {args.arch}.")
    for target, icon in ICONS.items():
        src = os.path.join(ICON_DIR, icon)
        if not os.path.isfile(src):
            sys.exit(f"ERROR: missing logo {src}")
        dst = os.path.join(into, target.replace("/", os.sep))
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copyfile(src, dst)
    man = manifest(args.identity_name, args.publisher, args.publisher_display, args.version, args.arch)
    with open(os.path.join(into, "AppxManifest.xml"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(man)


def pack_with_zip(staged, out):
    parts = []
    for dirpath, _, names in os.walk(staged):
        for n in sorted(names):
            if n == "AppxManifest.xml" and dirpath == staged:
                continue
            full = os.path.join(dirpath, n)
            with open(full, "rb") as fh:
                parts.append((os.path.relpath(full, staged).replace(os.sep, "/"), fh.read()))
    parts.sort()
    with open(os.path.join(staged, "AppxManifest.xml"), "rb") as fh:
        man = fh.read()
    bmap = blockmap(parts + [("AppxManifest.xml", man)]).encode("utf-8")
    # Order matters to the validator: payload, manifest, content types, block
    # map. Everything STORED: the block map hashes uncompressed bytes.
    with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as z:
        for name, data in parts:
            z.writestr(name, data)
        z.writestr("AppxManifest.xml", man)
        z.writestr("[Content_Types].xml", CONTENT_TYPES.encode("utf-8"))
        z.writestr("AppxBlockMap.xml", bmap)


def main():
    p = argparse.ArgumentParser(description="Build a Microsoft Store MSIX of the Windows app.")
    p.add_argument("--identity-name", required=True, help="Package/Identity/Name from Partner Center")
    p.add_argument("--publisher", required=True, help="Package/Identity/Publisher from Partner Center (CN=...)")
    p.add_argument("--publisher-display", required=True, help="Package/Properties/PublisherDisplayName from Partner Center")
    p.add_argument("--version", required=True, help="three parts, e.g. 0.9.1; the fourth is always 0")
    p.add_argument("--arch", default="x64", choices=sorted(PE_MACHINE))
    p.add_argument("--out", required=True)
    p.add_argument("--no-makeappx", action="store_true", help="write the zip directly even if makeappx is available")
    args = p.parse_args()

    if not re.fullmatch(r"\d+\.\d+\.\d+", args.version):
        sys.exit("ERROR: --version wants three numbers, e.g. 0.9.1.")
    check_identity(args.identity_name, args.publisher)

    out = os.path.abspath(args.out)
    os.makedirs(os.path.dirname(out), exist_ok=True)
    if os.path.exists(out):
        os.remove(out)
    with tempfile.TemporaryDirectory() as tmp:
        staged = os.path.join(tmp, "pkg")
        os.makedirs(staged)
        stage(args, staged)
        makeappx = None if args.no_makeappx else find_makeappx()
        if makeappx:
            print(f"==> packing with {makeappx}")
            run = subprocess.run([makeappx, "pack", "/d", staged, "/p", out, "/o"], capture_output=True, text=True)
            if run.returncode != 0:
                sys.exit("ERROR: makeappx refused the package:\n" + run.stdout + run.stderr)
        else:
            print("==> writing the package directly (no makeappx)")
            pack_with_zip(staged, out)
    size = os.path.getsize(out)
    print(f"==> {out} ({size / 1024 / 1024:.1f} MB), {args.identity_name} {args.version}.0 {args.arch}")


if __name__ == "__main__":
    main()
