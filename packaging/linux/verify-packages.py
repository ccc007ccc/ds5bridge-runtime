#!/usr/bin/python3
"""Verify generated deb/rpm/Arch packages without installing any of them."""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
from dataclasses import dataclass
from pathlib import Path

EXPECTED_FILES: dict[str, int] = {
    "usr/bin/ds5bridge": 0o755,
    "usr/bin/ds5bridge-purge": 0o755,
    "usr/bin/ds5bridged": 0o755,
    "usr/lib/ds5bridge/libds5_uhid_hook.so": 0o644,
    "usr/lib/systemd/system/ds5bridge.service": 0o644,
    "usr/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf": 0o644,
    "usr/lib/udev/rules.d/61-ds5bridge-internal-audio.rules": 0o644,
    "usr/share/applications/org.ds5bridge.desktop.desktop": 0o644,
    "usr/share/icons/hicolor/64x64/apps/org.ds5bridge.desktop.png": 0o644,
    "usr/share/licenses/ds5bridge/LICENSE": 0o644,
    "usr/share/wireplumber/wireplumber.conf.d/90-ds5bridge-usb-audio.conf": 0o644,
}
EXPECTED_DIRECTORIES: set[str] = set()
for expected_name in EXPECTED_FILES:
    expected_parent = Path(expected_name).parent
    while expected_parent != Path("."):
        EXPECTED_DIRECTORIES.add(expected_parent.as_posix())
        expected_parent = expected_parent.parent
GLIBC_BASELINE = (2, 39)
GLIBC_VERSION = re.compile(rb"GLIBC_([0-9]+)\.([0-9]+)")
PROVIDER_CONTRACT = {
    "debian": ("deb", "amd64"),
    "fedora": ("rpm", "x86_64"),
    "arch": ("pkg.tar.zst", "x86_64"),
}
FORBIDDEN_SCRIPT_TEXT = (
    "systemctl restart",
    "systemctl start",
    "--now",
    "modprobe",
    "insmod",
    "rmmod",
)


class VerificationError(RuntimeError):
    pass


@dataclass(frozen=True)
class ArchiveFile:
    contents: bytes
    mode: int
    uid: int
    gid: int


@dataclass(frozen=True)
class VerifiedPackage:
    version: str
    release: str
    digests: dict[str, str]


def repository_root() -> Path:
    return Path(__file__).resolve().parents[2]


def _ar_members(path: Path) -> dict[str, bytes]:
    contents = path.read_bytes()
    if not contents.startswith(b"!<arch>\n"):
        raise VerificationError(f"invalid deb ar header: {path}")
    offset = 8
    members: dict[str, bytes] = {}
    while offset < len(contents):
        if offset + 60 > len(contents):
            raise VerificationError(f"truncated deb ar header: {path}")
        header = contents[offset : offset + 60]
        offset += 60
        if header[58:60] != b"`\n":
            raise VerificationError(f"invalid deb ar member header: {path}")
        name = header[:16].decode("ascii").strip().removesuffix("/")
        try:
            timestamp = int(header[16:28].decode("ascii").strip())
            uid = int(header[28:34].decode("ascii").strip())
            gid = int(header[34:40].decode("ascii").strip())
            member_mode = int(header[40:48].decode("ascii").strip(), 8)
            size = int(header[48:58].decode("ascii").strip())
        except ValueError as error:
            raise VerificationError(
                f"invalid deb ar member metadata: {path}"
            ) from error
        if timestamp <= 0 or uid != 0 or gid != 0 or member_mode != 0o100644:
            raise VerificationError(f"unsafe deb ar member metadata: {path}")
        end = offset + size
        if end > len(contents) or name in members:
            raise VerificationError(f"invalid or duplicate deb ar member {name}")
        members[name] = contents[offset:end]
        offset = end + size % 2
    if offset != len(contents):
        raise VerificationError(f"invalid deb ar padding: {path}")
    return members


