#!/usr/bin/env python3
"""Multi-OS native packager & release manifest generator for Bulldog Complements.

Produces native installers and package-manager manifests using only Python's
standard library plus host-native packaging tools (`makensis`, `dpkg-deb`,
`rpmbuild`, `hdiutil`, optional `signtool`/`osslsigncode`/`gpg`):

  - windows-nsis : NSIS `.exe` installer installing the 9 `.ofx.bundle` suites
                   into `$PROGRAMFILES64\\Common Files\\OFX\\Plugins` and
                   `bulldog_studio.exe` into `$PROGRAMFILES64\\BulldogComplements`.
  - linux-deb    : Debian/Ubuntu `.deb` installing the 9 `.ofx.bundle` suites
                   into `/usr/OFX/Plugins` and `bulldog-studio` into `/usr/bin`.
  - linux-rpm    : Fedora/RHEL `.rpm` installing the exact same Linux layout.
  - macos-dmg    : macOS `.dmg` disk image with the 9 `.ofx.bundle` suites,
                   `install-macos.sh`, and `/Library/OFX/Plug-Ins` symlink.
  - manifests    : Unified `SHA256SUMS.txt`, Winget YAML manifests, and
                   Homebrew Formula `.rb` computed from the built artifacts.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

DOC_FILES = (
    "LICENSE-MIT",
    "LICENSE-APACHE",
    "ATTRIBUTION.md",
    "CATALOG.md",
    "README.md",
)

PROJECT_NAME = "Bulldog Complements"
PKG_SLUG = "bulldog-complements"
PUBLISHER = "LARPFX"
HOMEPAGE = "https://github.com/LARPFX-ori/bulldog-complements"
MAINTAINER = "Bulldog Complements Contributors <maintainers@larpfx.org>"
LICENSE_SPDX = "MIT OR Apache-2.0"
SUMMARY = "Clean-room OpenFX 1.4 video effects, transitions, and media generators suite"


def strip_tag_version(tag: str) -> str:
    cleaned = tag.strip()
    if cleaned.startswith(("v", "V")):
        cleaned = cleaned[1:]
    return cleaned or "0.0.0"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def write_sha256_sidecar(artifact: Path) -> Path:
    digest = sha256_file(artifact)
    sidecar = Path(f"{artifact}.sha256")
    sidecar.write_text(f"{digest}  {artifact.name}\n", encoding="ascii")
    return sidecar


def find_ofx_bundles(dist_dir: Path) -> list[Path]:
    bundles = sorted(
        p for p in dist_dir.iterdir() if p.is_dir() and p.name.endswith(".ofx.bundle")
    )
    if not bundles:
        raise FileNotFoundError(f"No *.ofx.bundle directories found in {dist_dir}")
    return bundles


def maybe_sign_windows_pe(file_path: Path) -> None:
    pfx = os.environ.get("WIN_CERT_PFX", "").strip()
    pwd = os.environ.get("WIN_CERT_PASSWORD", "").strip()
    if not pfx or not Path(pfx).is_file():
        return
    if shutil.which("signtool"):
        cmd = [
            "signtool",
            "sign",
            "/f",
            pfx,
            "/fd",
            "sha256",
            "/tr",
            "http://timestamp.digicert.com",
            "/td",
            "sha256",
        ]
        if pwd:
            cmd.extend(["/p", pwd])
        cmd.append(str(file_path))
        subprocess.run(cmd, check=True)
        return
    if shutil.which("osslsigncode"):
        signed_tmp = file_path.with_suffix(".signed.exe")
        cmd = [
            "osslsigncode",
            "sign",
            "-pkcs12",
            pfx,
            "-h",
            "sha256",
            "-t",
            "http://timestamp.digicert.com",
            "-in",
            str(file_path),
            "-out",
            str(signed_tmp),
        ]
        if pwd:
            cmd.extend(["-pass", pwd])
        subprocess.run(cmd, check=True)
        signed_tmp.replace(file_path)


def maybe_gpg_detach_sign(file_path: Path) -> Path | None:
    key_id = os.environ.get("GPG_KEY_ID", "").strip()
    if not key_id or not shutil.which("gpg"):
        return None
    sig_path = Path(f"{file_path}.asc")
    cmd = [
        "gpg",
        "--batch",
        "--yes",
        "--armor",
        "--detach-sign",
        "--local-user",
        key_id,
        "--output",
        str(sig_path),
        str(file_path),
    ]
    passphrase = os.environ.get("GPG_PASSPHRASE", "")
    if passphrase:
        cmd.extend(["--pinentry-mode", "loopback", "--passphrase", passphrase])
    subprocess.run(cmd, check=True)
    return sig_path


def cmd_windows_nsis(args: argparse.Namespace) -> int:
    makensis = shutil.which("makensis")
    if not makensis:
        # Check common Chocolatey / NSIS install locations on Windows runners.
        for candidate in (
            Path(r"C:\Program Files (x86)\NSIS\makensis.exe"),
            Path(r"C:\Program Files\NSIS\makensis.exe"),
        ):
            if candidate.is_file():
                makensis = str(candidate)
                break
    if not makensis:
        raise RuntimeError("NSIS 'makensis' not found in PATH or standard Program Files paths.")

    repo_root = Path(args.repo_root).resolve()
    dist_dir = Path(args.dist_dir).resolve()
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    bundles = find_ofx_bundles(dist_dir)

    version = strip_tag_version(args.tag)
    stage = out_dir / f"_nsis_stage_{args.tag}"
    if stage.exists():
        shutil.rmtree(stage)
    ofx_stage = stage / "ofx"
    app_stage = stage / "app"
    ofx_stage.mkdir(parents=True)
    app_stage.mkdir(parents=True)

    for bundle in bundles:
        shutil.copytree(bundle, ofx_stage / bundle.name)

    has_studio = False
    if args.studio_bin:
        studio_path = Path(args.studio_bin).resolve()
        if studio_path.is_file():
            studio_dst = app_stage / "bulldog_studio.exe"
            shutil.copy2(studio_path, studio_dst)
            maybe_sign_windows_pe(studio_dst)
            has_studio = True

    for doc in DOC_FILES:
        src_doc = repo_root / doc
        if src_doc.is_file():
            shutil.copy2(src_doc, app_stage / doc)

    out_exe = out_dir / f"BulldogComplements-{args.tag}-windows-x86_64-setup.exe"
    if out_exe.exists():
        out_exe.unlink()

    uninstall_bundles = "\n".join(
        f'  RMDir /r "$COMMONFILES64\\OFX\\Plugins\\{b.name}"' for b in bundles
    )
    shortcut_install = (
        '  CreateDirectory "$SMPROGRAMS\\Bulldog Complements"\n'
        '  CreateShortcut "$SMPROGRAMS\\Bulldog Complements\\Bulldog Studio.lnk" '
        '"$INSTDIR\\bulldog_studio.exe"\n'
        '  CreateShortcut "$SMPROGRAMS\\Bulldog Complements\\Uninstall Bulldog Complements.lnk" '
        '"$INSTDIR\\Uninstall.exe"'
        if has_studio
        else ""
    )
    shortcut_uninstall = (
        '  Delete "$SMPROGRAMS\\Bulldog Complements\\Bulldog Studio.lnk"\n'
        '  Delete "$SMPROGRAMS\\Bulldog Complements\\Uninstall Bulldog Complements.lnk"\n'
        '  RMDir "$SMPROGRAMS\\Bulldog Complements"'
        if has_studio
        else ""
    )

    uninst_key = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\BulldogComplements"
    nsi_script = f"""
