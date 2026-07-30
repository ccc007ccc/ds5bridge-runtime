#!/usr/bin/python3
"""Build ordinary x86_64 Linux packages from verified userspace outputs.

The three formats share one exact payload and one maintainer-script contract.
Installation enables the daemon for a later boot but never starts/restarts a
service or loads a module. Final removal stops/disables only ds5bridge.service
and retains `/var/lib/ds5bridge`. Debian's native purge and the explicit purge
request used by RPM/Arch embed the exact schema-aware helper shipped in the
payload, so the helper remains available after package-owned files disappear.
"""

from __future__ import annotations

import argparse
import base64
import gzip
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
import tomllib
from dataclasses import dataclass
from pathlib import Path

PACKAGE = "ds5bridge"
RELEASE = "1"
DESCRIPTION = "DualSense Bluetooth-to-USB bridge"
HOMEPAGE = "https://github.com/ccc007ccc/ds5bridge"
MAINTAINER = "DS5Bridge maintainers <noreply@ds5bridge.org>"
PURGE_MARKER = "/var/lib/ds5bridge/.purge-request"
GLIBC_BASELINE = (2, 39)
GLIBC_VERSION = re.compile(rb"GLIBC_([0-9]+)\.([0-9]+)")
PROVIDER_CONTRACT = {
    "debian": ("deb", "amd64"),
    "fedora": ("rpm", "x86_64"),
    "arch": ("pkg.tar.zst", "x86_64"),
}


class PackageError(RuntimeError):
    """A source, tool or generated package violates the package contract."""


@dataclass(frozen=True)
class PayloadFile:
    source: Path
    destination: str
    mode: int
    elf: bool = False


def repository_root() -> Path:
    return Path(__file__).resolve().parents[2]


def _read_version(root: Path) -> str:
    try:
        control = tomllib.loads((root / "crates/ds5-control/Cargo.toml").read_text())
        desktop = tomllib.loads((root / "ui/desktop/src-tauri/Cargo.toml").read_text())
        desktop_package = json.loads((root / "ui/desktop/package.json").read_text())
        tauri = json.loads((root / "ui/desktop/src-tauri/tauri.conf.json").read_text())
        versions = {
            "daemon": control["package"]["version"],
            "desktop crate": desktop["package"]["version"],
            "desktop package": desktop_package["version"],
            "Tauri configuration": tauri["version"],
        }
    except (
        OSError,
        KeyError,
        TypeError,
        json.JSONDecodeError,
        tomllib.TOMLDecodeError,
    ) as error:
        raise PackageError(f"cannot read ordinary package versions: {error}") from error
    if (
        any(not isinstance(value, str) for value in versions.values())
        or len(set(versions.values())) != 1
    ):
        detail = ", ".join(f"{name}={value}" for name, value in versions.items())
        raise PackageError(f"ordinary package versions do not match: {detail}")
    version = next(iter(versions.values()))
    if re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version) is None:
        raise PackageError(f"ordinary package version is not release-safe: {version}")
    return version


def _read_providers(root: Path) -> dict[str, object]:
    path = root / "packaging/linux/providers.json"
    try:
        value = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as error:
        raise PackageError(f"cannot parse {path}: {error}") from error
    if (
        not isinstance(value, dict)
        or set(value) != {"schema", "architecture", "glibc_minimum", "providers"}
        or value["schema"] != 1
        or value["architecture"] != "x86_64"
        or value["glibc_minimum"] != ".".join(str(part) for part in GLIBC_BASELINE)
        or not isinstance(value["providers"], dict)
        or set(value["providers"]) != set(PROVIDER_CONTRACT)
    ):
        raise PackageError("unsupported ordinary-package provider schema")
    for name, (artifact, architecture) in PROVIDER_CONTRACT.items():
        provider = value["providers"][name]
        if (
            not isinstance(provider, dict)
            or set(provider) != {"artifact", "architecture", "dependencies"}
            or provider["artifact"] != artifact
            or provider["architecture"] != architecture
            or not isinstance(provider["dependencies"], list)
            or not provider["dependencies"]
        ):
            raise PackageError(f"invalid {name} provider fixture")
        dependencies = provider["dependencies"]
        if any(
            not isinstance(dependency, str)
            or not dependency
            or dependency != dependency.strip()
            or len(dependency) > 128
            or any(
                ord(character) < 0x20 or ord(character) > 0x7E
                for character in dependency
            )
            for dependency in dependencies
        ) or len(set(dependencies)) != len(dependencies):
            raise PackageError(f"unsafe {name} dependency fixture")
    return value