def _tar_files(contents: bytes, mode: str) -> tuple[dict[str, ArchiveFile], set[str]]:
    files: dict[str, ArchiveFile] = {}
    directories: set[str] = set()
    with tarfile.open(fileobj=io.BytesIO(contents), mode=mode) as archive:
        for member in archive.getmembers():
            name = member.name.removeprefix("./").rstrip("/")
            if not name or name.startswith("/") or ".." in Path(name).parts:
                raise VerificationError(f"unsafe archive path {member.name}")
            if name in files or name in directories:
                raise VerificationError(f"duplicate archive member {name}")
            if member.isdir():
                if member.uid != 0 or member.gid != 0 or member.mode != 0o755:
                    raise VerificationError(
                        f"unsafe archive directory metadata at {name}"
                    )
                directories.add(name)
                continue
            if not member.isfile() or member.islnk() or member.issym():
                raise VerificationError(
                    f"archive contains a link or special file at {name}"
                )
            extracted = archive.extractfile(member)
            if extracted is None:
                raise VerificationError(f"cannot read archive member {name}")
            files[name] = ArchiveFile(
                extracted.read(), member.mode, member.uid, member.gid
            )
    return files, directories


def _parse_control(contents: bytes) -> dict[str, str]:
    fields: dict[str, str] = {}
    current: str | None = None
    for line in contents.decode("utf-8").splitlines():
        if line.startswith(" ") and current is not None:
            fields[current] += "\n" + line
            continue
        if ": " not in line:
            raise VerificationError("invalid Debian control field")
        name, value = line.split(": ", 1)
        if name in fields:
            raise VerificationError(f"duplicate Debian control field {name}")
        fields[name] = value
        current = name
    return fields


def _split_version_release(value: str, source: str) -> tuple[str, str]:
    version, separator, release = value.rpartition("-")
    if (
        not separator
        or not version
        or not release.isascii()
        or not release.isdigit()
        or int(release) <= 0
    ):
        raise VerificationError(f"invalid {source} version-release {value!r}")
    return version, release


def _verify_md5sums(contents: bytes, payload: dict[str, ArchiveFile]) -> None:
    values: dict[str, str] = {}
    for line in contents.decode("ascii").splitlines():
        match = re.fullmatch(r"([0-9a-f]{32})  ([^/].*)", line)
        if match is None:
            raise VerificationError("Debian md5sums is malformed")
        digest, name = match.groups()
        if name in values:
            raise VerificationError("Debian md5sums has a duplicate path")
        values[name] = digest
    if set(values) != set(payload):
        raise VerificationError("Debian md5sums has the wrong payload set")
    for name, item in payload.items():
        digest = hashlib.md5(item.contents, usedforsecurity=False).hexdigest()
        if values[name] != digest:
            raise VerificationError(f"Debian md5sums mismatch at {name}")


def _verify_scripts(scripts: dict[str, bytes], purge_digest: str) -> None:
    combined = "\n".join(value.decode("utf-8") for value in scripts.values())
    lowered = combined.lower()
    for forbidden in FORBIDDEN_SCRIPT_TEXT:
        if forbidden in lowered:
            raise VerificationError(
                f"package script contains forbidden action {forbidden}"
            )
    if "systemctl enable ds5bridge.service" not in combined:
        raise VerificationError(
            "package scripts do not enable the daemon for a later boot"
        )
    if "systemctl stop ds5bridge.service" not in combined:
        raise VerificationError(
            "package scripts do not stop the owned service on final removal"
        )
    if "systemctl disable ds5bridge.service" not in combined:
        raise VerificationError(
            "package scripts do not disable the owned service on final removal"
        )
    if "systemctl daemon-reload" not in combined:
        raise VerificationError("package scripts do not reload systemd metadata")
    if f"purge-source-sha256: {purge_digest}" not in combined:
        raise VerificationError(
            "package scripts do not embed the canonical purge helper"
        )
    if "/var/lib/ds5bridge/.purge-request" not in combined:
        raise VerificationError(
            "package scripts do not support explicit RPM/Arch purge requests"
        )