Unicode True
Name "{PROJECT_NAME} {args.tag}"
OutFile "{out_exe}"
InstallDir "$PROGRAMFILES64\\BulldogComplements"
RequestExecutionLevel admin
SetCompressor /SOLID lzma

Page directory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Section "Install OpenFX Suites & Studio"
  SetRegView 64
  SetShellVarContext all

  ; Install OpenFX 1.4 bundles to the system-wide Windows OFX directory.
  SetOutPath "$COMMONFILES64\\OFX\\Plugins"
  File /r "{ofx_stage / 'Bulldog*.ofx.bundle'}"

  ; Install Bulldog Studio & documentation.
  SetOutPath "$INSTDIR"
  File /r "{app_stage / '*'}"
  WriteUninstaller "$INSTDIR\\Uninstall.exe"

{shortcut_install}

  ; Register Add/Remove Programs metadata.
  WriteRegStr HKLM "{uninst_key}" "DisplayName" "{PROJECT_NAME}"
  WriteRegStr HKLM "{uninst_key}" "DisplayVersion" "{version}"
  WriteRegStr HKLM "{uninst_key}" "Publisher" "{PUBLISHER}"
  WriteRegStr HKLM "{uninst_key}" "URLInfoAbout" "{HOMEPAGE}"
  WriteRegStr HKLM "{uninst_key}" "UninstallString" '"$INSTDIR\\Uninstall.exe"'
  WriteRegStr HKLM "{uninst_key}" "QuietUninstallString" '"$INSTDIR\\Uninstall.exe" /S'
  WriteRegDWORD HKLM "{uninst_key}" "NoModify" 1
  WriteRegDWORD HKLM "{uninst_key}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetRegView 64
  SetShellVarContext all