def _payload_files(
    root: Path, release_dir: Path, desktop_binary: Path
) -> tuple[PayloadFile, ...]:
    return (
        PayloadFile(release_dir / "ds5bridged", "/usr/bin/ds5bridged", 0o755, True),
        PayloadFile(desktop_binary, "/usr/bin/ds5bridge", 0o755, True),
        PayloadFile(
            root / "ui/decky/py_modules/ds5bridge_backend/purge.py",
            "/usr/bin/ds5bridge-purge",
            0o755,
        ),
        PayloadFile(
            release_dir / "libds5_uhid_hook.so",
            "/usr/lib/ds5bridge/libds5_uhid_hook.so",
            0o644,
            True,
        ),
        PayloadFile(
            root / "packaging/linux/systemd/ds5bridge.service",
            "/usr/lib/systemd/system/ds5bridge.service",
            0o644,
        ),
        PayloadFile(
            root / "packaging/linux/systemd/bluetooth.service.d/50-ds5bridge-hook.conf",
            "/usr/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf",
            0o644,
        ),
        PayloadFile(
            root / "packaging/udev/61-ds5bridge-internal-audio.rules",
            "/usr/lib/udev/rules.d/61-ds5bridge-internal-audio.rules",
            0o644,
        ),
        PayloadFile(
            root / "packaging/wireplumber/90-ds5bridge-usb-audio.conf",
            "/usr/share/wireplumber/wireplumber.conf.d/90-ds5bridge-usb-audio.conf",
            0o644,
        ),
        PayloadFile(
            root / "packaging/linux/org.ds5bridge.desktop.desktop",
            "/usr/share/applications/org.ds5bridge.desktop.desktop",
            0o644,
        ),
        PayloadFile(
            root / "ui/desktop/src-tauri/icons/icon.png",
            "/usr/share/icons/hicolor/64x64/apps/org.ds5bridge.desktop.png",
            0o644,
        ),
        PayloadFile(root / "LICENSE", "/usr/share/licenses/ds5bridge/LICENSE", 0o644),
    )


def _validate_elf(path: Path, contents: bytes) -> None:
    if (
        len(contents) < 20
        or contents[:4] != b"\x7fELF"
        or contents[4] != 2
        or contents[5] != 1
        or int.from_bytes(contents[18:20], "little") != 62
    ):
        raise PackageError(f"package source is not x86_64 ELF64: {path}")
    glibc_versions = {
        (int(major), int(minor)) for major, minor in GLIBC_VERSION.findall(contents)
    }
    if not glibc_versions:
        raise PackageError(f"package source has no inspectable glibc ABI: {path}")
    required = max(glibc_versions)
    if required > GLIBC_BASELINE:
        version = ".".join(str(part) for part in required)
        baseline = ".".join(str(part) for part in GLIBC_BASELINE)
        raise PackageError(
            f"package source requires GLIBC_{version}, newer than declared {baseline}: {path}"
        )