def _verify_payload(
    files: dict[str, ArchiveFile], purge_source: bytes
) -> dict[str, str]:
    if set(files) != set(EXPECTED_FILES):
        missing = sorted(set(EXPECTED_FILES) - set(files))
        extra = sorted(set(files) - set(EXPECTED_FILES))
        raise VerificationError(
            f"package payload mismatch; missing={missing}, extra={extra}"
        )
    digests: dict[str, str] = {}
    for name, expected_mode in EXPECTED_FILES.items():
        item = files[name]
        if item.mode != expected_mode or item.uid != 0 or item.gid != 0:
            raise VerificationError(f"unsafe package metadata at {name}")
        if ".ko" in Path(name).name:
            raise VerificationError(
                f"ordinary package contains a kernel module at {name}"
            )
        digests[name] = hashlib.sha256(item.contents).hexdigest()
    if files["usr/bin/ds5bridge-purge"].contents != purge_source:
        raise VerificationError(
            "installed purge command differs from the canonical helper"
        )
    for name in (
        "usr/bin/ds5bridge",
        "usr/bin/ds5bridged",
        "usr/lib/ds5bridge/libds5_uhid_hook.so",
    ):
        contents = files[name].contents
        if (
            len(contents) < 20
            or contents[:4] != b"\x7fELF"
            or contents[4] != 2
            or contents[5] != 1
            or int.from_bytes(contents[18:20], "little") != 62
        ):
            raise VerificationError(f"package ELF has the wrong architecture at {name}")
        glibc_versions = {
            (int(major), int(minor)) for major, minor in GLIBC_VERSION.findall(contents)
        }
        if not glibc_versions:
            raise VerificationError(
                f"package ELF has no inspectable glibc ABI at {name}"
            )
        required = max(glibc_versions)
        if required > GLIBC_BASELINE:
            version = ".".join(str(part) for part in required)
            baseline = ".".join(str(part) for part in GLIBC_BASELINE)
            raise VerificationError(
                f"package ELF requires GLIBC_{version}, newer than declared {baseline}: {name}"
            )
    service = files["usr/lib/systemd/system/ds5bridge.service"].contents
    dropin = files[
        "usr/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf"
    ].contents
    if (
        b"ExecStart=/usr/bin/ds5bridged --quiet" not in service
        or b"/var/lib/ds5bridge/current" in service
        or b"LD_PRELOAD=/usr/lib/ds5bridge/libds5_uhid_hook.so" not in dropin
    ):
        raise VerificationError("package systemd assets use the wrong binary paths")
    return digests


def _providers(root: Path) -> dict[str, object]:
    value = json.loads((root / "packaging/linux/providers.json").read_text())
    providers = value.get("providers") if isinstance(value, dict) else None
    if (
        not isinstance(value, dict)
        or set(value) != {"schema", "architecture", "glibc_minimum", "providers"}
        or value.get("schema") != 1
        or value.get("architecture") != "x86_64"
        or value.get("glibc_minimum") != ".".join(str(part) for part in GLIBC_BASELINE)
        or not isinstance(providers, dict)
        or set(providers) != set(PROVIDER_CONTRACT)
    ):
        raise VerificationError("invalid provider fixture")
    for name, (artifact, architecture) in PROVIDER_CONTRACT.items():
        provider = providers[name]
        dependencies = (
            provider.get("dependencies") if isinstance(provider, dict) else None
        )
        if (
            not isinstance(provider, dict)
            or set(provider) != {"artifact", "architecture", "dependencies"}
            or provider.get("artifact") != artifact
            or provider.get("architecture") != architecture
            or not isinstance(dependencies, list)
            or not dependencies
            or any(
                not isinstance(item, str)
                or not item
                or item != item.strip()
                or len(item) > 128
                or any(
                    ord(character) < 0x20 or ord(character) > 0x7E for character in item
                )
                for item in dependencies
            )
            or len(set(dependencies)) != len(dependencies)
        ):
            raise VerificationError(f"invalid {name} provider fixture")
    return providers


def _verify_deb(
    path: Path, provider: dict[str, object], purge_source: bytes
) -> VerifiedPackage:
    members = _ar_members(path)
    if set(members) != {"debian-binary", "control.tar.gz", "data.tar.gz"}:
        raise VerificationError("Debian package has the wrong ar members")
    if members["debian-binary"] != b"2.0\n":
        raise VerificationError("Debian package has the wrong format version")
    controls, control_directories = _tar_files(members["control.tar.gz"], "r:gz")
    required_controls = {"control", "md5sums", "postinst", "prerm", "postrm"}
    if set(controls) != required_controls or control_directories:
        raise VerificationError("Debian package has the wrong control file set")
    for name, item in controls.items():
        expected_mode = 0o755 if name in {"postinst", "prerm", "postrm"} else 0o644
        if item.mode != expected_mode or item.uid != 0 or item.gid != 0:
            raise VerificationError(f"unsafe Debian control metadata at {name}")
    fields = _parse_control(controls["control"].contents)
    if fields.get("Package") != "ds5bridge" or fields.get("Architecture") != "amd64":
        raise VerificationError("Debian package identity mismatch")
    raw_version = fields.get("Version")
    if not isinstance(raw_version, str):
        raise VerificationError("Debian package lacks a version")
    version, release = _split_version_release(raw_version, "Debian")
    dependencies = provider.get("dependencies")
    if not isinstance(dependencies, list) or fields.get("Depends") != ", ".join(
        dependencies
    ):
        raise VerificationError("Debian dependencies differ from the provider fixture")
    scripts = {
        name: controls[name].contents for name in ("postinst", "prerm", "postrm")
    }
    if any(
        not script.startswith(b"#!/bin/sh\nset -eu\n") for script in scripts.values()
    ):
        raise VerificationError("Debian package scripts do not fail closed")
    if b'[ -z "${2:-}" ]' not in scripts["postinst"]:
        raise VerificationError("Debian upgrade would change service enablement")
    _verify_scripts(
        scripts,
        hashlib.sha256(purge_source).hexdigest(),
    )
    payload, directories = _tar_files(members["data.tar.gz"], "r:gz")
    if directories != EXPECTED_DIRECTORIES:
        raise VerificationError("Debian package has the wrong directory set")
    _verify_md5sums(controls["md5sums"].contents, payload)
    return VerifiedPackage(version, release, _verify_payload(payload, purge_source))


