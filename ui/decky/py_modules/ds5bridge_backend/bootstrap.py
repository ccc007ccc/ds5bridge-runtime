"""Fixed SteamOS bootstrap for the root-owned Decky backend.

The panel cannot choose a command, URL or path.  This module knows one packaged
payload and one system layout, validates every byte before mutation, installs a
root-owned immutable version, then publishes fixed systemd/WirePlumber files.
Installation starts only the management daemon; it does not restart Bluetooth,
refresh WirePlumber or load a kernel module.  After the verified kernel bundle
is loaded, a separate confirmed completion step refreshes WirePlumber and
Bluetooth so both integrations take effect together.  A separate confirmed
removal transaction deletes only the fixed system files and retains versioned
userspace, settings and kernel-manager state.  An independently confirmed purge
validates every supported retained-state schema before deleting planned entries.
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
BOOTSTRAP_STATUS_SCHEMA = 2
INTEGRATION_ACTIVATION_SCHEMA = 1
INTEGRATION_READINESS_SCHEMA = 1
PRODUCT = "ds5bridge"
MANAGED_MARKER = b"# DS5Bridge managed file v1\n"
PACKAGE_FILE_MODE = 0o755
MAX_MANIFEST_SIZE = 64 * 1024
MAX_MANAGED_FILE_SIZE = 256 * 1024
MAX_ACTIVATION_STATE_SIZE = 4 * 1024
ACTIVATION_TIMEOUT_SECONDS = 10.0
ACTIVATION_POLL_SECONDS = 0.05
RELEASE_RE = re.compile(r"[0-9a-f]{64}")
VERSION_RE = re.compile(r"[0-9A-Za-z][0-9A-Za-z.+_-]{0,63}")
SHA256_RE = re.compile(r"[0-9a-f]{64}")
INVOCATION_ID_RE = re.compile(r"[0-9a-f]{32}")
BOOT_ID_RE = re.compile(
    r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
)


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
class ServiceInstances:
    bluetooth: str | None
    wireplumber: str | None


@dataclass(frozen=True)
class IntegrationActivation:
    release_id: str
    boot_id: str
    bluetooth: str | None
    wireplumber: str | None


@dataclass(frozen=True)
class IntegrationReadiness:
    release_id: str
    ready: bool


@dataclass(frozen=True)
class Layout:
    package_root: Path
    state_parent: Path = Path("/var/lib")
    scratch_parent: Path = Path("/var/tmp")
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
    boot_id_path: Path = Path("/proc/sys/kernel/random/boot_id")
    desktop_uid: int | None = None

    @property
    def state_root(self) -> Path:
        return self.state_parent / "ds5bridge"

    @property
    def build_scratch_root(self) -> Path:
        return self.scratch_parent / "ds5bridge"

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

    @property
    def integration_activation(self) -> Path:
        return self.state_root / "integration-activation.json"

    @property
    def integration_readiness(self) -> Path:
        return self.state_root / "integration-readiness.json"


class SystemRunner(Protocol):
    def daemon_reload(self) -> None: ...

    def stop_daemon(self) -> None: ...

    def start_daemon(self) -> None: ...

    def daemon_running(self, socket_path: Path) -> bool: ...

    def service_instances(self, desktop_uid: int) -> ServiceInstances: ...

    def restart_wireplumber(self, desktop_uid: int) -> None: ...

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

    def _execute(
        self, arguments: list[str], action: str, timeout: int
    ) -> subprocess.CompletedProcess[bytes]:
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
        return completed

    def _run(self, arguments: list[str], action: str, timeout: int) -> None:
        self._execute(arguments, action, timeout)

    def _invocation_id(self, arguments: list[str], unit: str) -> str | None:
        completed = self._execute(
            [
                *arguments,
                "show",
                "--property=ActiveState",
                "--property=InvocationID",
                unit,
            ],
            f"inspect {unit}",
            10,
        )
        fields: dict[str, str] = {}
        for raw_line in completed.stdout.decode("utf-8", "strict").splitlines():
            name, separator, value = raw_line.partition("=")
            if not separator or name in fields:
                raise BootstrapError(f"systemctl returned invalid state for {unit}")
            fields[name] = value
        if set(fields) != {"ActiveState", "InvocationID"}:
            raise BootstrapError(f"systemctl returned incomplete state for {unit}")
        if fields["ActiveState"] not in {"active", "activating", "reloading"}:
            return None
        invocation_id = fields["InvocationID"]
        if INVOCATION_ID_RE.fullmatch(invocation_id) is None:
            raise BootstrapError(f"systemctl returned an invalid invocation ID for {unit}")
        return invocation_id

    def daemon_reload(self) -> None:
        self._run(["daemon-reload"], "daemon-reload", 15)

    def stop_daemon(self) -> None:
        self._run(["stop", "ds5bridge.service"], "stop ds5bridge.service", 60)

    def start_daemon(self) -> None:
        self._run(["start", "ds5bridge.service"], "start ds5bridge.service", 60)

    def daemon_running(self, socket_path: Path) -> bool:
        return _daemon_accepting(socket_path)

    def service_instances(self, desktop_uid: int) -> ServiceInstances:
        user = [f"--machine={desktop_uid}@.host", "--user"]
        return ServiceInstances(
            bluetooth=self._invocation_id([], "bluetooth.service"),
            wireplumber=self._invocation_id(user, "wireplumber.service"),
        )

    def restart_wireplumber(self, desktop_uid: int) -> None:
        self._run(
            [
                f"--machine={desktop_uid}@.host",
                "--user",
                "restart",
                "wireplumber.service",
            ],
            "restart the desktop WirePlumber service",
            60,
        )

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


def _json_without_duplicate_keys(
    contents: bytes, description: str = "payload manifest"
) -> object:
    def object_pairs(pairs: list[tuple[str, object]]) -> dict[str, object]:
        result: dict[str, object] = {}
        for key, value in pairs:
            if key in result:
                raise BootstrapError(f"duplicate {description} JSON field {key}")
            result[key] = value
        return result

    try:
        return json.loads(contents, object_pairs_hook=object_pairs)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BootstrapError(f"invalid {description} JSON: {error}") from error


def _optional_invocation_id(value: object, description: str) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str) or INVOCATION_ID_RE.fullmatch(value) is None:
        raise BootstrapError(f"integration activation has an invalid {description}")
    return value


def _parse_integration_activation(contents: bytes) -> IntegrationActivation:
    value = _json_without_duplicate_keys(contents, "integration activation")
    if not isinstance(value, dict) or set(value) != {
        "schema",
        "release_id",
        "boot_id",
        "bluetooth_invocation_id",
        "wireplumber_invocation_id",
    }:
        raise BootstrapError("integration activation has missing or unknown fields")
    if type(value["schema"]) is not int or value["schema"] != INTEGRATION_ACTIVATION_SCHEMA:
        raise BootstrapError("integration activation schema is unsupported")
    release_id = value["release_id"]
    boot_id = value["boot_id"]
    if not isinstance(release_id, str) or RELEASE_RE.fullmatch(release_id) is None:
        raise BootstrapError("integration activation release is invalid")
    if not isinstance(boot_id, str) or BOOT_ID_RE.fullmatch(boot_id) is None:
        raise BootstrapError("integration activation boot ID is invalid")
    return IntegrationActivation(
        release_id=release_id,
        boot_id=boot_id,
        bluetooth=_optional_invocation_id(
            value["bluetooth_invocation_id"], "Bluetooth invocation ID"
        ),
        wireplumber=_optional_invocation_id(
            value["wireplumber_invocation_id"], "WirePlumber invocation ID"
        ),
    )


def _integration_activation_bytes(value: IntegrationActivation) -> bytes:
    document = {
        "schema": INTEGRATION_ACTIVATION_SCHEMA,
        "release_id": value.release_id,
        "boot_id": value.boot_id,
        "bluetooth_invocation_id": value.bluetooth,
        "wireplumber_invocation_id": value.wireplumber,
    }
    return (json.dumps(document, indent=2, sort_keys=True) + "\n").encode("utf-8")


def _parse_integration_readiness(contents: bytes) -> IntegrationReadiness:
    value = _json_without_duplicate_keys(contents, "integration readiness")
    if not isinstance(value, dict) or set(value) != {
        "schema",
        "release_id",
        "ready",
    }:
        raise BootstrapError("integration readiness has missing or unknown fields")
    if type(value["schema"]) is not int or value["schema"] != INTEGRATION_READINESS_SCHEMA:
        raise BootstrapError("integration readiness schema is unsupported")
    release_id = value["release_id"]
    ready = value["ready"]
    if not isinstance(release_id, str) or RELEASE_RE.fullmatch(release_id) is None:
        raise BootstrapError("integration readiness release is invalid")
    if type(ready) is not bool:
        raise BootstrapError("integration readiness flag is invalid")
    return IntegrationReadiness(release_id=release_id, ready=ready)


def _integration_readiness_bytes(value: IntegrationReadiness) -> bytes:
    document = {
        "schema": INTEGRATION_READINESS_SCHEMA,
        "release_id": value.release_id,
        "ready": value.ready,
    }
    return (json.dumps(document, indent=2, sort_keys=True) + "\n").encode("utf-8")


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


def _snapshot_owned_file(
    path: Path, owner: int, mode: int, maximum: int
) -> _FileSnapshot:
    try:
        path.lstat()
    except FileNotFoundError:
        return _FileSnapshot(path, False, mode=mode)
    return _FileSnapshot(
        path,
        True,
        _read_regular_file(path, owner, mode, maximum),
        mode,
    )


def _restore_owned_file(
    snapshot: _FileSnapshot,
    replacement: bytes,
    owner: int,
    maximum: int,
) -> None:
    try:
        snapshot.path.lstat()
    except FileNotFoundError:
        current = None
    else:
        current = _read_regular_file(
            snapshot.path, owner, snapshot.mode, maximum
        )
    if current is not None and current != replacement:
        raise BootstrapError(f"refusing to replace changed file {snapshot.path}")
    if snapshot.existed:
        _atomic_write(snapshot.path, snapshot.contents, snapshot.mode)
    elif current is not None:
        snapshot.path.unlink()
        _fsync_directory(snapshot.path.parent)


def _read_boot_id(path: Path, owner: int) -> str:
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError as error:
        raise BootstrapError(f"cannot read the current boot ID: {error}") from error
    try:
        metadata = os.fstat(descriptor)
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != owner
            or metadata.st_mode & 0o222
        ):
            raise BootstrapError("the current boot ID has unsafe metadata")
        try:
            boot_id = _read_fd(descriptor, 128).decode("ascii").strip()
        except UnicodeDecodeError as error:
            raise BootstrapError("the current boot ID is not ASCII") from error
    finally:
        os.close(descriptor)
    if BOOT_ID_RE.fullmatch(boot_id) is None:
        raise BootstrapError("the current boot ID is invalid")
    return boot_id


def _integration_services_refreshed(
    activation: IntegrationActivation | None,
    release_id: str,
    boot_id: str,
    services: ServiceInstances,
) -> bool:
    if (
        activation is None
        or activation.release_id != release_id
        or services.bluetooth is None
        or services.wireplumber is None
    ):
        return False
    if activation.boot_id != boot_id:
        return True
    return (
        services.bluetooth != activation.bluetooth
        and services.wireplumber != activation.wireplumber
    )


def _integration_is_active(
    activation: IntegrationActivation | None,
    readiness: IntegrationReadiness | None,
    release_id: str,
    boot_id: str,
    services: ServiceInstances,
) -> bool:
    if (
        readiness is None
        or readiness.release_id != release_id
        or not _integration_services_refreshed(
            activation, release_id, boot_id, services
        )
    ):
        return False
    # A later boot necessarily created fresh BlueZ and WirePlumber instances
    # from the published files.  In the installation boot, only the explicit
    # completion transaction may assert that both services were refreshed.
    return readiness.ready or activation is not None and activation.boot_id != boot_id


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


def _validated_desktop_uid(layout: Layout, owner: int) -> int:
    if layout.desktop_uid is not None:
        if (
            type(layout.desktop_uid) is not int
            or not 0 < layout.desktop_uid <= 0xFFFFFFFF
        ):
            raise BootstrapError("the configured desktop uid is invalid")
        return layout.desktop_uid

    plugins = layout.package_root.parent
    homebrew = plugins.parent
    home = homebrew.parent
    if plugins.name != "plugins" or homebrew.name != "homebrew":
        raise BootstrapError("the Decky plugin is outside the supported homebrew layout")
    try:
        homebrew_metadata = homebrew.lstat()
        home_metadata = home.lstat()
    except OSError as error:
        raise BootstrapError(f"cannot inspect the Decky desktop user: {error}") from error
    desktop_uid = homebrew_metadata.st_uid
    if (
        desktop_uid == owner
        or desktop_uid <= 0
        or not stat.S_ISDIR(homebrew_metadata.st_mode)
        or stat.S_ISLNK(homebrew_metadata.st_mode)
        or homebrew_metadata.st_mode & 0o022
        or not stat.S_ISDIR(home_metadata.st_mode)
        or stat.S_ISLNK(home_metadata.st_mode)
        or home_metadata.st_uid != desktop_uid
        or home_metadata.st_mode & 0o022
    ):
        raise BootstrapError("the Decky desktop user layout is unsafe")
    runtime = Path("/run/user") / str(desktop_uid)
    try:
        runtime_metadata = runtime.lstat()
    except OSError as error:
        raise BootstrapError(
            f"the Decky desktop user manager is unavailable: {error}"
        ) from error
    if (
        not stat.S_ISDIR(runtime_metadata.st_mode)
        or stat.S_ISLNK(runtime_metadata.st_mode)
        or runtime_metadata.st_uid != desktop_uid
        or runtime_metadata.st_mode & 0o022
    ):
        raise BootstrapError("the Decky desktop runtime directory is unsafe")
    return desktop_uid


def _module_runtime_ready(layout: Layout, owner: int, boot_id: str) -> bool:
    try:
        loaded = state_purge.inspect_loaded_attempt(layout.state_root, owner)
    except state_purge.PurgeError as error:
        raise BootstrapError(f"kernel ownership state is invalid: {error}") from error
    if (
        loaded is None
        or loaded["boot_id"] != boot_id
        or loaded["kernel_release"] != platform.release()
    ):
        return False
    required = (
        layout.module_root / "ds5bridge_gadget",
        layout.module_root / "ds5bridge_vhci",
        layout.project_udc,
        layout.project_uac_state,
        layout.project_uac_device,
    )
    return all(_path_present(path) for path in required)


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

    def _desktop_uid(self) -> int:
        return _validated_desktop_uid(self.layout, self.owner)

    def _boot_id(self) -> str:
        return _read_boot_id(self.layout.boot_id_path, self.owner)

    def _activation_snapshot(self) -> tuple[_FileSnapshot, IntegrationActivation | None]:
        snapshot = _snapshot_owned_file(
            self.layout.integration_activation,
            self.owner,
            0o600,
            MAX_ACTIVATION_STATE_SIZE,
        )
        activation = (
            _parse_integration_activation(snapshot.contents)
            if snapshot.existed
            else None
        )
        return snapshot, activation

    def _readiness_snapshot(self) -> tuple[_FileSnapshot, IntegrationReadiness | None]:
        snapshot = _snapshot_owned_file(
            self.layout.integration_readiness,
            self.owner,
            0o600,
            MAX_ACTIVATION_STATE_SIZE,
        )
        readiness = (
            _parse_integration_readiness(snapshot.contents)
            if snapshot.existed
            else None
        )
        return snapshot, readiness

    def _new_activation(
        self,
        release_id: str,
        runner: SystemRunner,
        desktop_uid: int,
    ) -> IntegrationActivation:
        services = runner.service_instances(desktop_uid)
        return IntegrationActivation(
            release_id=release_id,
            boot_id=self._boot_id(),
            bluetooth=services.bluetooth,
            wireplumber=services.wireplumber,
        )

    def _wait_for_daemon(
        self, runner: SystemRunner, expected: bool, failure: str
    ) -> None:
        deadline = time.monotonic() + ACTIVATION_TIMEOUT_SECONDS
        while runner.daemon_running(self.layout.runtime_socket) != expected:
            if time.monotonic() >= deadline:
                raise BootstrapError(failure)
            time.sleep(ACTIVATION_POLL_SECONDS)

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

    def _status_with_payload(
        self,
        packaged: PayloadManifest,
        runner: SystemRunner | None = None,
    ) -> dict[str, object]:
        runner = runner or self._runner()
        current = self._current_release()
        configured = current is not None and self._stable_files_match(current)
        daemon_running = runner.daemon_running(self.layout.runtime_socket)
        integration_active = False
        if configured and current is not None:
            _snapshot, activation = self._activation_snapshot()
            _readiness_snapshot, readiness = self._readiness_snapshot()
            desktop_uid = self._desktop_uid()
            integration_active = _integration_is_active(
                activation,
                readiness,
                current,
                self._boot_id(),
                runner.service_instances(desktop_uid),
            )
        runtime_residue = _runtime_residue(self.layout)
        integration_residue = _integration_residue(self.layout)
        retained_state = _path_present(self.layout.state_root) or _path_present(
            self.layout.build_scratch_root
        )
        purge_error: str | None = None
        retained_data: list[str] = []
        purge_plans: tuple[state_purge.PurgePlan, ...] = ()
        if retained_state:
            try:
                purge_plans = state_purge.inspect_managed_state(
                    self.layout.state_root,
                    self.layout.build_scratch_root,
                    self.owner,
                )
                retained_data = sorted(
                    {category for plan in purge_plans for category in plan.categories}
                )
            except state_purge.PurgeError as error:
                purge_error = str(error)

        if purge_error is not None:
            purge_blocked_reason = "retained_state_unsafe"
        elif not retained_state or not purge_plans:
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
            "schema": BOOTSTRAP_STATUS_SCHEMA,
            "package_version": packaged.version,
            "package_release": packaged.release_id,
            "architecture": packaged.architecture,
            "installed": configured,
            "current_release": current,
            "update_available": current is not None and current != packaged.release_id,
            "service_enabled": configured,
            "daemon_running": daemon_running,
            "daemon_start_required": configured and not daemon_running,
            "integration_active": integration_active,
            "integration_activation_required": configured and not integration_active,
            "setup_completed": integration_active,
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

    def cleanup_status(
        self, runner: SystemRunner | None = None
    ) -> dict[str, object]:
        """Inspect only the verified installed tree for deferred uninstall.

        Decky Loader removes the plugin directory immediately after the backend
        uninstall hook returns.  A deferred cleanup job therefore cannot use
        the packaged payload as its trust anchor.  The immutable installed
        release, fixed integration paths and schema-aware retained-state
        validator remain available and are independently verified here.
        """

        runner = runner or self._runner()
        current = self._current_release()
        configured = current is not None and self._stable_files_match(current)
        return {
            "installed": configured,
            "daemon_running": runner.daemon_running(self.layout.runtime_socket),
            "runtime_residue": list(_runtime_residue(self.layout)),
            "integration_residue": list(_integration_residue(self.layout)),
            "retained_state": _path_present(self.layout.state_root)
            or _path_present(self.layout.build_scratch_root),
        }

    def start_daemon_for_uninstall(self) -> dict[str, object]:
        """Start only an already verified installation for owned cleanup."""

        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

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
            runner = self._runner()
            if not runner.daemon_running(self.layout.runtime_socket):
                runner.start_daemon()
                self._wait_for_daemon(
                    runner,
                    True,
                    "the daemon did not publish its control socket for uninstall cleanup",
                )
            return self.cleanup_status(runner)
        finally:
            os.close(lock_fd)

    def start(self) -> dict[str, object]:
        """Start only the installed management daemon."""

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
                runner = self._runner()
                changed = False
                if not runner.daemon_running(self.layout.runtime_socket):
                    runner.start_daemon()
                    self._wait_for_daemon(
                        runner,
                        True,
                        "the daemon did not publish its control socket after starting",
                    )
                    changed = True

                result = self._status_with_payload(payload.manifest, runner)
                result.update(
                    {
                        "started": True,
                        "changed": changed,
                    }
                )
                return result
            finally:
                os.close(lock_fd)

    def complete_setup(self) -> dict[str, object]:
        """Refresh desktop audio policy and Bluetooth after modules are ready."""

        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

        with _open_payload(self.layout, self.owner, self.architecture) as payload:
            try:
                self.layout.state_root.lstat()
            except FileNotFoundError as error:
                raise BootstrapError("the DS5Bridge system service is not installed") from error
            _validate_safe_directory(self.layout.state_root, self.owner, 0o755)
            desktop_uid = self._desktop_uid()
            lock_fd = self._install_lock()
            try:
                current = self._current_release()
                if current is None or not self._stable_files_match(current):
                    raise BootstrapError(
                        "the DS5Bridge system installation is incomplete or disabled"
                    )
                self._check_foreign_bluetooth_preload()
                runner = self._runner()
                if not runner.daemon_running(self.layout.runtime_socket):
                    raise BootstrapError("restore DS5Bridge before completing setup")
                boot_id = self._boot_id()
                if not _module_runtime_ready(self.layout, self.owner, boot_id):
                    raise BootstrapError(
                        "load the verified DS5Bridge kernel modules before completing setup"
                    )

                _snapshot, activation = self._activation_snapshot()
                _readiness_snapshot, readiness = self._readiness_snapshot()
                if activation is None or activation.release_id != current:
                    activation = self._new_activation(current, runner, desktop_uid)
                    _atomic_write(
                        self.layout.integration_activation,
                        _integration_activation_bytes(activation),
                        0o600,
                    )
                    readiness = None

                if readiness is None or readiness.release_id != current:
                    readiness = IntegrationReadiness(current, False)
                    _atomic_write(
                        self.layout.integration_readiness,
                        _integration_readiness_bytes(readiness),
                        0o600,
                    )

                services = runner.service_instances(desktop_uid)
                if _integration_is_active(
                    activation, readiness, current, boot_id, services
                ):
                    result = self._status_with_payload(payload.manifest, runner)
                    result.update({"setup_completed": True, "changed": False})
                    return result

                if _integration_services_refreshed(
                    activation, current, boot_id, services
                ):
                    _atomic_write(
                        self.layout.integration_readiness,
                        _integration_readiness_bytes(
                            IntegrationReadiness(current, True)
                        ),
                        0o600,
                    )
                    result = self._status_with_payload(payload.manifest, runner)
                    result.update({"setup_completed": True, "changed": True})
                    return result

                runner.restart_wireplumber(desktop_uid)
                runner.restart_bluetooth()
                deadline = time.monotonic() + ACTIVATION_TIMEOUT_SECONDS
                while True:
                    services = runner.service_instances(desktop_uid)
                    if _integration_services_refreshed(
                        activation, current, boot_id, services
                    ):
                        break
                    if time.monotonic() >= deadline:
                        raise BootstrapError(
                            "setup services restarted but their new instances could not be verified"
                        )
                    time.sleep(ACTIVATION_POLL_SECONDS)

                _atomic_write(
                    self.layout.integration_readiness,
                    _integration_readiness_bytes(IntegrationReadiness(current, True)),
                    0o600,
                )

                result = self._status_with_payload(payload.manifest, runner)
                result.update({"setup_completed": True, "changed": True})
                return result
            finally:
                os.close(lock_fd)

    def remove(self) -> dict[str, object]:
        """Remove only fixed system integration after runtime is already empty."""

        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

        with _open_payload(self.layout, self.owner, self.architecture) as payload:
            return self._remove_integration(payload.manifest)

    def remove_for_uninstall(self) -> dict[str, object]:
        """Remove verified integration after Loader has deleted the plugin."""

        return self._remove_integration(None)

    def _remove_integration(
        self, packaged: PayloadManifest | None
    ) -> dict[str, object]:
        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

        try:
            self.layout.state_root.lstat()
        except FileNotFoundError as error:
            raise BootstrapError("the DS5Bridge system service is not installed") from error
        _validate_safe_directory(self.layout.state_root, self.owner, 0o755)
        desktop_uid = self._desktop_uid()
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
            daemon_was_running = runner.daemon_running(self.layout.runtime_socket)
            daemon_stopped = False
            mutated = False
            services_touched = False
            try:
                runner.stop_daemon()
                self._wait_for_daemon(
                    runner,
                    False,
                    "the daemon did not stop before the removal timeout",
                )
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
                services_touched = True
                runner.restart_wireplumber(desktop_uid)
                runner.restart_bluetooth()
            except Exception as primary:
                failures: list[str] = []
                if mutated:
                    failures.extend(_restore_removed_files(snapshots, self.owner))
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
                if services_touched:
                    try:
                        runner.restart_wireplumber(desktop_uid)
                        runner.restart_bluetooth()
                    except Exception as error:
                        failures.append(f"restart restored integration services: {error}")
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

            result = (
                self._status_with_payload(packaged, runner)
                if packaged is not None
                else self.cleanup_status(runner)
            )
            result.update(
                {
                    "removed": True,
                    "retained_state": True,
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
            return self._purge_state(payload.manifest)

    def purge_for_uninstall(self) -> dict[str, object]:
        """Purge schema-validated state without the removed plugin payload."""

        return self._purge_state(None)

    def _purge_state(self, packaged: PayloadManifest | None) -> dict[str, object]:
        if self.require_root and os.geteuid() != 0:
            raise BootstrapError("the Decky bootstrap requires root")

        state_present = _path_present(self.layout.state_root)
        scratch_present = _path_present(self.layout.build_scratch_root)
        if not state_present and not scratch_present:
            raise BootstrapError("there is no retained DS5Bridge state to purge")
        if state_present:
            _validate_safe_directory(self.layout.state_root, self.owner)
        lock_fd = self._install_lock() if state_present else None
        try:
            integration = _integration_residue(self.layout)
            if integration:
                raise BootstrapError(
                    "remove DS5Bridge system integration before purge: "
                    + ", ".join(integration)
                )
            runner = self._runner()
            if runner.daemon_running(self.layout.runtime_socket):
                raise BootstrapError("stop the DS5Bridge daemon before purge")
            residue = _runtime_residue(self.layout)
            if residue:
                raise BootstrapError(
                    "unload the owned kernel bundle before purge: "
                    + ", ".join(residue)
                )
            try:
                plans = state_purge.inspect_managed_state(
                    self.layout.state_root,
                    self.layout.build_scratch_root,
                    self.owner,
                )
                if not plans:
                    raise BootstrapError("there is no retained DS5Bridge state to purge")
                removed_categories = state_purge.execute_plans(plans)
            except state_purge.PurgeError as error:
                raise BootstrapError(f"retained-state purge refused: {error}") from error

            result = (
                self._status_with_payload(packaged, runner)
                if packaged is not None
                else self.cleanup_status(runner)
            )
            result.update(
                {
                    "purged": True,
                    "retained_state": False,
                    "retained_data": [],
                    "purged_data": list(removed_categories),
                }
            )
            return result
        finally:
            if lock_fd is not None:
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
            raise BootstrapError(
                "another DS5Bridge lifecycle or bootstrap operation is running"
            ) from error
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
            desktop_uid = self._desktop_uid()
            runner = self._runner()
            self._prepare_directories()
            lock_fd = self._install_lock()
            try:
                old_current = self._current_release()
                desired_release = payload.manifest.release_id
                desired_current = f"versions/{desired_release}"
                daemon_was_running = runner.daemon_running(
                    self.layout.runtime_socket
                )
                if daemon_was_running and old_current is None:
                    raise BootstrapError(
                        "refusing to adopt an unrecorded daemon on the control socket"
                    )
                snapshots: list[_FileSnapshot] = []
                current_snapshot: _LinkSnapshot | None = None
                wants_snapshot: _LinkSnapshot | None = None
                activation_snapshot: _FileSnapshot | None = None
                activation_replacement: bytes | None = None
                readiness_snapshot: _FileSnapshot | None = None
                readiness_replacement: bytes | None = None
                daemon_start_attempted = False
                changed = False
                try:
                    published_install_matches = (
                        old_current == desired_release
                        and old_current is not None
                        and self._stable_files_match(old_current)
                    )
                    if daemon_was_running and not published_install_matches:
                        runner.stop_daemon()
                        self._wait_for_daemon(
                            runner,
                            False,
                            "the old daemon did not stop before the update timeout",
                        )

                    self._check_foreign_bluetooth_preload()
                    changed = self._install_version(payload)
                    for source, target, mode in self._stable_sources(
                        desired_release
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

                    runner.daemon_reload()

                    activation_snapshot, activation = self._activation_snapshot()
                    readiness_snapshot, readiness = self._readiness_snapshot()
                    integration_changed = (
                        changed
                        or activation is None
                        or activation.release_id != desired_release
                    )
                    if integration_changed:
                        activation = self._new_activation(
                            desired_release, runner, desktop_uid
                        )
                        activation_replacement = _integration_activation_bytes(
                            activation
                        )
                        _atomic_write(
                            self.layout.integration_activation,
                            activation_replacement,
                            0o600,
                        )
                        changed = True

                    if integration_changed:
                        desired_readiness = IntegrationReadiness(
                            desired_release, False
                        )
                    elif (
                        readiness is not None
                        and readiness.release_id == desired_release
                    ):
                        desired_readiness = readiness
                    else:
                        desired_readiness = IntegrationReadiness(
                            desired_release,
                            _integration_services_refreshed(
                                activation,
                                desired_release,
                                self._boot_id(),
                                runner.service_instances(desktop_uid),
                            ),
                        )
                    readiness_replacement = _integration_readiness_bytes(
                        desired_readiness
                    )
                    if (
                        not readiness_snapshot.existed
                        or readiness_snapshot.contents != readiness_replacement
                    ):
                        _atomic_write(
                            self.layout.integration_readiness,
                            readiness_replacement,
                            0o600,
                        )
                        changed = True
                    else:
                        readiness_replacement = None

                    if not runner.daemon_running(self.layout.runtime_socket):
                        daemon_start_attempted = True
                        runner.start_daemon()
                        self._wait_for_daemon(
                            runner,
                            True,
                            "the installed daemon did not publish its control socket",
                        )
                except Exception as primary:
                    failures: list[str] = []
                    if (
                        daemon_start_attempted
                        and runner.daemon_running(self.layout.runtime_socket)
                    ):
                        try:
                            runner.stop_daemon()
                            self._wait_for_daemon(
                                runner,
                                False,
                                "the new daemon did not stop during rollback",
                            )
                        except Exception as error:
                            failures.append(f"stop new daemon: {error}")
                    if (
                        activation_snapshot is not None
                        and activation_replacement is not None
                    ):
                        try:
                            _restore_owned_file(
                                activation_snapshot,
                                activation_replacement,
                                self.owner,
                                MAX_ACTIVATION_STATE_SIZE,
                            )
                        except Exception as error:
                            failures.append(f"restore integration activation: {error}")
                    if (
                        readiness_snapshot is not None
                        and readiness_replacement is not None
                    ):
                        try:
                            _restore_owned_file(
                                readiness_snapshot,
                                readiness_replacement,
                                self.owner,
                                MAX_ACTIVATION_STATE_SIZE,
                            )
                        except Exception as error:
                            failures.append(f"restore integration readiness: {error}")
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
                        runner.daemon_reload()
                    except Exception as error:
                        failures.append(f"reload restored systemd state: {error}")
                    if (
                        daemon_was_running
                        and old_current is not None
                        and not runner.daemon_running(self.layout.runtime_socket)
                    ):
                        try:
                            runner.start_daemon()
                            self._wait_for_daemon(
                                runner,
                                True,
                                "the previous daemon did not restart during rollback",
                            )
                        except Exception as error:
                            failures.append(f"restart previous daemon: {error}")
                    detail = f"; rollback also failed: {'; '.join(failures)}" if failures else ""
                    raise BootstrapError(f"bootstrap install failed: {primary}{detail}") from primary

                result = self._status_with_payload(payload.manifest, runner)
                result.update(
                    {
                        "changed": changed,
                        "previous_release": old_current,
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