def _load_payload(files: tuple[PayloadFile, ...]) -> dict[str, tuple[bytes, int]]:
    payload: dict[str, tuple[bytes, int]] = {}
    for item in files:
        try:
            metadata = item.source.lstat()
        except OSError as error:
            raise PackageError(
                f"cannot inspect package source {item.source}: {error}"
            ) from error
        if (
            not stat.S_ISREG(metadata.st_mode)
            or stat.S_ISLNK(metadata.st_mode)
            or metadata.st_size <= 0
        ):
            raise PackageError(
                f"package source must be one non-empty regular file: {item.source}"
            )
        if ".ko" in Path(item.destination).name:
            raise PackageError(
                f"ordinary Linux packages must never contain modules: {item.destination}"
            )
        contents = item.source.read_bytes()
        if item.elf:
            _validate_elf(item.source, contents)
        if item.destination in payload:
            raise PackageError(f"duplicate package destination {item.destination}")
        payload[item.destination] = (contents, item.mode)
    expected = {
        "/usr/bin/ds5bridge",
        "/usr/bin/ds5bridge-purge",
        "/usr/bin/ds5bridged",
        "/usr/lib/ds5bridge/libds5_uhid_hook.so",
        "/usr/lib/systemd/system/ds5bridge.service",
        "/usr/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf",
        "/usr/lib/udev/rules.d/61-ds5bridge-internal-audio.rules",
        "/usr/share/applications/org.ds5bridge.desktop.desktop",
        "/usr/share/icons/hicolor/64x64/apps/org.ds5bridge.desktop.png",
        "/usr/share/licenses/ds5bridge/LICENSE",
        "/usr/share/wireplumber/wireplumber.conf.d/90-ds5bridge-usb-audio.conf",
    }
    if set(payload) != expected:
        raise PackageError(
            "ordinary Linux payload does not match its exact file contract"
        )
    service = payload["/usr/lib/systemd/system/ds5bridge.service"][0]
    dropin = payload[
        "/usr/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf"
    ][0]
    if (
        b"ExecStart=/usr/bin/ds5bridged --quiet" not in service
        or b"/var/lib/ds5bridge/current" in service
        or b"LD_PRELOAD=/usr/lib/ds5bridge/libds5_uhid_hook.so" not in dropin
    ):
        raise PackageError("ordinary Linux systemd assets contain Decky paths")
    return payload


def _parent_directories(paths: list[str]) -> list[str]:
    directories: set[str] = set()
    for value in paths:
        parent = Path(value.lstrip("/")).parent
        while parent != Path("."):
            directories.add(parent.as_posix())
            parent = parent.parent
    return sorted(directories, key=lambda item: (item.count("/"), item))


def _tar_bytes(
    files: dict[str, tuple[bytes, int]],
    epoch: int,
    *,
    gzip_compressed: bool,
) -> bytes:
    output = io.BytesIO()

    def populate(archive: tarfile.TarFile) -> None:
        names = list(files)
        for directory in _parent_directories(names):
            info = tarfile.TarInfo(directory)
            info.type = tarfile.DIRTYPE
            info.mode = 0o755
            info.uid = 0
            info.gid = 0
            info.uname = "root"
            info.gname = "root"
            info.mtime = epoch
            archive.addfile(info)
        for name in sorted(files):
            contents, mode = files[name]
            info = tarfile.TarInfo(name.lstrip("/"))
            info.size = len(contents)
            info.mode = mode
            info.uid = 0
            info.gid = 0
            info.uname = "root"
            info.gname = "root"
            info.mtime = epoch
            archive.addfile(info, io.BytesIO(contents))

    if gzip_compressed:
        with (
            gzip.GzipFile(
                fileobj=output, mode="wb", filename="", mtime=epoch
            ) as compressed,
            tarfile.open(
                fileobj=compressed, mode="w", format=tarfile.GNU_FORMAT
            ) as archive,
        ):
            populate(archive)
    else:
        with tarfile.open(
            fileobj=output, mode="w", format=tarfile.GNU_FORMAT
        ) as archive:
            populate(archive)
    return output.getvalue()


def _embedded_purge(purge_source: bytes) -> str:
    digest = hashlib.sha256(purge_source).hexdigest()
    encoded = base64.b64encode(purge_source).decode("ascii")
    wrapped = "\n".join(
        encoded[index : index + 4096] for index in range(0, len(encoded), 4096)
    )
    return f"""# purge-source-sha256: {digest}
/usr/bin/python3 - <<'DS5BRIDGE_SCHEMA_PURGE'
import base64

source = base64.b64decode(b\"\"\"{wrapped}\"\"\")
namespace = {{"__name__": "ds5bridge_embedded_purge"}}
exec(compile(source, "ds5bridge-purge", "exec"), namespace)
raise SystemExit(namespace["main"](["--purge"]))
DS5BRIDGE_SCHEMA_PURGE
"""