def _decompress_zstd(path: Path) -> bytes:
    zstd = shutil.which("zstd")
    if zstd is None:
        raise VerificationError("zstd is required to verify the Arch package")
    completed = subprocess.run(
        [zstd, "--quiet", "--decompress", "--stdout", str(path)],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        check=False,
    )
    if completed.returncode != 0:
        detail = completed.stderr.decode("utf-8", "replace").strip()
        raise VerificationError(f"cannot decompress Arch package: {detail}")
    return completed.stdout


def _pkginfo_values(contents: bytes) -> dict[str, list[str]]:
    result: dict[str, list[str]] = {}
    for line in contents.decode("utf-8").splitlines():
        if not line:
            continue
        if " = " not in line:
            raise VerificationError("invalid .PKGINFO line")
        key, value = line.split(" = ", 1)
        result.setdefault(key, []).append(value)
    return result


def _verify_arch(
    path: Path, provider: dict[str, object], purge_source: bytes
) -> VerifiedPackage:
    files, directories = _tar_files(_decompress_zstd(path), "r:")
    metadata_names = {".PKGINFO", ".INSTALL"}
    if not metadata_names.issubset(files):
        raise VerificationError("Arch package lacks .PKGINFO or .INSTALL")
    metadata = {name: files.pop(name) for name in metadata_names}
    if any(
        item.mode != 0o644 or item.uid != 0 or item.gid != 0
        for item in metadata.values()
    ):
        raise VerificationError("Arch package has unsafe metadata files")
    pkginfo = _pkginfo_values(metadata[".PKGINFO"].contents)
    install = metadata[".INSTALL"].contents
    if pkginfo.get("pkgname") != ["ds5bridge"] or pkginfo.get("arch") != ["x86_64"]:
        raise VerificationError("Arch package identity mismatch")
    raw_versions = pkginfo.get("pkgver")
    if not isinstance(raw_versions, list) or len(raw_versions) != 1:
        raise VerificationError("Arch package lacks one version")
    version, release = _split_version_release(raw_versions[0], "Arch")
    dependencies = provider.get("dependencies")
    if not isinstance(dependencies, list) or pkginfo.get("depend") != dependencies:
        raise VerificationError("Arch dependencies differ from the provider fixture")
    if b"|| return 1" not in install or b"post_upgrade()" not in install:
        raise VerificationError(
            "Arch package scripts do not preserve failures or upgrades"
        )
    _verify_scripts({".INSTALL": install}, hashlib.sha256(purge_source).hexdigest())
    if directories != EXPECTED_DIRECTORIES:
        raise VerificationError("Arch package has the wrong directory set")
    return VerifiedPackage(version, release, _verify_payload(files, purge_source))


def _run(arguments: list[str]) -> str:
    completed = subprocess.run(
        arguments,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        check=False,
    )
    if completed.returncode != 0:
        detail = completed.stderr.decode("utf-8", "replace").strip()
        raise VerificationError(f"command failed ({' '.join(arguments)}): {detail}")
    return completed.stdout.decode("utf-8", "replace")