{uninstall_bundles}
{shortcut_uninstall}
  Delete "$INSTDIR\\*"
  RMDir /r "$INSTDIR"
  DeleteRegKey HKLM "{uninst_key}"
SectionEnd
"""
    nsi_file = stage / "bulldog_complements.nsi"
    nsi_file.write_text(nsi_script.lstrip(), encoding="utf-8")

    subprocess.run([makensis, "-V2", str(nsi_file)], check=True)
    shutil.rmtree(stage, ignore_errors=True)
    if not out_exe.is_file():
        raise FileNotFoundError(f"Expected NSIS installer not created: {out_exe}")

    maybe_sign_windows_pe(out_exe)
    write_sha256_sidecar(out_exe)
    print(f"[ok] Built Windows NSIS installer: {out_exe.name}")
    return 0


def _write_linux_desktop(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=Bulldog Studio\n"
        f"Comment={SUMMARY}\n"
        "Exec=bulldog-studio\n"
        "Categories=AudioVideo;Video;Graphics;\n"
        "Terminal=false\n",
        encoding="utf-8",
    )


def cmd_linux_deb(args: argparse.Namespace) -> int:
    if not shutil.which("dpkg-deb"):
        raise RuntimeError("'dpkg-deb' not found in PATH.")

    repo_root = Path(args.repo_root).resolve()
    dist_dir = Path(args.dist_dir).resolve()
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    bundles = find_ofx_bundles(dist_dir)

    version = strip_tag_version(args.tag)
    arch = args.arch
    pkg_root = out_dir / f"_deb_{PKG_SLUG}_{version}_{arch}"
    if pkg_root.exists():
        shutil.rmtree(pkg_root)

    ofx_dest = pkg_root / "usr" / "OFX" / "Plugins"
    doc_dest = pkg_root / "usr" / "share" / "doc" / PKG_SLUG
    debian_dir = pkg_root / "DEBIAN"
    ofx_dest.mkdir(parents=True)
    doc_dest.mkdir(parents=True)
    debian_dir.mkdir(parents=True)

    for bundle in bundles:
        shutil.copytree(bundle, ofx_dest / bundle.name)
        for ofx_bin in (ofx_dest / bundle.name).rglob("*.ofx"):
            ofx_bin.chmod(0o755)

    if args.studio_bin:
        studio_path = Path(args.studio_bin).resolve()
        if studio_path.is_file():
            bin_dir = pkg_root / "usr" / "bin"
            bin_dir.mkdir(parents=True, exist_ok=True)
            dst_studio = bin_dir / "bulldog-studio"
            shutil.copy2(studio_path, dst_studio)
            dst_studio.chmod(0o755)
            _write_linux_desktop(
                pkg_root / "usr" / "share" / "applications" / "bulldog-studio.desktop"
            )

    for doc in DOC_FILES:
        src_doc = repo_root / doc
        if src_doc.is_file():
            shutil.copy2(src_doc, doc_dest / doc)

    control = (
        f"Package: {PKG_SLUG}\n"
        f"Version: {version}\n"
        "Section: video\n"
        "Priority: optional\n"
        f"Architecture: {arch}\n"
        f"Maintainer: {MAINTAINER}\n"
        f"Homepage: {HOMEPAGE}\n"
        f"Description: {SUMMARY}\n"
        " Installs all 9 Bulldog Complements OpenFX 1.4 plugin suites into\n"
        " /usr/OFX/Plugins together with the standalone Bulldog Studio app.\n"
    )
    (debian_dir / "control").write_text(control, encoding="utf-8")
    debian_dir.chmod(0o755)

    out_deb = out_dir / f"{PKG_SLUG}_{version}_{arch}.deb"
    if out_deb.exists():
        out_deb.unlink()
    subprocess.run(
        ["dpkg-deb", "--build", "--root-owner-group", str(pkg_root), str(out_deb)],
        check=True,
    )
    shutil.rmtree(pkg_root, ignore_errors=True)
    write_sha256_sidecar(out_deb)
    print(f"[ok] Built Linux Debian package: {out_deb.name}")
    return 0


def cmd_linux_rpm(args: argparse.Namespace) -> int:
    if not shutil.which("rpmbuild"):
        raise RuntimeError("'rpmbuild' not found in PATH (install 'rpm' / 'rpm-build').")

    repo_root = Path(args.repo_root).resolve()
    dist_dir = Path(args.dist_dir).resolve()
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    bundles = find_ofx_bundles(dist_dir)

    version = strip_tag_version(args.tag).replace("-", "_")
    rpm_arch = args.arch
    rpm_root = out_dir / f"_rpm_{PKG_SLUG}_{version}_{rpm_arch}"
    if rpm_root.exists():
        shutil.rmtree(rpm_root)
    for sub in ("BUILD", "RPMS", "SOURCES", "SPECS", "SRPMS"):
        (rpm_root / sub).mkdir(parents=True)

    payload_root = rpm_root / "SOURCES" / "payload"
    ofx_src = payload_root / "ofx"
    doc_src = payload_root / "doc"
    ofx_src.mkdir(parents=True)
    doc_src.mkdir(parents=True)

    for bundle in bundles:
        shutil.copytree(bundle, ofx_src / bundle.name)

    has_studio = False
    if args.studio_bin:
        studio_path = Path(args.studio_bin).resolve()
        if studio_path.is_file():
            shutil.copy2(studio_path, payload_root / "bulldog-studio")
            _write_linux_desktop(payload_root / "bulldog-studio.desktop")
            has_studio = True

    for doc in DOC_FILES:
        src_doc = repo_root / doc
        if src_doc.is_file():
            shutil.copy2(src_doc, doc_src / doc)

    studio_install = (
        "mkdir -p %{buildroot}/usr/bin %{buildroot}/usr/share/applications\n"
        "install -m 0755 %{_sourcedir}/payload/bulldog-studio %{buildroot}/usr/bin/bulldog-studio\n"
        "install -m 0644 %{_sourcedir}/payload/bulldog-studio.desktop "
        "%{buildroot}/usr/share/applications/bulldog-studio.desktop\n"
        if has_studio
        else ""
    )
    studio_files = (
        "/usr/bin/bulldog-studio\n/usr/share/applications/bulldog-studio.desktop\n"
        if has_studio
        else ""
    )
    bundle_files = "\n".join(f"/usr/OFX/Plugins/{b.name}" for b in bundles)

    spec_content = f"""%define _topdir {rpm_root}