def _failure_suffix(on_failure: str | None) -> str:
    if on_failure is None:
        return ""
    if on_failure not in {"exit 1", "return 1"}:
        raise PackageError("invalid package-script failure policy")
    return f" || {on_failure}"


def _post_install_script(on_failure: str | None = None) -> str:
    suffix = _failure_suffix(on_failure)
    return f"""if [ -d /run/systemd/system ]; then
    /usr/bin/systemctl daemon-reload{suffix}
    /usr/bin/systemctl enable ds5bridge.service{suffix}
fi
"""


def _pre_remove_script(on_failure: str | None = None) -> str:
    suffix = _failure_suffix(on_failure)
    return f"""if [ -d /run/systemd/system ]; then
    /usr/bin/systemctl stop ds5bridge.service{suffix}
    /usr/bin/systemctl disable ds5bridge.service{suffix}
fi
"""


def _daemon_reload_script(on_failure: str | None = None) -> str:
    suffix = _failure_suffix(on_failure)
    return f"""if [ -d /run/systemd/system ]; then
    /usr/bin/systemctl daemon-reload{suffix}
fi
"""


def _deb_scripts(purge_source: bytes) -> dict[str, tuple[bytes, int]]:
    postinst = f"""#!/bin/sh
set -eu
if [ "${{1:-}}" = configure ]; then
    if [ -z "${{2:-}}" ]; then
{_post_install_script()}    else
{_daemon_reload_script()}    fi
fi
exit 0
"""
    prerm = f"""#!/bin/sh
set -eu
if [ "${{1:-}}" = remove ]; then
{_pre_remove_script()}fi
exit 0
"""
    postrm = f"""#!/bin/sh
set -eu
case "${{1:-}}" in
    remove|purge)
{_daemon_reload_script()}        ;;
esac
if [ "${{1:-}}" = purge ] || {{ [ "${{1:-}}" = remove ] && [ -e {PURGE_MARKER} ]; }}; then
{_embedded_purge(purge_source)}fi
exit 0
"""
    return {
        "postinst": (postinst.encode(), 0o755),
        "prerm": (prerm.encode(), 0o755),
        "postrm": (postrm.encode(), 0o755),
    }


def _write_ar(path: Path, members: list[tuple[str, bytes]], epoch: int) -> None:
    with path.open("wb") as output:
        output.write(b"!<arch>\n")
        for name, contents in members:
            encoded_name = f"{name}/".encode("ascii")
            if len(encoded_name) > 16:
                raise PackageError(f"deb ar member name is too long: {name}")
            header = b"".join(
                (
                    encoded_name.ljust(16, b" "),
                    str(epoch).encode("ascii").ljust(12, b" "),
                    b"0".ljust(6, b" "),
                    b"0".ljust(6, b" "),
                    b"100644".ljust(8, b" "),
                    str(len(contents)).encode("ascii").ljust(10, b" "),
                    b"`\n",
                )
            )
            if len(header) != 60:
                raise PackageError("internal deb ar header size mismatch")
            output.write(header)
            output.write(contents)
            if len(contents) % 2:
                output.write(b"\n")