def _rpm_payload(path: Path) -> dict[str, ArchiveFile]:
    bsdtar = shutil.which("bsdtar")
    if bsdtar is None:
        raise VerificationError("bsdtar is required to inspect RPM payload contents")
    with tempfile.TemporaryDirectory(prefix="ds5bridge-rpm-verify-") as temporary:
        completed = subprocess.run(
            [bsdtar, "-xf", str(path), "-C", temporary],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
            check=False,
        )
        if completed.returncode != 0:
            rpm2cpio = shutil.which("rpm2cpio")
            if rpm2cpio is None:
                detail = completed.stderr.decode("utf-8", "replace").strip()
                raise VerificationError(f"cannot extract RPM payload: {detail}")
            converter = subprocess.Popen(
                [rpm2cpio, str(path)],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
            )
            assert converter.stdout is not None
            extractor = subprocess.run(
                [bsdtar, "-xf", "-", "-C", temporary],
                stdin=converter.stdout,
                capture_output=True,
                env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
                check=False,
            )
            converter.stdout.close()
            converter_stderr = converter.communicate()[1]
            if converter.returncode != 0 or extractor.returncode != 0:
                detail = (
                    (converter_stderr + b"\n" + extractor.stderr)
                    .decode("utf-8", "replace")
                    .strip()
                )
                raise VerificationError(f"cannot extract RPM payload: {detail}")
        result: dict[str, ArchiveFile] = {}
        root = Path(temporary)
        for name, expected_mode in EXPECTED_FILES.items():
            file_path = root / name
            if not file_path.is_file() or file_path.is_symlink():
                raise VerificationError(f"RPM payload is missing {name}")
            result[name] = ArchiveFile(file_path.read_bytes(), expected_mode, 0, 0)
        return result


def _verify_rpm(
    path: Path, provider: dict[str, object], purge_source: bytes
) -> VerifiedPackage:
    rpm = shutil.which("rpm")
    if rpm is None:
        raise VerificationError("rpm is required to verify the RPM package")
    identity = _run(
        [rpm, "-qp", "--qf", "%{NAME}\t%{VERSION}\t%{RELEASE}\t%{ARCH}\n", str(path)]
    )
    fields = identity.strip().split("\t")
    if len(fields) != 4 or fields[0] != "ds5bridge" or fields[3] != "x86_64":
        raise VerificationError("RPM package identity mismatch")
    version, release = fields[1], fields[2]
    if (
        not version
        or not release.isascii()
        or not release.isdigit()
        or int(release) <= 0
    ):
        raise VerificationError("RPM package has an invalid version or release")
    metadata = _run(
        [
            rpm,
            "-qp",
            "--qf",
            "[%{FILENAMES}\t%{FILEMODES}\t%{FILEUSERNAME}\t%{FILEGROUPNAME}\\n]",
            str(path),
        ]
    )
    actual_files: set[str] = set()
    for line in metadata.splitlines():
        name, raw_mode, user, group = line.split("\t")
        relative = name.lstrip("/")
        mode = int(raw_mode)
        if stat.S_ISDIR(mode):
            if relative != "usr/lib/ds5bridge" or user != "root" or group != "root":
                raise VerificationError(f"unexpected RPM-owned directory {name}")
            continue
        if relative not in EXPECTED_FILES:
            raise VerificationError(f"unexpected RPM payload file {name}")
        if (
            mode & 0o777 != EXPECTED_FILES[relative]
            or user != "root"
            or group != "root"
        ):
            raise VerificationError(f"unsafe RPM file metadata at {name}")
        actual_files.add(relative)
    if actual_files != set(EXPECTED_FILES):
        raise VerificationError("RPM file query does not match the exact payload")
    dependencies = set(_run([rpm, "-qp", "--requires", str(path)]).splitlines())
    configured = provider.get("dependencies")
    if not isinstance(configured, list):
        raise VerificationError("invalid Fedora dependency fixture")
    for dependency in configured:
        if str(dependency) not in dependencies:
            raise VerificationError(f"RPM is missing declared dependency {dependency}")
    scripts = _run([rpm, "-qp", "--scripts", str(path)])
    if 'if [ "$1" -eq 1 ]; then' not in scripts or "|| exit 1" not in scripts:
        raise VerificationError(
            "RPM scripts do not preserve failures or upgrade enablement"
        )
    _verify_scripts({"rpm": scripts.encode()}, hashlib.sha256(purge_source).hexdigest())
    return VerifiedPackage(
        version,
        release,
        _verify_payload(_rpm_payload(path), purge_source),
    )