%global debug_package %{{nil}}
%define _build_id_links none

Name:           {PKG_SLUG}
Version:        {version}
Release:        1%{{?dist}}
Summary:        {SUMMARY}
License:        {LICENSE_SPDX}
URL:            {HOMEPAGE}
AutoReqProv:    no

%description
Installs all 9 Bulldog Complements OpenFX 1.4 plugin suites into /usr/OFX/Plugins
together with the standalone Bulldog Studio application.

%install
mkdir -p %{{buildroot}}/usr/OFX/Plugins %{{buildroot}}/usr/share/doc/{PKG_SLUG}
cp -R %{{_sourcedir}}/payload/ofx/Bulldog*.ofx.bundle %{{buildroot}}/usr/OFX/Plugins/
cp -R %{{_sourcedir}}/payload/doc/* %{{buildroot}}/usr/share/doc/{PKG_SLUG}/
{studio_install}

%files
{bundle_files}
/usr/share/doc/{PKG_SLUG}
{studio_files}
"""
    spec_file = rpm_root / "SPECS" / f"{PKG_SLUG}.spec"
    spec_file.write_text(spec_content, encoding="utf-8")

    subprocess.run(
        ["rpmbuild", "-bb", "--target", rpm_arch, str(spec_file)],
        check=True,
    )
    built_rpms = sorted((rpm_root / "RPMS").rglob("*.rpm"))
    if not built_rpms:
        raise FileNotFoundError("rpmbuild produced no .rpm output.")

    out_rpm = out_dir / f"{PKG_SLUG}-{version}-1.{rpm_arch}.rpm"
    shutil.copy2(built_rpms[0], out_rpm)
    shutil.rmtree(rpm_root, ignore_errors=True)
    write_sha256_sidecar(out_rpm)
    print(f"[ok] Built Linux RPM package: {out_rpm.name}")
    return 0


def cmd_macos_dmg(args: argparse.Namespace) -> int:
    if not shutil.which("hdiutil"):
        raise RuntimeError("'hdiutil' is only available on macOS hosts.")

    repo_root = Path(args.repo_root).resolve()
    dist_dir = Path(args.dist_dir).resolve()
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    bundles = find_ofx_bundles(dist_dir)

    stage = out_dir / f"_dmg_stage_{args.tag}"
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)

    for bundle in bundles:
        shutil.copytree(bundle, stage / bundle.name)
    install_sh = repo_root / "scripts" / "install-macos.sh"
    if install_sh.is_file():
        dst_sh = stage / "install-macos.sh"
        shutil.copy2(install_sh, dst_sh)
        dst_sh.chmod(0o755)
    for doc in DOC_FILES:
        src_doc = repo_root / doc
        if src_doc.is_file():
            shutil.copy2(src_doc, stage / doc)
    os.symlink("/Library/OFX/Plug-Ins", stage / "OFX Plug-Ins")

    out_dmg = out_dir / f"BulldogComplements-{args.tag}-macos-universal.dmg"
    if out_dmg.exists():
        out_dmg.unlink()
    subprocess.run(
        [
            "hdiutil",
            "create",
            "-volname",
            f"{PROJECT_NAME} {args.tag}",
            "-srcfolder",
            str(stage),
            "-ov",
            "-format",
            "UDZO",
            str(out_dmg),
        ],
        check=True,
    )
    shutil.rmtree(stage, ignore_errors=True)
    write_sha256_sidecar(out_dmg)
    print(f"[ok] Built macOS DMG image: {out_dmg.name}")
    return 0


def cmd_manifests(args: argparse.Namespace) -> int:
    artifacts_dir = Path(args.artifacts_dir).resolve()
    if not artifacts_dir.is_dir():
        raise FileNotFoundError(f"Artifacts directory not found: {artifacts_dir}")

    version = strip_tag_version(args.tag)
    base_url = f"https://github.com/{args.repo}/releases/download/{args.tag}"

    release_exts = (".exe", ".deb", ".rpm", ".dmg", ".zip", ".tar.xz")
    artifacts = sorted(
        p
        for p in artifacts_dir.iterdir()
        if p.is_file() and any(p.name.endswith(ext) for ext in release_exts)
    )
    if not artifacts:
        raise FileNotFoundError(f"No release artifacts found in {artifacts_dir}")

    # 1. Unified SHA256SUMS.txt + optional GPG signatures.
    hashes: dict[str, str] = {}
    sum_lines: list[str] = []
    for art in artifacts:
        digest = sha256_file(art)
        hashes[art.name] = digest
        sum_lines.append(f"{digest}  {art.name}")
        maybe_gpg_detach_sign(art)

    sums_path = artifacts_dir / "SHA256SUMS.txt"
    sums_path.write_text("\n".join(sum_lines) + "\n", encoding="ascii")
    maybe_gpg_detach_sign(sums_path)
    print(f"[ok] Wrote {sums_path.name} ({len(artifacts)} artifacts)")

    # 2. Winget YAML manifests (version, defaultLocale, installer).
    win_exe = next((p for p in artifacts if p.name.endswith("-windows-x86_64-setup.exe")), None)
    win_zip = next((p for p in artifacts if p.name.endswith("-windows-x86_64.zip")), None)
    winget_target = win_exe or win_zip
    if winget_target is not None:
        pkg_id = f"{PUBLISHER}.BulldogComplements"
        winget_dir = artifacts_dir / "manifests" / "winget" / PUBLISHER / "BulldogComplements" / version
        winget_dir.mkdir(parents=True, exist_ok=True)
        (winget_dir / f"{pkg_id}.yaml").write_text(
            f"PackageIdentifier: {pkg_id}\n"
            f"PackageVersion: {version}\n"
            "DefaultLocale: en-US\n"
            "ManifestType: version\n"
            "ManifestVersion: 1.6.0\n",
            encoding="utf-8",
        )
        (winget_dir / f"{pkg_id}.locale.en-US.yaml").write_text(
            f"PackageIdentifier: {pkg_id}\n"
            f"PackageVersion: {version}\n"
            "PackageLocale: en-US\n"
            f"Publisher: {PUBLISHER}\n"
            f"PublisherUrl: https://github.com/{args.repo.split('/')[0]}\n"
            f"PackageName: {PROJECT_NAME}\n"
            f"PackageUrl: {HOMEPAGE}\n"
            f"License: {LICENSE_SPDX}\n"
            f"ShortDescription: {SUMMARY}\n"
            "ManifestType: defaultLocale\n"
            "ManifestVersion: 1.6.0\n",
            encoding="utf-8",
        )
        installer_type = "nullsoft" if winget_target.name.endswith(".exe") else "zip"
        inst_sha = hashes[winget_target.name].upper()
        (winget_dir / f"{pkg_id}.installer.yaml").write_text(
            f"PackageIdentifier: {pkg_id}\n"
            f"PackageVersion: {version}\n"
            "Installers:\n"
            "  - Architecture: x64\n"
            f"    InstallerType: {installer_type}\n"
            f"    InstallerUrl: {base_url}/{winget_target.name}\n"
            f"    InstallerSha256: {inst_sha}\n"
            "ManifestType: installer\n"
            "ManifestVersion: 1.6.0\n",
            encoding="utf-8",
        )
        print(f"[ok] Wrote Winget manifests for {pkg_id} {version}")

    # 3. Homebrew Formula (.rb) for Linux & macOS tar.xz archives.
    mac_tar = next((p for p in artifacts if p.name.endswith("-macos-universal.tar.xz")), None)
    lin_tar = next((p for p in artifacts if p.name.endswith("-linux-x86_64.tar.xz")), None)
    blocks: list[str] = []
    if mac_tar is not None:
        blocks.append(
            "  on_macos do\n"
            f'    url "{base_url}/{mac_tar.name}"\n'
            f'    sha256 "{hashes[mac_tar.name]}"\n'
            "  end"
        )
    if lin_tar is not None:
        blocks.append(
            "  on_linux do\n"
            "    if Hardware::CPU.intel? && Hardware::CPU.is_64_bit?\n"
            f'      url "{base_url}/{lin_tar.name}"\n'
            f'      sha256 "{hashes[lin_tar.name]}"\n'
            "    end\n"
            "  end"
        )
    if blocks:
        hb_dir = artifacts_dir / "manifests" / "homebrew"
        hb_dir.mkdir(parents=True, exist_ok=True)
        formula = (
            "class BulldogComplements < Formula\n"
            f'  desc "{SUMMARY}"\n'
            f'  homepage "{HOMEPAGE}"\n'
            f'  version "{version}"\n'
            '  license any_of: ["MIT", "Apache-2.0"]\n\n'
            + "\n\n".join(blocks)
            + "\n\n"
            "  def install\n"
            '    (share/"bulldog-complements").install Dir["Bulldog*.ofx.bundle"]\n'
            '    bin.install "bulldog_studio" => "bulldog-studio" if File.exist?("bulldog_studio")\n'
            "  end\n\n"
            "  def caveats\n"
            "    <<~EOS\n"
            '      OpenFX bundles were installed under #{opt_share}/bulldog-complements.\n'
            "      Copy or symlink them into /Library/OFX/Plug-Ins (macOS) or /usr/OFX/Plugins (Linux).\n"
            "    EOS\n"
            "  end\n"
            "end\n"
        )
        hb_path = hb_dir / "bulldog-complements.rb"
        hb_path.write_text(formula, encoding="utf-8")
        print(f"[ok] Wrote Homebrew formula: {hb_path.name}")

    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="package-release.py",
        description="Build native multi-OS packages and release manifests for Bulldog Complements.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_win = sub.add_parser("windows-nsis", help="Build Windows NSIS .exe installer")
    p_win.add_argument("--tag", required=True)
    p_win.add_argument("--repo-root", default=".")
    p_win.add_argument("--dist-dir", default="dist")
    p_win.add_argument("--studio-bin", default="")
    p_win.add_argument("--out-dir", default="release-artifacts")
    p_win.set_defaults(func=cmd_windows_nsis)

    p_deb = sub.add_parser("linux-deb", help="Build Linux Debian .deb package")
    p_deb.add_argument("--tag", required=True)
    p_deb.add_argument("--repo-root", default=".")
    p_deb.add_argument("--dist-dir", default="dist")
    p_deb.add_argument("--studio-bin", default="")
    p_deb.add_argument("--out-dir", default="release-artifacts")
    p_deb.add_argument("--arch", default="amd64")
    p_deb.set_defaults(func=cmd_linux_deb)

    p_rpm = sub.add_parser("linux-rpm", help="Build Linux RPM .rpm package")
    p_rpm.add_argument("--tag", required=True)
    p_rpm.add_argument("--repo-root", default=".")
    p_rpm.add_argument("--dist-dir", default="dist")
    p_rpm.add_argument("--studio-bin", default="")
    p_rpm.add_argument("--out-dir", default="release-artifacts")
    p_rpm.add_argument("--arch", default="x86_64")
    p_rpm.set_defaults(func=cmd_linux_rpm)

    p_dmg = sub.add_parser("macos-dmg", help="Build macOS .dmg disk image")
    p_dmg.add_argument("--tag", required=True)
    p_dmg.add_argument("--repo-root", default=".")
    p_dmg.add_argument("--dist-dir", default="dist")
    p_dmg.add_argument("--out-dir", default="release-artifacts")
    p_dmg.set_defaults(func=cmd_macos_dmg)

    p_man = sub.add_parser("manifests", help="Generate SHA256SUMS, Winget, and Homebrew manifests")
    p_man.add_argument("--tag", required=True)
    p_man.add_argument("--artifacts-dir", required=True)
    p_man.add_argument("--repo", default="LARPFX-ori/bulldog-complements")
    p_man.set_defaults(func=cmd_manifests)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    # Basic tag sanity validation (avoid shell/path traversal chars).
    if not re.match(r"^[A-Za-z0-9._-]+$", args.tag):
        print(f"ERROR: invalid tag '{args.tag}'", file=sys.stderr)
        return 2
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