def _build_deb(
    output: Path,
    payload: dict[str, tuple[bytes, int]],
    provider: dict[str, object],
    version: str,
    epoch: int,
    purge_source: bytes,
) -> None:
    installed_size = (
        sum(len(contents) for contents, _mode in payload.values()) + 1023
    ) // 1024
    dependencies = provider["dependencies"]
    assert isinstance(dependencies, list)
    control = f"""Package: {PACKAGE}
Version: {version}-{RELEASE}
Architecture: {provider["architecture"]}
Maintainer: {MAINTAINER}
Installed-Size: {installed_size}
Depends: {", ".join(str(item) for item in dependencies)}
Section: utils
Priority: optional
Homepage: {HOMEPAGE}
Description: {DESCRIPTION}
 Bridges a Bluetooth DualSense as a native wired USB composite device.
 Kernel modules are acquired separately for the exact running kernel.
"""
    md5sums = "".join(
        f"{hashlib.md5(contents, usedforsecurity=False).hexdigest()}  {path.lstrip('/')}\n"
        for path, (contents, _mode) in sorted(payload.items())
    )
    control_files: dict[str, tuple[bytes, int]] = {
        "control": (control.encode(), 0o644),
        "md5sums": (md5sums.encode(), 0o644),
        **_deb_scripts(purge_source),
    }
    control_tar = _tar_bytes(control_files, epoch, gzip_compressed=True)
    data_tar = _tar_bytes(payload, epoch, gzip_compressed=True)
    _write_ar(
        output,
        [
            ("debian-binary", b"2.0\n"),
            ("control.tar.gz", control_tar),
            ("data.tar.gz", data_tar),
        ],
        epoch,
    )


def _arch_install_script(purge_source: bytes) -> str:
    return f"""post_install() {{
{_post_install_script("return 1")}}}

post_upgrade() {{
{_daemon_reload_script("return 1")}}}

pre_remove() {{
{_pre_remove_script("return 1")}}}

post_remove() {{
{_daemon_reload_script("return 1")}    if [ -e {PURGE_MARKER} ]; then
{_embedded_purge(purge_source)}    fi
}}
"""


def _build_arch(
    output: Path,
    payload: dict[str, tuple[bytes, int]],
    provider: dict[str, object],
    version: str,
    epoch: int,
    purge_source: bytes,
) -> None:
    dependencies = provider["dependencies"]
    assert isinstance(dependencies, list)
    size = sum(len(contents) for contents, _mode in payload.values())
    pkginfo = "\n".join(
        [
            f"pkgname = {PACKAGE}",
            f"pkgbase = {PACKAGE}",
            f"pkgver = {version}-{RELEASE}",
            f"pkgdesc = {DESCRIPTION}",
            f"url = {HOMEPAGE}",
            f"builddate = {epoch}",
            f"packager = {MAINTAINER}",
            f"size = {size}",
            f"arch = {provider['architecture']}",
            "license = MIT",
            *(f"depend = {item}" for item in dependencies),
            "",
        ]
    )
    archive_files = {
        ".PKGINFO": (pkginfo.encode(), 0o644),
        ".INSTALL": (_arch_install_script(purge_source).encode(), 0o644),
        **payload,
    }
    uncompressed = _tar_bytes(archive_files, epoch, gzip_compressed=False)
    with tempfile.TemporaryDirectory(prefix="ds5bridge-arch-") as temporary:
        source = Path(temporary) / "package.tar"
        source.write_bytes(uncompressed)
        zstd = shutil.which("zstd")
        if zstd is None:
            raise PackageError("zstd is required to build the Arch package")
        completed = subprocess.run(
            [
                zstd,
                "--quiet",
                "--threads=1",
                "-19",
                "--force",
                str(source),
                "-o",
                str(output),
            ],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
            check=False,
        )
        if completed.returncode != 0:
            detail = completed.stderr.decode("utf-8", "replace").strip()
            raise PackageError(f"zstd failed: {detail}")


def _stage_payload(root: Path, payload: dict[str, tuple[bytes, int]]) -> None:
    for destination, (contents, mode) in payload.items():
        path = root / destination.lstrip("/")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents)
        path.chmod(mode)