def _verify_index(
    directory: Path,
    packages: dict[str, tuple[str, Path, VerifiedPackage]],
) -> None:
    index = json.loads((directory / "packages.json").read_text())
    source_revision = _run(
        ["git", "-C", str(repository_root()), "rev-parse", "HEAD"]
    ).strip()
    identities = {
        (item.version, item.release) for _format, _path, item in packages.values()
    }
    if len(identities) != 1:
        raise VerificationError("package formats disagree on version or release")
    version, release = identities.pop()
    if (
        not isinstance(index, dict)
        or set(index)
        != {
            "architecture",
            "artifacts",
            "contains_kernel_modules",
            "package",
            "release",
            "schema",
            "source_revision",
            "version",
        }
        or index.get("schema") != 1
        or index.get("package") != "ds5bridge"
        or index.get("version") != version
        or index.get("release") != int(release)
        or index.get("architecture") != "x86_64"
        or index.get("contains_kernel_modules") is not False
        or not isinstance(index.get("source_revision"), str)
        or re.fullmatch(r"[0-9a-f]{40}", index["source_revision"]) is None
        or index["source_revision"] != source_revision
        or not isinstance(index.get("artifacts"), list)
        or len(index["artifacts"]) != len(packages)
    ):
        raise VerificationError("ordinary package index has an invalid contract")
    expected_names = {
        "debian": f"ds5bridge_{version}-{release}_amd64.deb",
        "fedora": f"ds5bridge-{version}-{release}.x86_64.rpm",
        "arch": f"ds5bridge-{version}-{release}-x86_64.pkg.tar.zst",
    }
    entries: dict[str, dict[str, object]] = {}
    for entry in index["artifacts"]:
        if (
            not isinstance(entry, dict)
            or set(entry) != {"file", "format", "provider", "sha256", "size"}
            or not isinstance(entry.get("file"), str)
            or entry["file"] in entries
        ):
            raise VerificationError(
                "ordinary package index has an invalid artifact entry"
            )
        entries[entry["file"]] = entry
    if set(entries) != set(expected_names.values()):
        raise VerificationError("ordinary package index has the wrong artifact set")
    checksum_lines = (directory / "SHA256SUMS").read_text().splitlines()
    checksums: dict[str, str] = {}
    for line in checksum_lines:
        match = re.fullmatch(r"([0-9a-f]{64})  ([^/]+)", line)
        if match is None:
            raise VerificationError("ordinary package checksum file is malformed")
        digest, name = match.groups()
        if name in checksums:
            raise VerificationError("ordinary package checksum file has a duplicate")
        checksums[name] = digest
    if set(checksums) != set(expected_names.values()):
        raise VerificationError(
            "ordinary package checksum file has the wrong artifact set"
        )
    for provider, (artifact_format, path, _verified) in packages.items():
        if path.name != expected_names[provider]:
            raise VerificationError(
                f"unexpected {provider} package filename {path.name}"
            )
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        entry = entries[path.name]
        if (
            entry.get("provider") != provider
            or entry.get("format") != artifact_format
            or entry.get("sha256") != digest
            or entry.get("size") != path.stat().st_size
            or checksums.get(path.name) != digest
        ):
            raise VerificationError(f"ordinary package index mismatch for {path.name}")


def verify(directory: Path) -> None:
    root = repository_root()
    purge_source = (
        root / "ui/decky/py_modules/ds5bridge_backend/purge.py"
    ).read_bytes()
    providers = _providers(root)
    debs = sorted(directory.glob("ds5bridge_*_amd64.deb"))
    rpms = sorted(directory.glob("ds5bridge-*.x86_64.rpm"))
    arches = sorted(directory.glob("ds5bridge-*-x86_64.pkg.tar.zst"))
    if len(debs) != 1 or len(rpms) != 1 or len(arches) != 1:
        raise VerificationError("expected exactly one deb, rpm and Arch package")
    packages = {
        "debian": (
            "deb",
            debs[0],
            _verify_deb(debs[0], providers["debian"], purge_source),
        ),
        "fedora": (
            "rpm",
            rpms[0],
            _verify_rpm(rpms[0], providers["fedora"], purge_source),
        ),
        "arch": (
            "pkg.tar.zst",
            arches[0],
            _verify_arch(arches[0], providers["arch"], purge_source),
        ),
    }
    verified = [item for _format, _path, item in packages.values()]
    if not all(value.digests == verified[0].digests for value in verified[1:]):
        raise VerificationError("deb/rpm/Arch payload bytes are not identical")
    _verify_index(directory, packages)


def main(arguments: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    options = parser.parse_args(arguments)
    try:
        verify(options.directory)
        print(f"verified ordinary Linux packages in {options.directory}")
        return 0
    except (OSError, VerificationError, json.JSONDecodeError) as error:
        print(f"ordinary package verification failed: {error}", file=os.sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
