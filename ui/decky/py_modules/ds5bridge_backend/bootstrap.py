"""Fixed SteamOS bootstrap for the root-owned Decky backend.

The panel cannot choose a command, URL or path.  This module knows one packaged
payload and one system layout, validates every byte before mutation, installs a
root-owned immutable version, then publishes fixed systemd/WirePlumber files.
It deliberately enables the service for the next boot without starting or
restarting Bluetooth, the bridge daemon, or any kernel module. A separate
confirmed removal transaction deletes only those fixed system files and retains
the versioned userspace, settings and kernel manager state. An independently
confirmed purge validates every supported retained-state schema before deleting
individual planned entries.
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import platform
import re
import secrets
import shutil
import socket
import stat
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol

from . import purge as state_purge


MANIFEST_SCHEMA = 1
PRODUCT = "ds5bridge"
MANAGED_MARKER = b"# DS5Bridge managed file v1\n"
PACKAGE_FILE_MODE = 0o755
MAX_MANIFEST_SIZE = 64 * 1024
MAX_MANAGED_FILE_SIZE = 256 * 1024
ACTIVATION_TIMEOUT_SECONDS = 10.0
ACTIVATION_POLL_SECONDS = 0.05
RELEASE_RE = re.compile(r"[0-9a-f]{64}")
VERSION_RE = re.compile(r"[0-9A-Za-z][0-9A-Za-z.+_-]{0,63}")
SHA256_RE = re.compile(r"[0-9a-f]{64}")


@dataclass(frozen=True)
class FileSpec:
    mode: int
    maximum_size: int
    elf: bool = False


EXPECTED_FILES: dict[str, FileSpec] = {
    "bin/ds5bridged": FileSpec(0o755, 64 * 1024 * 1024, elf=True),
    "lib/libds5_uhid_hook.so": FileSpec(0o644, 16 * 1024 * 1024, elf=True),
    "systemd/ds5bridge.service": FileSpec(0o644, MAX_MANAGED_FILE_SIZE),
    "systemd/bluetooth.service.d/50-ds5bridge-hook.conf": FileSpec(
        0o644, MAX_MANAGED_FILE_SIZE
    ),
    "wireplumber/90-ds5bridge-usb-audio.conf": FileSpec(
        0o644, MAX_MANAGED_FILE_SIZE
    ),
}


class BootstrapError(RuntimeError):
    """A fail-closed package or installation error."""


@dataclass(frozen=True)
class ManifestFile:
    path: str
    size: int
    sha256: str
    mode: int


@dataclass(frozen=True)
class PayloadManifest:
    version: str
    architecture: str
    release_id: str
    files: tuple[ManifestFile, ...]

    def file(self, path: str) -> ManifestFile:
        for entry in self.files:
            if entry.path == path:
                return entry
        raise BootstrapError(f"payload manifest is missing {path}")


@dataclass(frozen=True)
class Layout:
    package_root: Path
    state_parent: Path = Path("/var/lib")
    systemd_root: Path = Path("/etc/systemd/system")
    xdg_root: Path = Path("/etc/xdg")
    runtime_socket: Path = Path("/run/ds5bridge/control.sock")
    module_root: Path = Path("/sys/module")
    project_udc: Path = Path("/sys/class/udc/ds5bridge-vhci-udc.0")
    project_uac_state: Path = Path("/sys/class/misc/ds5bridge-uac-state")
    project_uac_device: Path = Path("/dev/ds5bridge-uac-state")
    project_gadget: Path = Path("/sys/kernel/config/usb_gadget/ds5bridge_native")
    project_host: Path = Path("/sys/devices/platform/ds5bridge-vhci-hcd.0")
    internal_audio_rule: Path = Path(
        "/run/udev/rules.d/61-ds5bridge-internal-audio.rules"
    )

    @property
    def state_root(self) -> Path:
        return self.state_parent / "ds5bridge"

    @property
    def versions_root(self) -> Path:
        return self.state_root / "versions"

    @property
    def current(self) -> Path:
        return self.state_root / "current"

    @property
    def service(self) -> Path:
        return self.systemd_root / "ds5bridge.service"

    @property
    def bluetooth_dropin_dir(self) -> Path:
        return self.systemd_root / "bluetooth.service.d"

    @property
    def bluetooth_dropin(self) -> Path:
        return self.bluetooth_dropin_dir / "50-ds5bridge-hook.conf"

    @property
    def wants_dir(self) -> Path:
        return self.systemd_root / "multi-user.target.wants"

    @property
    def service_wants_link(self) -> Path:
        return self.wants_dir / "ds5bridge.service"

    @property
    def wireplumber_dir(self) -> Path:
        return self.xdg_root / "wireplumber" / "wireplumber.conf.d"

    @property
    def wireplumber_rule(self) -> Path:
        return self.wireplumber_dir / "90-ds5bridge-usb-audio.conf"


class SystemRunner(Protocol):
    def daemon_reload(self) -> None: ...

    def activate(self) -> None: ...

    def stop_daemon(self) -> None: ...

    def start_daemon(self) -> None: ...

    def restart_bluetooth(self) -> None: ...


class SystemctlRunner:
    """Run only the fixed bootstrap systemd verbs through a trusted path."""

    CANDIDATES = (Path("/usr/bin/systemctl"), Path("/bin/systemctl"))

    def __init__(self, owner: int = 0) -> None:
        self.systemctl = self._discover(owner)

    @classmethod
    def _discover(cls, owner: int) -> Path:
        for candidate in cls.CANDIDATES:
            try:
                resolved = candidate.resolve(strict=True)
                metadata = resolved.stat()
            except FileNotFoundError:
                continue
            if (
                not stat.S_ISREG(metadata.st_mode)
                or metadata.st_uid != owner
                or metadata.st_mode & 0o022
                or not metadata.st_mode & 0o111
            ):
                raise BootstrapError(f"unsafe systemctl executable: {resolved}")
            return resolved
        raise BootstrapError("no trusted systemctl executable is available")

    def _run(self, arguments: list[str], action: str, timeout: int) -> None:
        try:
            completed = subprocess.run(
                [str(self.systemctl), *arguments],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                cwd="/",
                env={"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C"},
                timeout=timeout,
                check=False,
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            raise BootstrapError(f"systemctl {action} failed: {error}") from error
        if completed.returncode != 0:
            detail = completed.stderr.decode("utf-8", "replace").strip()
            raise BootstrapError(
                f"systemctl {action} failed ({completed.returncode}): {detail}"
            )

    def daemon_reload(self) -> None:
        self._run(["daemon-reload"], "daemon-reload", 15)

    def activate(self) -> None:
        self._run(
            ["restart", "bluetooth.service", "ds5bridge.service"],
            "restart bluetooth.service ds5bridge.service",
            60,
        )

    def stop_daemon(self) -> None:
        self._run(["stop", "ds5bridge.service"], "stop ds5bridge.service", 60)

    def start_daemon(self) -> None:
        self._run(["start", "ds5bridge.service"], "start ds5bridge.service", 60)

    def restart_bluetooth(self) -> None:
        self._run(["restart", "bluetooth.service"], "restart bluetooth.service", 60)


@dataclass
class _Payload:
    manifest: PayloadManifest
    manifest_bytes: bytes
    directory_fd: int

    def close(self) -> None:
        os.close(self.directory_fd)

    def __enter__(self) -> _Payload:
        return self

    def __exit__(self, _type: object, _value: object, _traceback: object) -> None:
        self.close()


@dataclass(frozen=True)
class _FileSnapshot:
    path: Path
    existed: bool
    contents: bytes = b""
    mode: int = 0


@dataclass(frozen=True)
class _LinkSnapshot:
    path: Path
    existed: bool
    target: str | None = None


def _normal_architecture(value: str | None = None) -> str:
    machine = (value or platform.machine()).lower()
    if machine in {"x86_64", "amd64"}:
        return "x86_64"
    if machine in {"aarch64", "arm64"}:
        return "aarch64"
    return machine


def _release_id(version: str, architecture: str, files: tuple[ManifestFile, ...]) -> str:
    digest = hashlib.sha256()
    for value in ("ds5bridge-decky-payload-v1", version, architecture):
        digest.update(value.encode("utf-8"))
        digest.update(b"\0")
    for entry in files:
        for value in (
            entry.path,
            f"{entry.mode:04o}",
            str(entry.size),
            entry.sha256,
        ):
            digest.update(value.encode("ascii"))
            digest.update(b"\0")
    return digest.hexdigest()


def _json_without_duplicate_keys(contents: bytes) -> object:
    def object_pairs(pairs: list[tuple[str, object]]) -> dict[str, object]:
        result: dict[str, object] = {}
        for key, value in pairs:
            if key in result:
                raise BootstrapError(f"duplicate JSON field {key}")
            result[key] = value
        return result

    try:
        return json.loads(contents, object_pairs_hook=object_pairs)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BootstrapError(f"invalid payload manifest JSON: {error}") from error


def _parse_manifest(contents: bytes, host_architecture: str) -> PayloadManifest:
    value = _json_without_duplicate_keys(contents)
    if not isinstance(value, dict):
        raise BootstrapError("payload manifest must be a JSON object")
    expected_keys = {
        "schema",
        "product",
        "version",
        "architecture",
        "release_id",
        "files",
    }
    if set(value) != expected_keys:
        raise BootstrapError("payload manifest has missing or unknown fields")
    if (
        type(value["schema"]) is not int
        or value["schema"] != MANIFEST_SCHEMA
        or value["product"] != PRODUCT
    ):
        raise BootstrapError("payload manifest schema or product is unsupported")
    version = value["version"]
    architecture = value["architecture"]
    release_id = value["release_id"]
    raw_files = value["files"]
    if not isinstance(version, str) or VERSION_RE.fullmatch(version) is None:
        raise BootstrapError("payload version is unsafe")
    if not isinstance(architecture, str) or architecture != host_architecture:
        raise BootstrapError(
            f"payload architecture {architecture!r} does not match {host_architecture}"
        )
    if not isinstance(release_id, str) or RELEASE_RE.fullmatch(release_id) is None:
        raise BootstrapError("payload release_id is unsafe")
    if not isinstance(raw_files, list):
        raise BootstrapError("payload files must be an array")

    files: list[ManifestFile] = []
    for raw in raw_files:
        if not isinstance(raw, dict) or set(raw) != {"path", "size", "sha256", "mode"}:
            raise BootstrapError("payload file entry has missing or unknown fields")
        path = raw["path"]
        size = raw["size"]
        sha256 = raw["sha256"]
        mode_text = raw["mode"]
        if not isinstance(path, str) or path not in EXPECTED_FILES:
            raise BootstrapError(f"unexpected payload path {path!r}")
        spec = EXPECTED_FILES[path]
        if not isinstance(size, int) or isinstance(size, bool) or not 0 < size <= spec.maximum_size:
            raise BootstrapError(f"unsafe payload size for {path}")
        if not isinstance(sha256, str) or SHA256_RE.fullmatch(sha256) is None:
            raise BootstrapError(f"unsafe payload digest for {path}")
        if not isinstance(mode_text, str) or mode_text != f"{spec.mode:04o}":
            raise BootstrapError(f"unsafe payload mode for {path}")
        files.append(ManifestFile(path, size, sha256, spec.mode))

    files.sort(key=lambda entry: entry.path)
    if [entry.path for entry in files] != sorted(EXPECTED_FILES):
        raise BootstrapError("payload manifest does not contain the exact file set")
    file_tuple = tuple(files)
    if _release_id(version, architecture, file_tuple) != release_id:
        raise BootstrapError("payload release_id does not bind the manifest contents")
    return PayloadManifest(version, architecture, release_id, file_tuple)


def _check_directory(metadata: os.stat_result, owner: int, exact_mode: int | None = None) -> None:
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != owner:
        raise BootstrapError("unsafe directory owner or type")
    mode = stat.S_IMODE(metadata.st_mode)
    if mode & 0o022 or (exact_mode is not None and mode != exact_mode):
        raise BootstrapError(f"unsafe directory mode {mode:04o}")


def _read_fd(fd: int, maximum: int) -> bytes:
    chunks: list[bytes] = []
    total = 0
    while True:
        chunk = os.read(fd, min(1024 * 1024, maximum + 1 - total))
        if not chunk:
            return b"".join(chunks)
        chunks.append(chunk)
        total += len(chunk)
        if total > maximum:
            raise BootstrapError("packaged file exceeds its size limit")


def _read_file_at(directory_fd: int, relative: str, maximum: int) -> tuple[bytes, os.stat_result]:
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW
    try:
        fd = os.open(relative, flags, dir_fd=directory_fd)
    except OSError as error:
        raise BootstrapError(f"cannot open packaged file {relative}: {error}") from error
    try:
        metadata = os.fstat(fd)
        return _read_fd(fd, maximum), metadata
    finally:
        os.close(fd)


def _read_prefix_at(directory_fd: int, relative: str, length: int) -> bytes:
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW
    try:
        fd = os.open(relative, flags, dir_fd=directory_fd)
    except OSError as error:
        raise BootstrapError(f"cannot open packaged file {relative}: {error}") from error
    try:
        return os.read(fd, length)
    finally:
        os.close(fd)


def _hash_file_at(directory_fd: int, relative: str, maximum: int) -> tuple[str, int, os.stat_result]:
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW
    try:
        fd = os.open(relative, flags, dir_fd=directory_fd)
    except OSError as error:
        raise BootstrapError(f"cannot open packaged file {relative}: {error}") from error
    try:
        metadata = os.fstat(fd)
        digest = hashlib.sha256()
        total = 0
        while True:
            chunk = os.read(fd, 1024 * 1024)
            if not chunk:
                return digest.hexdigest(), total, metadata
            total += len(chunk)
            if total > maximum:
                raise BootstrapError(f"packaged file {relative} exceeds its size limit")
            digest.update(chunk)
    finally:
        os.close(fd)


def _walk_tree(directory_fd: int, owner: int) -> tuple[set[str], set[str]]:
    directories: set[str] = set()
    files: set[str] = set()

    def walk(fd: int, prefix: str) -> None:
        for name in sorted(os.listdir(fd)):
            if name in {"", ".", ".."} or "/" in name or "\0" in name:
                raise BootstrapError("payload contains an unsafe name")
            relative = f"{prefix}/{name}" if prefix else name
            metadata = os.stat(name, dir_fd=fd, follow_symlinks=False)
            if stat.S_ISDIR(metadata.st_mode):
                _check_directory(metadata, owner, 0o755)
                directories.add(relative)
                child = os.open(
                    name,
                    os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                    dir_fd=fd,
                )
                try:
                    walk(child, relative)
                finally:
                    os.close(child)
            elif stat.S_ISREG(metadata.st_mode):
                if metadata.st_uid != owner or metadata.st_nlink != 1:
                    raise BootstrapError(f"unsafe owner or link count for {relative}")
                files.add(relative)
            else:
                raise BootstrapError(f"payload contains a link or special file at {relative}")

    walk(directory_fd, "")
    return directories, files


def _expected_directories() -> set[str]:
    result: set[str] = set()
    for path in EXPECTED_FILES:
        parent = Path(path).parent
        while parent != Path("."):
            result.add(parent.as_posix())
            parent = parent.parent
    return result


def _validate_elf(contents: bytes, path: str, architecture: str) -> None:
    if len(contents) < 20 or contents[:4] != b"\x7fELF":
        raise BootstrapError(f"{path} is not an ELF file")
    if contents[4] != 2 or contents[5] != 1:
        raise BootstrapError(f"{path} is not a little-endian ELF64 file")
    machine = int.from_bytes(contents[18:20], "little")
    expected = {"x86_64": 62, "aarch64": 183}.get(architecture)
    if expected is None or machine != expected:
        raise BootstrapError(f"{path} has the wrong ELF architecture")


def _validate_tree_fd(
    directory_fd: int,
    owner: int,
    architecture: str,
    *,
    packaged: bool,
) -> tuple[PayloadManifest, bytes]:
    _check_directory(os.fstat(directory_fd), owner, 0o755)
    directories, files = _walk_tree(directory_fd, owner)
    if directories != _expected_directories():
        raise BootstrapError("payload contains missing or extra directories")
    if files != set(EXPECTED_FILES) | {"manifest.json"}:
        raise BootstrapError("payload contains missing or extra files")

    manifest_bytes, manifest_metadata = _read_file_at(
        directory_fd, "manifest.json", MAX_MANIFEST_SIZE
    )
    if (
        not stat.S_ISREG(manifest_metadata.st_mode)
        or manifest_metadata.st_uid != owner
        or manifest_metadata.st_nlink != 1
        or stat.S_IMODE(manifest_metadata.st_mode)
        != (PACKAGE_FILE_MODE if packaged else 0o644)
    ):
        raise BootstrapError("unsafe payload manifest metadata")
    manifest = _parse_manifest(manifest_bytes, architecture)

    for entry in manifest.files:
        spec = EXPECTED_FILES[entry.path]
        digest, size, metadata = _hash_file_at(
            directory_fd, entry.path, spec.maximum_size
        )
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != owner
            or metadata.st_nlink != 1
            or stat.S_IMODE(metadata.st_mode)
            != (PACKAGE_FILE_MODE if packaged else entry.mode)
        ):
            raise BootstrapError(f"unsafe metadata for {entry.path}")
        if size != entry.size or digest != entry.sha256:
            raise BootstrapError(f"payload hash or size mismatch for {entry.path}")
        if spec.elf:
            _validate_elf(
                _read_prefix_at(directory_fd, entry.path, 64),
                entry.path,
                architecture,
            )
        elif not _read_file_at(directory_fd, entry.path, spec.maximum_size)[0].startswith(
            MANAGED_MARKER
        ):
            raise BootstrapError(f"managed payload file lacks its marker: {entry.path}")
    return manifest, manifest_bytes


def _open_payload(layout: Layout, owner: int, architecture: str) -> _Payload:
    try:
        package_fd = os.open(
            layout.package_root,
            os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
        )
    except OSError as error:
        raise BootstrapError(f"cannot open Decky package root: {error}") from error
    try:
        _check_directory(os.fstat(package_fd), owner)
        payload_fd = os.open(
            "payload",
            os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
            dir_fd=package_fd,
        )
    except Exception:
        os.close(package_fd)
        raise
    os.close(package_fd)
    try:
        manifest, manifest_bytes = _validate_tree_fd(
            payload_fd, owner, architecture, packaged=True
        )
    except Exception:
        os.close(payload_fd)
        raise
    return _Payload(manifest, manifest_bytes, payload_fd)


def _validate_safe_directory(path: Path, owner: int, exact_mode: int | None = None) -> None:
    try:
        metadata = path.lstat()
    except OSError as error:
        raise BootstrapError(f"cannot inspect directory {path}: {error}") from error
    try:
        _check_directory(metadata, owner, exact_mode)
    except BootstrapError as error:
        raise BootstrapError(f"unsafe directory {path}: {error}") from error


def _ensure_directory(path: Path, owner: int, mode: int = 0o755) -> None:
    try:
        path.mkdir(mode=mode)
        path.chmod(mode)
    except FileExistsError:
        pass
    except OSError as error:
        raise BootstrapError(f"cannot create directory {path}: {error}") from error
    _validate_safe_directory(path, owner, mode)


def _fsync_directory(path: Path) -> None:
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _copy_file(source_fd: int, relative: str, destination: Path, entry: ManifestFile) -> None:
    source = os.open(
        relative, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=source_fd
    )
    try:
        target = os.open(
            destination,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
            entry.mode,
        )
    except Exception:
        os.close(source)
        raise
    try:
        digest = hashlib.sha256()
        total = 0
        while True:
            chunk = os.read(source, 1024 * 1024)
            if not chunk:
                break
            total += len(chunk)
            if total > entry.size:
                raise BootstrapError(f"packaged file changed while copying: {relative}")
            digest.update(chunk)
            view = memoryview(chunk)
            while view:
                written = os.write(target, view)
                view = view[written:]
        if total != entry.size or digest.hexdigest() != entry.sha256:
            raise BootstrapError(f"packaged file changed while copying: {relative}")
        os.fchmod(target, entry.mode)
        os.fsync(target)
    finally:
        os.close(source)
        os.close(target)


def _write_new_file(path: Path, contents: bytes, mode: int) -> None:
    fd = os.open(
        path,
        os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
        mode,
    )
    try:
        view = memoryview(contents)
        while view:
            written = os.write(fd, view)
            view = view[written:]
        os.fchmod(fd, mode)
        os.fsync(fd)
    finally:
        os.close(fd)


def _atomic_write(path: Path, contents: bytes, mode: int) -> None:
    temporary = path.parent / f".{path.name}.tmp-{os.getpid()}-{secrets.token_hex(8)}"
    try:
        _write_new_file(temporary, contents, mode)
        os.replace(temporary, path)
        _fsync_directory(path.parent)
    finally:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def _read_regular_file(path: Path, owner: int, mode: int, maximum: int) -> bytes:
    try:
        fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError as error:
        raise BootstrapError(f"cannot open {path}: {error}") from error
    try:
        metadata = os.fstat(fd)
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != owner
            or metadata.st_nlink != 1
            or stat.S_IMODE(metadata.st_mode) != mode
        ):
            raise BootstrapError(f"unsafe managed file metadata at {path}")
        return _read_fd(fd, maximum)
    finally:
        os.close(fd)


def _snapshot_managed_file(path: Path, owner: int, mode: int) -> _FileSnapshot:
    try:
        path.lstat()
    except FileNotFoundError:
        return _FileSnapshot(path, False, mode=mode)
    contents = _read_regular_file(path, owner, mode, MAX_MANAGED_FILE_SIZE)
    if not contents.startswith(MANAGED_MARKER):
        raise BootstrapError(f"refusing to replace foreign file {path}")
    return _FileSnapshot(path, True, contents, mode)


def _snapshot_link(
    path: Path, allowed: re.Pattern[str] | str, owner: int
) -> _LinkSnapshot:
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return _LinkSnapshot(path, False)
    if not stat.S_ISLNK(metadata.st_mode) or metadata.st_uid != owner:
        raise BootstrapError(f"refusing non-symlink at {path}")
    target = os.readlink(path)
    matches = target == allowed if isinstance(allowed, str) else allowed.fullmatch(target) is not None
    if not matches:
        raise BootstrapError(f"refusing foreign symlink at {path}")
    return _LinkSnapshot(path, True, target)


def _atomic_symlink(path: Path, target: str) -> None:
    temporary = path.parent / f".{path.name}.tmp-{os.getpid()}-{secrets.token_hex(8)}"
    try:
        os.symlink(target, temporary)
        os.replace(temporary, path)
        _fsync_directory(path.parent)
    finally:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def _remove_managed_snapshot(snapshot: _FileSnapshot, owner: int) -> None:
    if not snapshot.existed:
        return
    current = _read_regular_file(
        snapshot.path,
        owner,
        snapshot.mode,
        MAX_MANAGED_FILE_SIZE,
    )
    if current != snapshot.contents or not current.startswith(MANAGED_MARKER):
        raise BootstrapError(f"refusing to remove changed file {snapshot.path}")
    snapshot.path.unlink()
    _fsync_directory(snapshot.path.parent)


def _remove_link_snapshot(snapshot: _LinkSnapshot, allowed: str, owner: int) -> None:
    if not snapshot.existed:
        return
    current = _snapshot_link(snapshot.path, allowed, owner)
    if current.target != snapshot.target:
        raise BootstrapError(f"refusing to remove changed link {snapshot.path}")
    snapshot.path.unlink()
    _fsync_directory(snapshot.path.parent)


def _restore_link_snapshot(snapshot: _LinkSnapshot, allowed: str, owner: int) -> None:
    current = _snapshot_link(snapshot.path, allowed, owner)
    if snapshot.existed and snapshot.target is not None:
        if current.existed and current.target != snapshot.target:
            raise BootstrapError(f"refusing to replace changed link {snapshot.path}")
        if current.target != snapshot.target:
            _atomic_symlink(snapshot.path, snapshot.target)
    elif current.existed:
        raise BootstrapError(f"refusing to remove concurrently created link {snapshot.path}")


def _restore_removed_files(snapshots: list[_FileSnapshot], owner: int) -> list[str]:
    failures: list[str] = []
    for snapshot in reversed(snapshots):
        try:
            try:
                snapshot.path.lstat()
            except FileNotFoundError:
                if snapshot.existed:
                    _atomic_write(snapshot.path, snapshot.contents, snapshot.mode)
                continue
            current = _read_regular_file(
                snapshot.path,
                owner,
                snapshot.mode,
                MAX_MANAGED_FILE_SIZE,
            )
            if not snapshot.existed or current != snapshot.contents:
                raise BootstrapError(
                    f"refusing to overwrite changed file {snapshot.path}"
                )
        except Exception as error:  # rollback must report every failed restoration
            failures.append(f"restore {snapshot.path}: {error}")
    return failures


def _socket_exists(path: Path) -> bool:
    try:
        return stat.S_ISSOCK(path.lstat().st_mode)
    except FileNotFoundError:
        return False


def _daemon_accepting(path: Path) -> bool:
    """Prove liveness; a stale socket pathname is not a running daemon."""

    if not _socket_exists(path):
        return False
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    client.settimeout(0.2)
    try:
        client.connect(str(path))
        return True
    except OSError:
        return False
    finally:
        client.close()


def _path_present(path: Path) -> bool:
    try:
        path.lstat()
        return True
    except FileNotFoundError:
        return False


def _runtime_residue(layout: Layout) -> tuple[str, ...]:
    paths = (
        layout.module_root / "ds5bridge_gadget",
        layout.module_root / "ds5bridge_vhci",
        layout.project_udc,
        layout.project_uac_state,
        layout.project_uac_device,
        layout.project_gadget,
        layout.project_host,
        layout.internal_audio_rule,
    )
    return tuple(str(path) for path in paths if _path_present(path))


def _integration_residue(layout: Layout) -> tuple[str, ...]:
    paths = (
        layout.service,
        layout.bluetooth_dropin,
        layout.service_wants_link,
        layout.wireplumber_rule,
    )
    return tuple(str(path) for path in paths if _path_present(path))


def _remove_stale_runtime(layout: Layout, owner: int) -> None:
    directory = layout.runtime_socket.parent
    try:
        directory.lstat()
    except FileNotFoundError:
        return
    _validate_safe_directory(directory, owner, 0o755)

    entries = sorted(os.listdir(directory))
    unexpected = [entry for entry in entries if entry != layout.runtime_socket.name]
    if unexpected:
        raise BootstrapError(
            f"refusing to remove non-empty runtime directory {directory}: {unexpected}"
        )

    if layout.runtime_socket.name in entries:
        metadata = layout.runtime_socket.lstat()
        if not stat.S_ISSOCK(metadata.st_mode):
            raise BootstrapError(
                f"refusing non-socket runtime object at {layout.runtime_socket}"
            )
        layout.runtime_socket.unlink()
        _fsync_directory(directory)

    entries = sorted(os.listdir(directory))
    if entries:
        raise BootstrapError(
            f"refusing to remove non-empty runtime directory {directory}: {entries}"
        )
    directory.rmdir()
    _fsync_directory(directory.parent)


class Bootstrap:
    def __init__(
        self,
        layout: Layout | None = None,
        *,
        expected_owner: int = 0,
        architecture: str | None = None,
        runner: SystemRunner | None = None,
        require_root: bool = True,
    ) -> None:
        self.layout = layout or Layout(_plugin_root())
        self.owner = expected_owner
        self.architecture = _normal_architecture(architecture)
        self.runner = runner
        self.require_root = require_root

    def _runner(self) -> SystemRunner:
        return self.runner or SystemctlRunner(self.owner)

    def _open_installed(self, release_id: str) -> _Payload:
        if RELEASE_RE.fullmatch(release_id) is None:
            raise BootstrapError("installed release id is unsafe")
        directory = self.layout.versions_root / release_id
        try:
            fd = os.open(
                directory,
                os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
            )
        except OSError as error:
            raise BootstrapError(f"cannot open installed release {release_id}: {error}") from error
        try:
            manifest, manifest_bytes = _validate_tree_fd(
                fd, self.owner, self.architecture, packaged=False
            )
        except Exception:
            os.close(fd)
            raise
        if manifest.release_id != release_id:
            os.close(fd)
            raise BootstrapError("installed directory does not match its manifest release id")
        return _Payload(manifest, manifest_bytes, fd)

    def _current_release(self) -> str | None:
        try:
            self.layout.state_root.lstat()
        except FileNotFoundError:
            return None
        _validate_safe_directory(self.layout.state_root, self.owner, 0o755)
        snapshot = _snapshot_link(
            self.layout.current,
            re.compile(r"versions/[0-9a-f]{64}"),
            self.owner,
        )
        if not snapshot.existed or snapshot.target is None:
            return None
        release_id = snapshot.target.removeprefix("versions/")
        with self._open_installed(release_id):
            pass
        return release_id

    def _stable_sources(self, release_id: str) -> tuple[tuple[Path, Path, int], ...]:
        root = self.layout.versions_root / release_id
        return (
            (root / "systemd/ds5bridge.service", self.layout.service, 0o644),
            (
                root / "systemd/bluetooth.service.d/50-ds5bridge-hook.conf",
                self.layout.bluetooth_dropin,
                0o644,
            ),
            (
                root / "wireplumber/90-ds5bridge-usb-audio.conf",
                self.layout.wireplumber_rule,
                0o644,
            ),
        )

    def _stable_files_match(self, release_id: str) -> bool:
        for source, target, mode in self._stable_sources(release_id):
            try:
                target.lstat()
            except FileNotFoundError:
                return False
            expected = _read_regular_file(source, self.owner, mode, MAX_MANAGED_FILE_SIZE)
            actual = _read_regular_file(target, self.owner, mode, MAX_MANAGED_FILE_SIZE)
            if expected != actual:
                return False
        enabled = _snapshot_link(
            self.layout.service_wants_link,
            "../ds5bridge.service",
            self.owner,
        )
        return enabled.existed

    def _status_with_payload(self, packaged: PayloadManifest) -> dict[str, object]:
        current = self._current_release()
        configured = current is not None and self._stable_files_match(current)
        daemon_running = _daemon_accepting(self.layout.runtime_socket)
        runtime_residue = _runtime_residue(self.layout)
        integration_residue = _integration_residue(self.layout)
        retained_state = _path_present(self.layout.state_root)
        purge_error: str | None = None
        retained_data: list[str] = []
        purge_plan: state_purge.PurgePlan | None = None
        if retained_state:
            try:
                purge_plan = state_purge.inspect_state(
                    self.layout.state_root, self.owner
                )
                if purge_plan is not None:
                    retained_data = list(purge_plan.categories)
            except state_purge.PurgeError as error:
                purge_error = str(error)

        if purge_error is not None:
            purge_blocked_reason = "retained_state_unsafe"
        elif not retained_state or purge_plan is None:
            purge_blocked_reason = "no_retained_state"
        elif integration_residue:
            purge_blocked_reason = "system_integration_present"
        elif daemon_running:
            purge_blocked_reason = "daemon_running"
        elif runtime_residue:
            purge_blocked_reason = "runtime_not_empty"
        else:
            purge_blocked_reason = None

        result: dict[str, object] = {
            "schema": 1,
            "package_version": packaged.version,
            "package_release": packaged.release_id,
            "architecture": packaged.architecture,
            "installed": configured,
            "current_release": current,
            "update_available": current is not None and current != packaged.release_id,
            "service_enabled": configured,
            "daemon_running": daemon_running,
            "activation_required": configured and not daemon_running,
            "remove_available": configured and not runtime_residue,
            "remove_blocked_reason": (
                "runtime_not_empty"
                if configured and runtime_residue
                else ("not_installed" if not configured else None)
            ),
            "runtime_residue": list(runtime_residue),
            "integration_residue": list(integration_residue),
            "retained_state": retained_state,
            "retained_data": retained_data,
            "purge_available": purge_blocked_reason is None,
            "purge_blocked_reason": purge_blocked_reason,
        }
        if purge_error is not None:
            result["purge_error"] = purge_error
        return result

    def status(self) -> dict[str, object]:
        with _open_payload(self.layout, self.owner, self.architecture) as payload:
            return self._status_with_payload(payload.manifest)

    def activate(self) -> dict[str, object]:
        """Explicitly restart Bluetooth and the installed daemon together."""

        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

        with _open_payload(self.layout, self.owner, self.architecture) as payload:
            try:
                self.layout.state_root.lstat()
            except FileNotFoundError as error:
                raise BootstrapError("the DS5Bridge system service is not installed") from error
            _validate_safe_directory(self.layout.state_root, self.owner, 0o755)
            lock_fd = self._install_lock()
            try:
                current = self._current_release()
                if current is None or not self._stable_files_match(current):
                    raise BootstrapError(
                        "the DS5Bridge system installation is incomplete or disabled"
                    )
                self._check_foreign_bluetooth_preload()
                self._runner().activate()

                deadline = time.monotonic() + ACTIVATION_TIMEOUT_SECONDS
                while not _daemon_accepting(self.layout.runtime_socket):
                    if time.monotonic() >= deadline:
                        raise BootstrapError(
                            "activation completed but the daemon did not publish its control socket"
                        )
                    time.sleep(ACTIVATION_POLL_SECONDS)

                result = self._status_with_payload(payload.manifest)
                result.update(
                    {
                        "activated": True,
                        "activation_required": False,
                        "activation_reason": "services_restarted",
                    }
                )
                return result
            finally:
                os.close(lock_fd)

    def remove(self) -> dict[str, object]:
        """Remove only fixed system integration after runtime is already empty."""

        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

        with _open_payload(self.layout, self.owner, self.architecture) as payload:
            try:
                self.layout.state_root.lstat()
            except FileNotFoundError as error:
                raise BootstrapError("the DS5Bridge system service is not installed") from error
            _validate_safe_directory(self.layout.state_root, self.owner, 0o755)
            lock_fd = self._install_lock()
            try:
                current = self._current_release()
                if current is None or not self._stable_files_match(current):
                    raise BootstrapError(
                        "the DS5Bridge system installation is incomplete or disabled"
                    )
                residue = _runtime_residue(self.layout)
                if residue:
                    raise BootstrapError(
                        "stop the bridge and unload the owned kernel bundle before removal: "
                        + ", ".join(residue)
                    )

                snapshots = [
                    _snapshot_managed_file(target, self.owner, mode)
                    for _source, target, mode in self._stable_sources(current)
                ]
                wants_snapshot = _snapshot_link(
                    self.layout.service_wants_link,
                    "../ds5bridge.service",
                    self.owner,
                )
                runner = self._runner()
                daemon_was_running = _daemon_accepting(self.layout.runtime_socket)
                daemon_stopped = False
                mutated = False
                bluetooth_touched = False
                try:
                    runner.stop_daemon()
                    deadline = time.monotonic() + ACTIVATION_TIMEOUT_SECONDS
                    while _daemon_accepting(self.layout.runtime_socket):
                        if time.monotonic() >= deadline:
                            raise BootstrapError(
                                "the daemon did not stop before the removal timeout"
                            )
                        time.sleep(ACTIVATION_POLL_SECONDS)
                    daemon_stopped = True

                    residue = _runtime_residue(self.layout)
                    if residue:
                        raise BootstrapError(
                            "project runtime objects remained after stopping the daemon: "
                            + ", ".join(residue)
                        )
                    _remove_stale_runtime(self.layout, self.owner)

                    mutated = True
                    _remove_link_snapshot(
                        wants_snapshot,
                        "../ds5bridge.service",
                        self.owner,
                    )
                    for snapshot in snapshots:
                        _remove_managed_snapshot(snapshot, self.owner)
                    runner.daemon_reload()
                    bluetooth_touched = True
                    runner.restart_bluetooth()
                except Exception as primary:
                    failures: list[str] = []
                    if mutated:
                        failures.extend(
                            _restore_removed_files(snapshots, self.owner)
                        )
                        try:
                            _restore_link_snapshot(
                                wants_snapshot,
                                "../ds5bridge.service",
                                self.owner,
                            )
                        except Exception as error:
                            failures.append(f"restore service enablement: {error}")
                        try:
                            runner.daemon_reload()
                        except Exception as error:
                            failures.append(f"reload restored systemd state: {error}")
                    if bluetooth_touched:
                        try:
                            runner.restart_bluetooth()
                        except Exception as error:
                            failures.append(f"restart restored Bluetooth service: {error}")
                    if daemon_stopped and daemon_was_running:
                        try:
                            runner.start_daemon()
                        except Exception as error:
                            failures.append(f"restart restored daemon service: {error}")
                    detail = (
                        f"; rollback also failed: {'; '.join(failures)}"
                        if failures
                        else ""
                    )
                    raise BootstrapError(
                        f"bootstrap removal failed: {primary}{detail}"
                    ) from primary

                result = self._status_with_payload(payload.manifest)
                result.update(
                    {
                        "removed": True,
                        "retained_state": True,
                        "activation_required": False,
                        "activation_reason": "system_integration_removed",
                    }
                )
                return result
            finally:
                os.close(lock_fd)

    def purge(self) -> dict[str, object]:
        """Delete only a completely validated retained-state tree."""

        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

        with _open_payload(self.layout, self.owner, self.architecture) as payload:
            try:
                self.layout.state_root.lstat()
            except FileNotFoundError as error:
                raise BootstrapError("there is no retained DS5Bridge state to purge") from error
            _validate_safe_directory(self.layout.state_root, self.owner)
            lock_fd = self._install_lock()
            try:
                integration = _integration_residue(self.layout)
                if integration:
                    raise BootstrapError(
                        "remove DS5Bridge system integration before purge: "
                        + ", ".join(integration)
                    )
                if _daemon_accepting(self.layout.runtime_socket):
                    raise BootstrapError("stop the DS5Bridge daemon before purge")
                residue = _runtime_residue(self.layout)
                if residue:
                    raise BootstrapError(
                        "unload the owned kernel bundle before purge: "
                        + ", ".join(residue)
                    )
                try:
                    plan = state_purge.inspect_state(
                        self.layout.state_root, self.owner
                    )
                    if plan is None:
                        raise BootstrapError(
                            "there is no retained DS5Bridge state to purge"
                        )
                    removed_categories = state_purge.execute_plan(plan)
                except state_purge.PurgeError as error:
                    raise BootstrapError(f"retained-state purge refused: {error}") from error

                result = self._status_with_payload(payload.manifest)
                result.update(
                    {
                        "purged": True,
                        "retained_state": False,
                        "retained_data": [],
                        "purged_data": list(removed_categories),
                        "activation_required": False,
                        "activation_reason": "retained_state_purged",
                    }
                )
                return result
            finally:
                os.close(lock_fd)

    def _prepare_directories(self) -> None:
        _validate_safe_directory(self.layout.state_parent, self.owner)
        _validate_safe_directory(self.layout.systemd_root, self.owner)
        _validate_safe_directory(self.layout.xdg_root, self.owner)
        _ensure_directory(self.layout.state_root, self.owner)
        _ensure_directory(self.layout.versions_root, self.owner)
        _ensure_directory(self.layout.bluetooth_dropin_dir, self.owner)
        _ensure_directory(self.layout.wants_dir, self.owner)
        wireplumber = self.layout.xdg_root / "wireplumber"
        _ensure_directory(wireplumber, self.owner)
        _ensure_directory(self.layout.wireplumber_dir, self.owner)

    def _install_lock(self) -> int:
        path = self.layout.state_root / ".bootstrap.lock"
        flags = os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW
        try:
            fd = os.open(path, flags, 0o600)
        except OSError as error:
            raise BootstrapError(f"cannot open bootstrap lock: {error}") from error
        try:
            metadata = os.fstat(fd)
            if (
                not stat.S_ISREG(metadata.st_mode)
                or metadata.st_uid != self.owner
                or metadata.st_nlink != 1
                or stat.S_IMODE(metadata.st_mode) != 0o600
            ):
                raise BootstrapError("unsafe bootstrap lock")
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return fd
        except BlockingIOError as error:
            os.close(fd)
            raise BootstrapError("another bootstrap operation is running") from error
        except Exception:
            os.close(fd)
            raise

    def _install_version(self, payload: _Payload) -> bool:
        final = self.layout.versions_root / payload.manifest.release_id
        try:
            final.lstat()
        except FileNotFoundError:
            pass
        else:
            with self._open_installed(payload.manifest.release_id) as existing:
                if existing.manifest != payload.manifest:
                    raise BootstrapError("installed release content does not match the package")
            return False

        staging = Path(
            tempfile.mkdtemp(prefix=".staging-", dir=self.layout.versions_root)
        )
        try:
            staging.chmod(0o755)
            for directory in sorted(_expected_directories(), key=lambda value: value.count("/")):
                (staging / directory).mkdir(mode=0o755)
                (staging / directory).chmod(0o755)
            for entry in payload.manifest.files:
                _copy_file(
                    payload.directory_fd,
                    entry.path,
                    staging / entry.path,
                    entry,
                )
            _write_new_file(staging / "manifest.json", payload.manifest_bytes, 0o644)
            for directory in sorted(
                _expected_directories(), key=lambda value: value.count("/"), reverse=True
            ):
                _fsync_directory(staging / directory)
            _fsync_directory(staging)
            os.rename(staging, final)
            _fsync_directory(self.layout.versions_root)
        except Exception:
            shutil.rmtree(staging, ignore_errors=True)
            raise
        with self._open_installed(payload.manifest.release_id):
            pass
        return True

    def _check_foreign_bluetooth_preload(self) -> None:
        for entry in self.layout.bluetooth_dropin_dir.iterdir():
            if entry == self.layout.bluetooth_dropin or not entry.name.endswith(".conf"):
                continue
            metadata = entry.lstat()
            if (
                not stat.S_ISREG(metadata.st_mode)
                or metadata.st_uid != self.owner
                or metadata.st_nlink != 1
                or metadata.st_mode & 0o022
            ):
                raise BootstrapError(
                    f"cannot prove foreign Bluetooth drop-in is safe: {entry}"
                )
            if metadata.st_size > MAX_MANAGED_FILE_SIZE:
                raise BootstrapError(f"foreign Bluetooth drop-in is too large: {entry}")
            fd = os.open(entry, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
            try:
                contents = _read_fd(fd, MAX_MANAGED_FILE_SIZE)
            finally:
                os.close(fd)
            if b"LD_PRELOAD" in contents:
                raise BootstrapError(
                    f"another Bluetooth LD_PRELOAD is configured in {entry}"
                )

    def _restore_files(self, snapshots: list[_FileSnapshot]) -> list[str]:
        failures: list[str] = []
        for snapshot in reversed(snapshots):
            try:
                if snapshot.existed:
                    try:
                        snapshot.path.lstat()
                    except FileNotFoundError:
                        pass
                    else:
                        current = _read_regular_file(
                            snapshot.path,
                            self.owner,
                            snapshot.mode,
                            MAX_MANAGED_FILE_SIZE,
                        )
                        if not current.startswith(MANAGED_MARKER):
                            raise BootstrapError(
                                f"refusing to overwrite changed foreign file {snapshot.path}"
                            )
                    _atomic_write(snapshot.path, snapshot.contents, snapshot.mode)
                else:
                    try:
                        snapshot.path.lstat()
                    except FileNotFoundError:
                        continue
                    contents = _read_regular_file(
                        snapshot.path,
                        self.owner,
                        snapshot.mode,
                        MAX_MANAGED_FILE_SIZE,
                    )
                    if not contents.startswith(MANAGED_MARKER):
                        raise BootstrapError(
                            f"refusing to remove changed file {snapshot.path}"
                        )
                    snapshot.path.unlink()
                    _fsync_directory(snapshot.path.parent)
            except Exception as error:  # rollback must report every failed restoration
                failures.append(f"restore {snapshot.path}: {error}")
        return failures

    def install(self) -> dict[str, object]:
        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

        with _open_payload(self.layout, self.owner, self.architecture) as payload:
            self._prepare_directories()
            lock_fd = self._install_lock()
            try:
                old_current = self._current_release()
                if (
                    _socket_exists(self.layout.runtime_socket)
                    and old_current != payload.manifest.release_id
                ):
                    raise BootstrapError(
                        "refusing to switch userspace releases while the daemon is running"
                    )
                self._check_foreign_bluetooth_preload()
                created_version = self._install_version(payload)
                snapshots: list[_FileSnapshot] = []
                current_snapshot: _LinkSnapshot | None = None
                wants_snapshot: _LinkSnapshot | None = None
                changed = created_version
                try:
                    for source, target, mode in self._stable_sources(
                        payload.manifest.release_id
                    ):
                        contents = _read_regular_file(
                            source, self.owner, mode, MAX_MANAGED_FILE_SIZE
                        )
                        snapshot = _snapshot_managed_file(target, self.owner, mode)
                        snapshots.append(snapshot)
                        if not snapshot.existed or snapshot.contents != contents:
                            _atomic_write(target, contents, mode)
                            changed = True

                    current_snapshot = _snapshot_link(
                        self.layout.current,
                        re.compile(r"versions/[0-9a-f]{64}"),
                        self.owner,
                    )
                    desired_current = f"versions/{payload.manifest.release_id}"
                    if current_snapshot.target != desired_current:
                        _atomic_symlink(self.layout.current, desired_current)
                        changed = True

                    wants_snapshot = _snapshot_link(
                        self.layout.service_wants_link,
                        "../ds5bridge.service",
                        self.owner,
                    )
                    if not wants_snapshot.existed:
                        _atomic_symlink(
                            self.layout.service_wants_link, "../ds5bridge.service"
                        )
                        changed = True

                    self._runner().daemon_reload()
                except Exception as primary:
                    failures: list[str] = []
                    if wants_snapshot is not None and not wants_snapshot.existed:
                        try:
                            current_wants = _snapshot_link(
                                self.layout.service_wants_link,
                                "../ds5bridge.service",
                                self.owner,
                            )
                            if current_wants.existed:
                                self.layout.service_wants_link.unlink()
                                _fsync_directory(self.layout.wants_dir)
                        except FileNotFoundError:
                            pass
                        except Exception as error:
                            failures.append(f"restore service enablement: {error}")
                    if current_snapshot is not None:
                        try:
                            current_link = _snapshot_link(
                                self.layout.current,
                                re.compile(r"versions/[0-9a-f]{64}"),
                                self.owner,
                            )
                            if (
                                current_link.existed
                                and current_link.target != desired_current
                            ):
                                raise BootstrapError(
                                    "refusing to overwrite a concurrently changed current link"
                                )
                            if current_snapshot.existed and current_snapshot.target is not None:
                                _atomic_symlink(
                                    self.layout.current, current_snapshot.target
                                )
                            else:
                                try:
                                    self.layout.current.unlink()
                                    _fsync_directory(self.layout.state_root)
                                except FileNotFoundError:
                                    pass
                        except Exception as error:
                            failures.append(f"restore current release: {error}")
                    failures.extend(self._restore_files(snapshots))
                    try:
                        self._runner().daemon_reload()
                    except Exception as error:
                        failures.append(f"reload restored systemd state: {error}")
                    detail = f"; rollback also failed: {'; '.join(failures)}" if failures else ""
                    raise BootstrapError(f"bootstrap install failed: {primary}{detail}") from primary

                result = self._status_with_payload(payload.manifest)
                result.update(
                    {
                        "changed": changed,
                        "previous_release": old_current,
                        "activation_required": True,
                        "activation_reason": "reboot_or_explicit_activation_required",
                    }
                )
                return result
            finally:
                os.close(lock_fd)


def default_bootstrap() -> Bootstrap:
    """The only production layout exposed to the Decky backend."""

    return Bootstrap(Layout(_plugin_root()))


def _plugin_root() -> Path:
    """Locate the Decky root from its supported ``py_modules`` layout."""

    backend_root = Path(__file__).absolute().parent
    py_modules = backend_root.parent
    if backend_root.name != "ds5bridge_backend" or py_modules.name != "py_modules":
        raise BootstrapError("backend is outside the fixed Decky py_modules layout")
    return py_modules.parent