def _rpm_spec(provider: dict[str, object], version: str, purge_source: bytes) -> str:
    dependencies = provider["dependencies"]
    assert isinstance(dependencies, list)
    requires = "\n".join(f"Requires: {dependency}" for dependency in dependencies)
    postun = f"""if [ "$1" -eq 0 ]; then
{_daemon_reload_script("exit 1")}    if [ -e {PURGE_MARKER} ]; then
{_embedded_purge(purge_source)}    fi
fi
"""
    return f"""%global debug_package %{{nil}}
%global __os_install_post %{{nil}}
Name: {PACKAGE}
Version: {version}
Release: {RELEASE}
Summary: {DESCRIPTION}
License: MIT
URL: {HOMEPAGE}
BuildArch: {provider["architecture"]}
Source0: payload.tar.gz
{requires}

%description
Bridges a Bluetooth DualSense as a native wired USB composite device.
Kernel modules are acquired separately for the exact running kernel.

%prep

%build

%install
mkdir -p %{{buildroot}}
tar -xzf %{{SOURCE0}} -C %{{buildroot}}
touch -d "@${{SOURCE_DATE_EPOCH}}" %{{buildroot}}/usr/lib/ds5bridge

%post
if [ "$1" -eq 1 ]; then
{_post_install_script("exit 1")}else
{_daemon_reload_script("exit 1")}fi
%preun
if [ "$1" -eq 0 ]; then
{_pre_remove_script("exit 1")}fi

%postun
{postun}
%files
%defattr(-,root,root,-)
%attr(0755,root,root) /usr/bin/ds5bridge
%attr(0755,root,root) /usr/bin/ds5bridge-purge
%attr(0755,root,root) /usr/bin/ds5bridged
%dir %attr(0755,root,root) /usr/lib/ds5bridge
%attr(0644,root,root) /usr/lib/ds5bridge/libds5_uhid_hook.so
%attr(0644,root,root) /usr/lib/systemd/system/ds5bridge.service
%attr(0644,root,root) /usr/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf
%attr(0644,root,root) /usr/lib/udev/rules.d/61-ds5bridge-internal-audio.rules
%attr(0644,root,root) /usr/share/applications/org.ds5bridge.desktop.desktop
%attr(0644,root,root) /usr/share/icons/hicolor/64x64/apps/org.ds5bridge.desktop.png
%license /usr/share/licenses/ds5bridge/LICENSE
%attr(0644,root,root) /usr/share/wireplumber/wireplumber.conf.d/90-ds5bridge-usb-audio.conf

%changelog
* Thu Jul 30 2026 DS5Bridge maintainers <noreply@ds5bridge.org> - {version}-{RELEASE}
- Initial ordinary Linux package contract.
"""


def _build_rpm(
    output: Path,
    payload: dict[str, tuple[bytes, int]],
    provider: dict[str, object],
    version: str,
    epoch: int,
    purge_source: bytes,
) -> None:
    rpmbuild = shutil.which("rpmbuild")
    if rpmbuild is None:
        raise PackageError("rpmbuild is required to build the RPM package")
    with tempfile.TemporaryDirectory(prefix="ds5bridge-rpm-") as temporary:
        top = Path(temporary)
        for name in ("BUILD", "BUILDROOT", "RPMS", "SOURCES", "SPECS", "SRPMS"):
            (top / name).mkdir()
        source = _tar_bytes(payload, epoch, gzip_compressed=True)
        (top / "SOURCES/payload.tar.gz").write_bytes(source)
        spec = top / "SPECS/ds5bridge.spec"
        spec.write_text(_rpm_spec(provider, version, purge_source))
        completed = subprocess.run(
            [
                rpmbuild,
                "--define",
                f"_topdir {top}",
                "--define",
                "_build_id_links none",
                "--define",
                "_buildhost ds5bridge.invalid",
                "--define",
                "use_source_date_epoch_as_buildtime 1",
                "-bb",
                str(spec),
            ],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            env={
                "PATH": "/usr/bin:/bin",
                "LC_ALL": "C",
                "SOURCE_DATE_EPOCH": str(epoch),
            },
            check=False,
        )
        if completed.returncode != 0:
            detail = completed.stderr.decode("utf-8", "replace").strip()
            raise PackageError(f"rpmbuild failed: {detail}")
        candidates = sorted((top / "RPMS").rglob("*.rpm"))
        if len(candidates) != 1:
            raise PackageError(f"rpmbuild produced {len(candidates)} binary packages")
        shutil.copyfile(candidates[0], output)


def _git_revision(root: Path) -> str:
    completed = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=root,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        check=False,
    )
    if completed.returncode != 0:
        raise PackageError("cannot resolve source revision")
    revision = completed.stdout.decode("ascii", "strict").strip()
    if len(revision) != 40 or any(
        character not in "0123456789abcdef" for character in revision
    ):
        raise PackageError("source revision is not a complete lowercase Git hash")
    return revision


def _write_index(
    output_dir: Path,
    artifacts: list[tuple[str, str, Path]],
    version: str,
    revision: str,
) -> None:
    entries = []
    checksum_lines = []
    for provider, artifact_format, path in sorted(
        artifacts, key=lambda item: item[2].name
    ):
        contents = path.read_bytes()
        digest = hashlib.sha256(contents).hexdigest()
        checksum_lines.append(f"{digest}  {path.name}\n")
        entries.append(
            {
                "provider": provider,
                "format": artifact_format,
                "file": path.name,
                "size": len(contents),
                "sha256": digest,
            }
        )
    index = {
        "schema": 1,
        "package": PACKAGE,
        "version": version,
        "release": int(RELEASE),
        "architecture": "x86_64",
        "source_revision": revision,
        "contains_kernel_modules": False,
        "artifacts": entries,
    }
    (output_dir / "packages.json").write_text(
        json.dumps(index, indent=2, sort_keys=True) + "\n"
    )
    (output_dir / "SHA256SUMS").write_text("".join(checksum_lines))


def build(arguments: list[str] | None = None) -> list[Path]:
    root = repository_root()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release-dir", type=Path, default=root / "target/release")
    parser.add_argument(
        "--desktop-binary",
        type=Path,
        default=root / "ui/desktop/src-tauri/target/release/ds5bridge-desktop",
    )
    parser.add_argument("--output-dir", type=Path, default=root / "dist/packages")
    parser.add_argument(
        "--format",
        action="append",
        choices=("deb", "rpm", "arch"),
        dest="formats",
    )
    parser.add_argument(
        "--source-date-epoch",
        type=int,
        default=int(os.environ.get("SOURCE_DATE_EPOCH", "1")),
    )
    options = parser.parse_args(arguments)
    if options.source_date_epoch <= 0:
        raise PackageError("SOURCE_DATE_EPOCH must be positive")
    formats = tuple(options.formats or ("deb", "rpm", "arch"))
    version = _read_version(root)
    providers = _read_providers(root)
    provider_values = providers["providers"]
    assert isinstance(provider_values, dict)
    payload = _load_payload(
        _payload_files(
            root, options.release_dir.resolve(), options.desktop_binary.resolve()
        )
    )
    purge_source = (
        root / "ui/decky/py_modules/ds5bridge_backend/purge.py"
    ).read_bytes()
    options.output_dir.mkdir(parents=True, exist_ok=True)
    outputs: list[tuple[str, str, Path]] = []
    if "deb" in formats:
        path = options.output_dir / f"{PACKAGE}_{version}-{RELEASE}_amd64.deb"
        _build_deb(
            path,
            payload,
            provider_values["debian"],
            version,
            options.source_date_epoch,
            purge_source,
        )
        outputs.append(("debian", "deb", path))
    if "rpm" in formats:
        path = options.output_dir / f"{PACKAGE}-{version}-{RELEASE}.x86_64.rpm"
        _build_rpm(
            path,
            payload,
            provider_values["fedora"],
            version,
            options.source_date_epoch,
            purge_source,
        )
        outputs.append(("fedora", "rpm", path))
    if "arch" in formats:
        path = options.output_dir / f"{PACKAGE}-{version}-{RELEASE}-x86_64.pkg.tar.zst"
        _build_arch(
            path,
            payload,
            provider_values["arch"],
            version,
            options.source_date_epoch,
            purge_source,
        )
        outputs.append(("arch", "pkg.tar.zst", path))
    _write_index(options.output_dir, outputs, version, _git_revision(root))
    return [path for _provider, _format, path in outputs]


def main() -> int:
    try:
        for path in build():
            print(path)
        return 0
    except (OSError, PackageError, subprocess.SubprocessError) as error:
        print(f"ordinary package build failed: {error}", file=os.sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
