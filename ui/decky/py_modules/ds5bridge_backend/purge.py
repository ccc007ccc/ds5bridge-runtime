#!/usr/bin/python3
"""Schema-aware deletion of DS5Bridge-owned persistent state.

The validator builds a complete post-order deletion plan before it mutates
anything.  Unknown schemas, names, links, hard links, owners, modes and special
files fail closed.  The one intentionally opaque subtree is rootless Podman's
private storage inside a recorded local-build workspace; the recorded desktop
uid empties it, then root revalidates and removes only the empty top directory.
"""

from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import os
import re
import socket
import stat
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Iterable


PRODUCT = "ds5bridge"
PAYLOAD_MANIFEST_SCHEMA = 1
SETTINGS_VERSIONS = {1, 2}
LIFECYCLE_SCHEMAS = {1, 2}
INTEGRATION_ACTIVATION_SCHEMA = 1
INTEGRATION_READINESS_SCHEMA = 1
KERNEL_STATE_SCHEMA = 5
CACHE_RECEIPT_SCHEMA = 1
BUILD_WORKSPACE_SCHEMA = 1
MANAGED_MARKER = b"# DS5Bridge managed file v1\n"

MAX_JSON_SIZE = 1024 * 1024
MAX_SETTINGS_SIZE = 64 * 1024
MAX_MANIFEST_SIZE = 64 * 1024
MAX_MANAGED_FILE_SIZE = 256 * 1024
MAX_COMPRESSED_MODULE_SIZE = 16 * 1024 * 1024
MAX_UNCOMPRESSED_MODULE_SIZE = 64 * 1024 * 1024
MAX_BUILD_ARCHIVE_SIZE = 64 * 1024 * 1024
MAX_BUILD_ENTRY_SIZE = 32 * 1024 * 1024
MAX_BUILD_TREE_SIZE = 256 * 1024 * 1024
MAX_BUILD_ENTRIES = 16 * 1024
MAX_BUILDER_ARCHIVE_SIZE = 2 * 1024 * 1024 * 1024
MAX_BUILDER_UNCOMPRESSED_SIZE = 4 * 1024 * 1024 * 1024
MAX_HEADERS_ARCHIVE_SIZE = 1024 * 1024 * 1024
MAX_HEADERS_STREAM_SIZE = MAX_HEADERS_ARCHIVE_SIZE + 1024 * 1024

HEX64_RE = re.compile(r"[0-9a-f]{64}")
INVOCATION_ID_RE = re.compile(r"[0-9a-f]{32}")
BOOT_ID_RE = re.compile(
    r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
)
VERSION_RE = re.compile(r"[0-9A-Za-z][0-9A-Za-z.+_-]{0,63}")
DOWNLOAD_RE = re.compile(r"\.download-[0-9]+-[0-9]+")
INCOMING_RE = re.compile(r"\.incoming-[0-9]+-[0-9]+")
BUILD_RE = re.compile(r"\.build-[0-9]+-[0-9]+")

EXPECTED_VERSION_FILES: dict[str, tuple[int, int, bool]] = {
    "bin/ds5bridged": (0o755, 64 * 1024 * 1024, True),
    "lib/libds5_uhid_hook.so": (0o644, 16 * 1024 * 1024, True),
    "systemd/ds5bridge.service": (0o644, MAX_MANAGED_FILE_SIZE, False),
    "systemd/bluetooth.service.d/50-ds5bridge-hook.conf": (
        0o644,
        MAX_MANAGED_FILE_SIZE,
        False,
    ),
    "wireplumber/90-ds5bridge-usb-audio.conf": (
        0o644,
        MAX_MANAGED_FILE_SIZE,
        False,
    ),
}
COMPRESSED_MODULE_FILES = {
    "ds5bridge_gadget.ko.zst",
    "ds5bridge_vhci.ko.zst",
}
BUILD_OUTPUT_FILES = {
    "SHA256SUMS",
    "ds5bridge_gadget.ko",
    "ds5bridge_gadget.ko.zst",
    "ds5bridge_vhci.ko",
    "ds5bridge_vhci.ko.zst",
    "manifest.json",
}

FIXED_INTEGRATION_PATHS = (
    Path("/etc/systemd/system/ds5bridge.service"),
    Path("/etc/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf"),
    Path("/etc/systemd/system/multi-user.target.wants/ds5bridge.service"),
    Path("/etc/xdg/wireplumber/wireplumber.conf.d/90-ds5bridge-usb-audio.conf"),
    Path("/usr/lib/systemd/system/ds5bridge.service"),
    Path("/lib/systemd/system/ds5bridge.service"),
    Path("/usr/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf"),
    Path("/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf"),
    Path("/usr/lib/udev/rules.d/61-ds5bridge-internal-audio.rules"),
    Path("/lib/udev/rules.d/61-ds5bridge-internal-audio.rules"),
    Path("/usr/share/wireplumber/wireplumber.conf.d/90-ds5bridge-usb-audio.conf"),
)
FIXED_RUNTIME_PATHS = (
    Path("/sys/module/ds5bridge_gadget"),
    Path("/sys/module/ds5bridge_vhci"),
    Path("/sys/class/udc/ds5bridge-vhci-udc.0"),
    Path("/sys/class/misc/ds5bridge-uac-state"),
    Path("/dev/ds5bridge-uac-state"),
    Path("/sys/kernel/config/usb_gadget/ds5bridge_native"),
    Path("/sys/devices/platform/ds5bridge-vhci-hcd.0"),
    Path("/run/udev/rules.d/61-ds5bridge-internal-audio.rules"),
)
FIXED_RUNTIME_SOCKET = Path("/run/ds5bridge/control.sock")
FIXED_BUILD_SCRATCH_PARENT = Path("/var/tmp/ds5bridge")
FIXED_BUILD_SCRATCH_ROOT = FIXED_BUILD_SCRATCH_PARENT / "kernel-builds"
PURGE_REQUEST_FILE = ".purge-request"


class PurgeError(RuntimeError):
    """The retained state cannot be proven to belong to a supported schema."""


@dataclass(frozen=True)
class PlannedNode:
    path: Path
    device: int
    inode: int
    kind: str


@dataclass(frozen=True)
class OpaqueTree:
    node: PlannedNode
    manager_uid: int
    uid: int
    gid: int


@dataclass(frozen=True)
class PurgePlan:
    root: Path
    files: tuple[PlannedNode, ...]
    links: tuple[PlannedNode, ...]
    directories: tuple[PlannedNode, ...]
    opaque_trees: tuple[OpaqueTree, ...]
    categories: tuple[str, ...]


@dataclass
class _PinnedTraversalDirectory:
    path: Path
    descriptor: int
    device: int
    inode: int
    restore_mode: int


class _BuildTraversalGuard:
    """Expose only x permission on the fixed manager-owned build ancestry."""

    def __init__(self, directories: list[_PinnedTraversalDirectory]) -> None:
        self.directories = directories
        self.exposed = False
        self.closed = False

    @classmethod
    def open(cls, workspace: Path, owner: int) -> _BuildTraversalGuard:
        build_root = workspace.parent
        parent = build_root.parent
        if (
            BUILD_RE.fullmatch(workspace.name) is None
            or (parent.name, build_root.name)
            not in {("kernel", "builds"), ("ds5bridge", "kernel-builds")}
        ):
            raise PurgeError(f"invalid local-build traversal layout at {workspace}")
        specifications = (
            (parent, {0o700, 0o711, 0o755}),
            (build_root, {0o700, 0o711}),
            (workspace, {0o700, 0o711}),
        )
        directories: list[_PinnedTraversalDirectory] = []
        try:
            for path, modes in specifications:
                try:
                    descriptor = os.open(
                        path,
                        os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                    )
                except OSError as error:
                    raise PurgeError(
                        f"cannot pin local-build traversal directory {path}: {error}"
                    ) from error
                try:
                    metadata = os.fstat(descriptor)
                    path_metadata = path.lstat()
                    mode = _mode(metadata)
                    if (
                        not stat.S_ISDIR(metadata.st_mode)
                        or stat.S_ISLNK(metadata.st_mode)
                        or metadata.st_uid != owner
                        or metadata.st_mode & 0o6000
                        or metadata.st_mode & 0o022
                        or mode not in modes
                        or path_metadata.st_dev != metadata.st_dev
                        or path_metadata.st_ino != metadata.st_ino
                        or not stat.S_ISDIR(path_metadata.st_mode)
                        or stat.S_ISLNK(path_metadata.st_mode)
                    ):
                        raise PurgeError(
                            f"unsafe local-build traversal directory at {path}"
                        )
                    directories.append(
                        _PinnedTraversalDirectory(
                            path,
                            descriptor,
                            metadata.st_dev,
                            metadata.st_ino,
                            0o700 if mode == 0o711 else mode,
                        )
                    )
                except BaseException:
                    os.close(descriptor)
                    raise
            identities = {(item.device, item.inode) for item in directories}
            if len(identities) != len(directories):
                raise PurgeError(
                    f"aliased local-build traversal directory at {workspace}"
                )
            for directory in reversed(directories):
                try:
                    os.fchmod(directory.descriptor, directory.restore_mode)
                except OSError as error:
                    raise PurgeError(
                        f"cannot normalize local-build traversal directory "
                        f"{directory.path}: {error}"
                    ) from error
            return cls(directories)
        except BaseException:
            for directory in directories:
                os.close(directory.descriptor)
            raise

    def _verify_paths(self) -> None:
        for directory in self.directories:
            try:
                metadata = directory.path.lstat()
            except OSError as error:
                raise PurgeError(
                    f"cannot verify local-build traversal directory {directory.path}: {error}"
                ) from error
            if (
                not stat.S_ISDIR(metadata.st_mode)
                or stat.S_ISLNK(metadata.st_mode)
                or metadata.st_dev != directory.device
                or metadata.st_ino != directory.inode
            ):
                raise PurgeError(
                    f"local-build traversal directory was replaced at {directory.path}"
                )

    def expose(self) -> None:
        self._verify_paths()
        try:
            for directory in self.directories:
                os.fchmod(directory.descriptor, 0o711)
            self.exposed = True
            self.verify_exposed()
        except (OSError, PurgeError) as error:
            try:
                self.close()
            except PurgeError as restore_error:
                raise PurgeError(
                    f"cannot expose local-build traversal: {error}; "
                    f"restoration also failed: {restore_error}"
                ) from error
            if isinstance(error, PurgeError):
                raise
            raise PurgeError(f"cannot expose local-build traversal: {error}") from error

    def verify_exposed(self) -> None:
        self._verify_paths()
        if not self.exposed:
            raise PurgeError("local-build traversal guard is not active")
        for directory in self.directories:
            try:
                mode = _mode(os.fstat(directory.descriptor))
            except OSError as error:
                raise PurgeError(
                    f"cannot inspect exposed traversal directory {directory.path}: {error}"
                ) from error
            if mode != 0o711:
                raise PurgeError(
                    f"local-build traversal mode changed at {directory.path}"
                )

    def close(self) -> None:
        if self.closed:
            return
        first_error: PurgeError | None = None
        try:
            self._verify_paths()
        except PurgeError as error:
            first_error = error
        for directory in reversed(self.directories):
            try:
                os.fchmod(directory.descriptor, directory.restore_mode)
            except OSError as error:
                if first_error is None:
                    first_error = PurgeError(
                        f"cannot restore traversal mode at {directory.path}: {error}"
                    )
        for directory in self.directories:
            try:
                os.close(directory.descriptor)
            except OSError as error:
                if first_error is None:
                    first_error = PurgeError(
                        f"cannot close traversal directory {directory.path}: {error}"
                    )
        self.closed = True
        self.exposed = False
        if first_error is not None:
            raise first_error

    def __enter__(self) -> _BuildTraversalGuard:
        self.expose()
        return self

    def __exit__(self, exception_type, exception, traceback) -> bool:
        del exception_type, traceback
        try:
            self.close()
        except PurgeError as restore_error:
            if exception is not None:
                raise PurgeError(
                    f"{exception}; local-build traversal restoration failed: {restore_error}"
                ) from exception
            raise
        return False


def _node(path: Path, metadata: os.stat_result, kind: str) -> PlannedNode:
    return PlannedNode(path, metadata.st_dev, metadata.st_ino, kind)


def _mode(metadata: os.stat_result) -> int:
    return stat.S_IMODE(metadata.st_mode)


def _safe_name(name: str) -> bool:
    return bool(name) and name not in {".", ".."} and "/" not in name and "\0" not in name


def _is_int(value: object) -> bool:
    return type(value) is int


def _hex64(value: object) -> bool:
    return isinstance(value, str) and HEX64_RE.fullmatch(value) is not None


def _require_keys(value: object, keys: set[str], description: str) -> dict[str, object]:
    if not isinstance(value, dict) or set(value) != keys:
        raise PurgeError(f"{description} has missing or unknown fields")
    return value


def _json_without_duplicates(contents: bytes, description: str) -> object:
    def pairs(items: list[tuple[str, object]]) -> dict[str, object]:
        result: dict[str, object] = {}
        for key, value in items:
            if key in result:
                raise PurgeError(f"{description} has duplicate field {key}")
            result[key] = value
        return result

    try:
        return json.loads(contents, object_pairs_hook=pairs)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise PurgeError(f"invalid {description}: {error}") from error


class _Planner:
    def __init__(self, root: Path, owner: int) -> None:
        self.root = root
        self.owner = owner
        self.files: list[PlannedNode] = []
        self.links: list[PlannedNode] = []
        self.directories: list[PlannedNode] = []
        self.opaque_trees: list[OpaqueTree] = []
        self.categories: set[str] = set()

    def lstat(self, path: Path) -> os.stat_result:
        try:
            return path.lstat()
        except OSError as error:
            raise PurgeError(f"cannot inspect {path}: {error}") from error

    def directory(
        self,
        path: Path,
        *,
        owner: int | None = None,
        modes: set[int] | None = None,
    ) -> os.stat_result:
        metadata = self.lstat(path)
        expected_owner = self.owner if owner is None else owner
        if (
            not stat.S_ISDIR(metadata.st_mode)
            or stat.S_ISLNK(metadata.st_mode)
            or metadata.st_uid != expected_owner
            or metadata.st_mode & 0o6000
            or metadata.st_mode & 0o022
            or (modes is not None and _mode(metadata) not in modes)
        ):
            raise PurgeError(f"unsafe directory metadata at {path}")
        return metadata

    def regular(
        self,
        path: Path,
        *,
        owner: int | None = None,
        modes: set[int] | None = None,
        maximum: int | None = None,
        exact_size: int | None = None,
        record: bool = True,
    ) -> tuple[bytes, os.stat_result]:
        expected_owner = self.owner if owner is None else owner
        flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW
        try:
            descriptor = os.open(path, flags)
        except OSError as error:
            raise PurgeError(f"cannot open {path}: {error}") from error
        try:
            metadata = os.fstat(descriptor)
            if (
                not stat.S_ISREG(metadata.st_mode)
                or metadata.st_uid != expected_owner
                or metadata.st_nlink != 1
                or metadata.st_mode & 0o6000
                or metadata.st_mode & 0o022
                or (modes is not None and _mode(metadata) not in modes)
                or (maximum is not None and metadata.st_size > maximum)
                or (exact_size is not None and metadata.st_size != exact_size)
            ):
                raise PurgeError(f"unsafe file metadata at {path}")
            limit = maximum if maximum is not None else metadata.st_size
            contents = bytearray()
            while len(contents) <= limit:
                chunk = os.read(descriptor, min(1024 * 1024, limit + 1 - len(contents)))
                if not chunk:
                    break
                contents.extend(chunk)
            if len(contents) != metadata.st_size or len(contents) > limit:
                raise PurgeError(f"file changed or exceeds its limit at {path}")
            if record:
                self.files.append(_node(path, metadata, "file"))
            return bytes(contents), metadata
        finally:
            os.close(descriptor)

    def regular_metadata(
        self,
        path: Path,
        *,
        owner: int | None = None,
        modes: set[int] | None = None,
        maximum: int | None = None,
        exact_size: int | None = None,
    ) -> os.stat_result:
        expected_owner = self.owner if owner is None else owner
        flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW
        try:
            descriptor = os.open(path, flags)
        except OSError as error:
            raise PurgeError(f"cannot open {path}: {error}") from error
        try:
            metadata = os.fstat(descriptor)
            if (
                not stat.S_ISREG(metadata.st_mode)
                or metadata.st_uid != expected_owner
                or metadata.st_nlink != 1
                or metadata.st_mode & 0o6000
                or metadata.st_mode & 0o022
                or (modes is not None and _mode(metadata) not in modes)
                or (maximum is not None and metadata.st_size > maximum)
                or (exact_size is not None and metadata.st_size != exact_size)
            ):
                raise PurgeError(f"unsafe file metadata at {path}")
            self.files.append(_node(path, metadata, "file"))
            return metadata
        finally:
            os.close(descriptor)

    def empty_lock(self, path: Path) -> None:
        self.regular(path, modes={0o600}, exact_size=0)

    def add_directory(self, path: Path, metadata: os.stat_result) -> None:
        self.directories.append(_node(path, metadata, "directory"))

    def entries(self, path: Path) -> dict[str, Path]:
        result: dict[str, Path] = {}
        try:
            entries = list(os.scandir(path))
        except OSError as error:
            raise PurgeError(f"cannot enumerate {path}: {error}") from error
        for entry in entries:
            if not _safe_name(entry.name) or entry.name in result:
                raise PurgeError(f"unsafe entry below {path}")
            result[entry.name] = path / entry.name
        return result


def _expected_version_directories() -> set[str]:
    result: set[str] = set()
    for relative in EXPECTED_VERSION_FILES:
        parent = Path(relative).parent
        while parent != Path("."):
            result.add(parent.as_posix())
            parent = parent.parent
    return result


def _payload_release_id(version: str, architecture: str, files: list[dict[str, object]]) -> str:
    digest = hashlib.sha256()
    for value in ("ds5bridge-decky-payload-v1", version, architecture):
        digest.update(value.encode("utf-8"))
        digest.update(b"\0")
    for entry in sorted(files, key=lambda item: str(item["path"])):
        for value in (
            str(entry["path"]),
            str(entry["mode"]),
            str(entry["size"]),
            str(entry["sha256"]),
        ):
            digest.update(value.encode("ascii"))
            digest.update(b"\0")
    return digest.hexdigest()


def _validate_elf_prefix(contents: bytes, architecture: str, path: Path) -> None:
    expected_machine = {"x86_64": 62, "aarch64": 183}.get(architecture)
    if (
        expected_machine is None
        or len(contents) < 20
        or contents[:4] != b"\x7fELF"
        or contents[4] != 2
        or contents[5] != 1
        or int.from_bytes(contents[18:20], "little") != expected_machine
    ):
        raise PurgeError(f"installed payload has the wrong ELF format at {path}")


def _validate_version(planner: _Planner, directory: Path, release_id: str) -> None:
    root_metadata = planner.directory(directory, modes={0o755})
    discovered_directories: set[str] = set()
    discovered_files: set[str] = set()

    def walk(path: Path, relative: str) -> None:
        for name, child in sorted(planner.entries(path).items()):
            child_relative = f"{relative}/{name}" if relative else name
            metadata = planner.lstat(child)
            if stat.S_ISDIR(metadata.st_mode) and not stat.S_ISLNK(metadata.st_mode):
                planner.directory(child, modes={0o755})
                discovered_directories.add(child_relative)
                walk(child, child_relative)
                planner.add_directory(child, metadata)
            elif stat.S_ISREG(metadata.st_mode):
                discovered_files.add(child_relative)
            else:
                raise PurgeError(f"installed payload contains a link or special file at {child}")

    walk(directory, "")
    if discovered_directories != _expected_version_directories():
        raise PurgeError(f"installed payload has missing or extra directories at {directory}")
    if discovered_files != set(EXPECTED_VERSION_FILES) | {"manifest.json"}:
        raise PurgeError(f"installed payload has missing or extra files at {directory}")

    manifest_bytes, _ = planner.regular(
        directory / "manifest.json", modes={0o644}, maximum=MAX_MANIFEST_SIZE
    )
    manifest = _require_keys(
        _json_without_duplicates(manifest_bytes, "installed payload manifest"),
        {"schema", "product", "version", "architecture", "release_id", "files"},
        "installed payload manifest",
    )
    version = manifest["version"]
    architecture = manifest["architecture"]
    raw_files = manifest["files"]
    if (
        not _is_int(manifest["schema"])
        or manifest["schema"] != PAYLOAD_MANIFEST_SCHEMA
        or manifest["product"] != PRODUCT
        or not isinstance(version, str)
        or VERSION_RE.fullmatch(version) is None
        or not isinstance(architecture, str)
        or architecture not in {"x86_64", "aarch64"}
        or manifest["release_id"] != release_id
        or not isinstance(raw_files, list)
    ):
        raise PurgeError(f"unsupported installed payload manifest at {directory}")

    normalized: list[dict[str, object]] = []
    seen: set[str] = set()
    for value in raw_files:
        entry = _require_keys(
            value, {"path", "size", "sha256", "mode"}, "installed payload file entry"
        )
        relative = entry["path"]
        if not isinstance(relative, str) or relative not in EXPECTED_VERSION_FILES or relative in seen:
            raise PurgeError(f"unexpected installed payload path {relative!r}")
        seen.add(relative)
        expected_mode, maximum, is_elf = EXPECTED_VERSION_FILES[relative]
        if (
            not _is_int(entry["size"])
            or not 0 < entry["size"] <= maximum
            or not _hex64(entry["sha256"])
            or entry["mode"] != f"{expected_mode:04o}"
        ):
            raise PurgeError(f"unsafe installed payload manifest entry {relative}")
        contents, _ = planner.regular(
            directory / relative,
            modes={expected_mode},
            maximum=maximum,
            exact_size=entry["size"],
        )
        if hashlib.sha256(contents).hexdigest() != entry["sha256"]:
            raise PurgeError(f"installed payload digest mismatch at {directory / relative}")
        if is_elf:
            _validate_elf_prefix(contents[:64], str(architecture), directory / relative)
        elif not contents.startswith(MANAGED_MARKER):
            raise PurgeError(f"installed managed file lacks its marker at {directory / relative}")
        normalized.append(entry)
    if seen != set(EXPECTED_VERSION_FILES):
        raise PurgeError(f"installed payload manifest has a missing file at {directory}")
    if _payload_release_id(str(version), str(architecture), normalized) != release_id:
        raise PurgeError(f"installed payload release id mismatch at {directory}")
    planner.add_directory(directory, root_metadata)


def _validate_settings(value: object) -> None:
    common = {
        "version",
        "poll_mode",
        "output_route",
        "haptics",
        "microphone",
        "microphone_source",
        "speaker_hardware_gain",
        "idle_disconnect_minutes",
        "buffer_len",
        "interval_us",
        "trim",
    }
    if not isinstance(value, dict):
        raise PurgeError("settings.json has unknown fields")
    version = value.get("version", 1)
    if not _is_int(version) or version not in SETTINGS_VERSIONS:
        raise PurgeError(f"unsupported settings version {version!r}")
    versioned = (
        {"haptics_gain_percent", "trigger_feedback_reduction"}
        if version == 1
        else {
            "rumble_intensity_adjustment",
            "haptics_intensity_adjustment",
            "trigger_intensity_adjustment",
        }
    )
    if not set(value).issubset(common | versioned):
        raise PurgeError("settings.json has unknown fields")
    enum_fields = {
        "poll_mode": {"realtime", "250", "500"},
        "output_route": {"auto", "builtin", "headset", "off"},
        "microphone_source": {"auto", "builtin", "headset", "off"},
    }
    for name, choices in enum_fields.items():
        if name in value and (not isinstance(value[name], str) or value[name] not in choices):
            raise PurgeError(f"settings.json has invalid {name}")
    for name in ("haptics", "microphone"):
        if name in value and type(value[name]) is not bool:
            raise PurgeError(f"settings.json has invalid {name}")
    unsigned_limits = {
        "speaker_hardware_gain": 0xFF,
        "idle_disconnect_minutes": 0xFFFF,
        "buffer_len": 0xFF,
        "interval_us": 0xFFFFFFFF,
    }
    if version == 1:
        unsigned_limits.update(
            {"haptics_gain_percent": 0xFFFF, "trigger_feedback_reduction": 0xFF}
        )
    for name, maximum in unsigned_limits.items():
        if name in value and (not _is_int(value[name]) or not 0 <= value[name] <= maximum):
            raise PurgeError(f"settings.json has invalid {name}")
    if version == 2:
        for name in (
            "rumble_intensity_adjustment",
            "haptics_intensity_adjustment",
            "trigger_intensity_adjustment",
        ):
            if name in value and (
                not _is_int(value[name]) or not -100 <= value[name] <= 100
            ):
                raise PurgeError(f"settings.json has invalid {name}")
    if "trim" in value:
        trim = value["trim"]
        fields = {
            "speaker_left_mb",
            "speaker_right_mb",
            "haptics_left_mb",
            "haptics_right_mb",
            "microphone_mb",
        }
        if not isinstance(trim, dict) or not set(trim).issubset(fields):
            raise PurgeError("settings.json has invalid trim fields")
        if any(not _is_int(item) or not -32768 <= item <= 32767 for item in trim.values()):
            raise PurgeError("settings.json has invalid trim value")


def _validate_lifecycle(value: object) -> None:
    if not isinstance(value, dict):
        raise PurgeError("lifecycle.json has missing or unknown fields")
    schema = value.get("schema")
    if not _is_int(schema) or schema not in LIFECYCLE_SCHEMAS:
        raise PurgeError("unsupported lifecycle.json schema or policy")
    expected = (
        {"schema", "load_policy"}
        if schema == 1
        else {"schema", "load_policy", "developer_mode"}
    )
    settings = _require_keys(value, expected, "lifecycle.json")
    if (
        not isinstance(settings["load_policy"], str)
        or settings["load_policy"] not in {"startup", "controller", "manual"}
        or (
            settings["schema"] == 2
            and type(settings["developer_mode"]) is not bool
        )
    ):
        raise PurgeError("unsupported lifecycle.json schema or policy")


def _validate_integration_activation(value: object) -> None:
    activation = _require_keys(
        value,
        {
            "schema",
            "release_id",
            "boot_id",
            "bluetooth_invocation_id",
            "wireplumber_invocation_id",
        },
        "integration activation",
    )
    invocation_ids = (
        activation["bluetooth_invocation_id"],
        activation["wireplumber_invocation_id"],
    )
    if (
        not _is_int(activation["schema"])
        or activation["schema"] != INTEGRATION_ACTIVATION_SCHEMA
        or not _hex64(activation["release_id"])
        or not isinstance(activation["boot_id"], str)
        or BOOT_ID_RE.fullmatch(activation["boot_id"]) is None
        or any(
            value is not None
            and (
                not isinstance(value, str)
                or INVOCATION_ID_RE.fullmatch(value) is None
            )
            for value in invocation_ids
        )
    ):
        raise PurgeError("unsupported integration activation state")


def _validate_integration_readiness(value: object) -> None:
    readiness = _require_keys(
        value,
        {"schema", "release_id", "ready"},
        "integration readiness",
    )
    if (
        not _is_int(readiness["schema"])
        or readiness["schema"] != INTEGRATION_READINESS_SCHEMA
        or not _hex64(readiness["release_id"])
        or type(readiness["ready"]) is not bool
    ):
        raise PurgeError("unsupported integration readiness state")


def _validate_attempt(value: object, description: str) -> dict[str, object]:
    attempt = _require_keys(value, {"boot_id", "kernel_release", "manifest_sha256"}, description)
    if (
        not isinstance(attempt["boot_id"], str)
        or not attempt["boot_id"]
        or not isinstance(attempt["kernel_release"], str)
        or not attempt["kernel_release"]
        or not _hex64(attempt["manifest_sha256"])
    ):
        raise PurgeError(f"invalid {description}")
    return attempt


def _validate_kernel_state(value: object) -> dict[str, object] | None:
    state = _require_keys(
        value,
        {
            "schema",
            "accepted_index",
            "selected_candidate",
            "last_known_good",
            "pending_attempt",
            "loaded_attempt",
            "quarantine",
        },
        "kernel manager state",
    )
    if not _is_int(state["schema"]) or state["schema"] != KERNEL_STATE_SCHEMA:
        raise PurgeError(f"unsupported kernel manager state schema {state['schema']!r}")
    checkpoint = state["accepted_index"]
    if checkpoint is not None:
        checkpoint = _require_keys(checkpoint, {"generated_at", "sha256"}, "index checkpoint")
        if (
            not _is_int(checkpoint["generated_at"])
            or checkpoint["generated_at"] <= 0
            or not _hex64(checkpoint["sha256"])
        ):
            raise PurgeError("invalid index checkpoint")
    selected = state["selected_candidate"]
    if selected is not None:
        selected = _require_keys(
            selected, {"target", "manifest_sha256", "origin"}, "selected candidate"
        )
        target = _require_keys(selected["target"], {"architecture", "kernel_release"}, "target")
        if (
            not isinstance(target["architecture"], str)
            or not target["architecture"]
            or not isinstance(target["kernel_release"], str)
            or not target["kernel_release"]
            or not _hex64(selected["manifest_sha256"])
            or not isinstance(selected["origin"], str)
            or selected["origin"] not in {"signed_release", "explicit_local_build"}
        ):
            raise PurgeError("invalid selected candidate")
    attempts: dict[str, dict[str, object] | None] = {}
    for name in ("last_known_good", "pending_attempt", "loaded_attempt"):
        raw = state[name]
        attempts[name] = None if raw is None else _validate_attempt(raw, name)
    quarantine = state["quarantine"]
    if not isinstance(quarantine, dict):
        raise PurgeError("invalid kernel quarantine map")
    for digest, raw in quarantine.items():
        if HEX64_RE.fullmatch(digest) is None:
            raise PurgeError("invalid kernel quarantine key")
        entry = _require_keys(raw, {"kernel_release", "reason"}, "quarantine entry")
        if (
            not isinstance(entry["kernel_release"], str)
            or not entry["kernel_release"]
            or not isinstance(entry["reason"], str)
            or not entry["reason"]
        ):
            raise PurgeError("invalid kernel quarantine entry")
    quarantined = set(quarantine)
    if selected is not None and selected["manifest_sha256"] in quarantined:
        raise PurgeError("selected candidate is quarantined")
    for attempt in attempts.values():
        if attempt is not None and attempt["manifest_sha256"] in quarantined:
            raise PurgeError("recorded attempt is quarantined")
    loaded = attempts["loaded_attempt"]
    if loaded is not None and (
        loaded != attempts["last_known_good"] or attempts["pending_attempt"] is not None
    ):
        raise PurgeError("invalid loaded-attempt invariant")
    return loaded


def _validated_bundle(value: object) -> tuple[str, list[dict[str, object]]]:
    bundle = _require_keys(
        value,
        {
            "origin",
            "target_id",
            "architecture",
            "kernel_release",
            "bundle_name",
            "implementation_stage",
            "descriptor_contract_revision",
            "manifest_sha256",
            "modules",
        },
        "cache bundle",
    )
    if (
        not isinstance(bundle["origin"], str)
        or bundle["origin"] not in {"signed_release", "explicit_local_build"}
        or any(
            not isinstance(bundle[field], str) or not bundle[field]
            for field in ("target_id", "architecture", "kernel_release", "bundle_name")
        )
        or not _is_int(bundle["implementation_stage"])
        or bundle["implementation_stage"] < 0
        or not _is_int(bundle["descriptor_contract_revision"])
        or bundle["descriptor_contract_revision"] < 0
        or not _hex64(bundle["manifest_sha256"])
        or not isinstance(bundle["modules"], list)
    ):
        raise PurgeError("invalid cache bundle")
    modules: list[dict[str, object]] = []
    expected_module_keys = {
        "name",
        "role",
        "version",
        "abi",
        "implementation_stage",
        "vermagic",
        "upstream_commit",
        "kernel_dependencies",
        "file",
        "size",
        "compressed_sha256",
        "uncompressed_file",
        "uncompressed_size",
        "uncompressed_sha256",
    }
    names: set[str] = set()
    output_names: set[str] = set()
    for raw in bundle["modules"]:
        module = _require_keys(raw, expected_module_keys, "cache module")
        if (
            not isinstance(module["name"], str)
            or not module["name"]
            or module["name"] in names
            or not isinstance(module["role"], str)
            or not module["role"]
            or not isinstance(module["version"], str)
            or not module["version"]
            or not _is_int(module["abi"])
            or not _is_int(module["implementation_stage"])
            or not isinstance(module["vermagic"], str)
            or not module["vermagic"]
            or (module["upstream_commit"] is not None and not isinstance(module["upstream_commit"], str))
            or not isinstance(module["kernel_dependencies"], list)
            or any(not isinstance(item, str) or not item for item in module["kernel_dependencies"])
            or not isinstance(module["file"], str)
            or module["file"] not in COMPRESSED_MODULE_FILES
            or not _is_int(module["size"])
            or not 0 < module["size"] <= MAX_COMPRESSED_MODULE_SIZE
            or not _hex64(module["compressed_sha256"])
            or not isinstance(module["uncompressed_file"], str)
            or module["uncompressed_file"]
            not in {"ds5bridge_gadget.ko", "ds5bridge_vhci.ko"}
            or module["uncompressed_file"] in output_names
            or not _is_int(module["uncompressed_size"])
            or not 0 < module["uncompressed_size"] <= MAX_UNCOMPRESSED_MODULE_SIZE
            or not _hex64(module["uncompressed_sha256"])
        ):
            raise PurgeError("invalid cache module")
        names.add(str(module["name"]))
        output_names.add(str(module["uncompressed_file"]))
        modules.append(module)
    if names != {"ds5bridge_gadget", "ds5bridge_vhci"}:
        raise PurgeError("cache bundle has the wrong module set")
    return str(bundle["manifest_sha256"]), modules


def _validate_cache_entry(
    planner: _Planner, directory: Path, *, expected_digest: str | None
) -> None:
    metadata = planner.directory(directory, modes={0o700})
    entries = planner.entries(directory)
    if "receipt.json" not in entries:
        raise PurgeError(f"kernel cache entry has no receipt at {directory}")
    receipt_bytes, _ = planner.regular(
        entries["receipt.json"], modes={0o600}, maximum=MAX_JSON_SIZE
    )
    receipt = _require_keys(
        _json_without_duplicates(receipt_bytes, "kernel cache receipt"),
        {"schema", "bundle"},
        "kernel cache receipt",
    )
    if not _is_int(receipt["schema"]) or receipt["schema"] != CACHE_RECEIPT_SCHEMA:
        raise PurgeError(f"unsupported kernel cache receipt schema {receipt['schema']!r}")
    digest, modules = _validated_bundle(receipt["bundle"])
    if expected_digest is not None and digest != expected_digest:
        raise PurgeError(f"kernel cache receipt does not match {directory.name}")
    expected = {"receipt.json"} | {str(module["uncompressed_file"]) for module in modules}
    if set(entries) != expected:
        raise PurgeError(f"kernel cache entry has missing or extra files at {directory}")
    for module in modules:
        path = entries[str(module["uncompressed_file"])]
        contents, _ = planner.regular(
            path,
            modes={0o600},
            maximum=MAX_UNCOMPRESSED_MODULE_SIZE,
            exact_size=int(module["uncompressed_size"]),
        )
        if hashlib.sha256(contents).hexdigest() != module["uncompressed_sha256"]:
            raise PurgeError(f"kernel cache module digest mismatch at {path}")
    planner.add_directory(directory, metadata)


def _validate_downloads(planner: _Planner, directory: Path) -> None:
    metadata = planner.directory(directory, modes={0o700})
    for name, staging in sorted(planner.entries(directory).items()):
        if DOWNLOAD_RE.fullmatch(name) is None:
            raise PurgeError(f"unexpected kernel download entry {staging}")
        staging_metadata = planner.directory(staging, modes={0o700})
        entries = planner.entries(staging)
        if not set(entries).issubset(COMPRESSED_MODULE_FILES):
            raise PurgeError(f"kernel download staging has an unexpected file at {staging}")
        for path in entries.values():
            planner.regular(path, modes={0o600}, maximum=MAX_COMPRESSED_MODULE_SIZE)
        planner.add_directory(staging, staging_metadata)
    planner.add_directory(directory, metadata)


def _walk_root_owned_build_tree(planner: _Planner, directory: Path) -> None:
    count = 0
    total = 0

    def walk(path: Path) -> None:
        nonlocal count, total
        for _, child in sorted(planner.entries(path).items()):
            count += 1
            if count > MAX_BUILD_ENTRIES:
                raise PurgeError(f"local-build source tree has too many entries at {directory}")
            metadata = planner.lstat(child)
            if stat.S_ISDIR(metadata.st_mode) and not stat.S_ISLNK(metadata.st_mode):
                planner.directory(child, modes={0o700, 0o555})
                walk(child)
                planner.add_directory(child, metadata)
            elif stat.S_ISREG(metadata.st_mode):
                contents, file_metadata = planner.regular(
                    child,
                    modes={0o600, 0o444, 0o400},
                    maximum=MAX_BUILD_ENTRY_SIZE,
                )
                del contents
                total += file_metadata.st_size
                if total > MAX_BUILD_TREE_SIZE:
                    raise PurgeError(f"local-build source tree is too large at {directory}")
            else:
                raise PurgeError(f"local-build source tree contains a link or special file at {child}")

    walk(directory)


def _validate_build_output(planner: _Planner, directory: Path) -> None:
    metadata = planner.directory(directory, modes={0o700})
    entries = planner.entries(directory)
    if not set(entries).issubset(BUILD_OUTPUT_FILES):
        raise PurgeError(f"local-build output has an unexpected file at {directory}")
    for name, path in entries.items():
        maximum = MAX_JSON_SIZE if name in {"manifest.json", "SHA256SUMS"} else MAX_UNCOMPRESSED_MODULE_SIZE
        planner.regular(path, modes={0o600}, maximum=maximum)
    planner.add_directory(directory, metadata)


def _validate_build_workspace(planner: _Planner, directory: Path) -> None:
    metadata = planner.directory(directory, modes={0o700, 0o711})
    entries = planner.entries(directory)
    allowed = {
        "workspace.json",
        "download",
        "builder",
        "headers",
        "source",
        "output-a",
        "output-b",
        "artifact-a.tar",
        "artifact-b.tar",
        "headers.tar",
        "oci-user",
    }
    required = {"workspace.json"}
    if not required.issubset(entries) or not set(entries).issubset(allowed):
        raise PurgeError(f"local-build workspace has missing or extra entries at {directory}")
    receipt_bytes, _ = planner.regular(
        entries["workspace.json"], modes={0o600}, maximum=MAX_JSON_SIZE
    )
    receipt = _require_keys(
        _json_without_duplicates(receipt_bytes, "local-build workspace receipt"),
        {"schema", "kind", "build_uid", "build_gid"},
        "local-build workspace receipt",
    )
    if (
        not _is_int(receipt["schema"])
        or receipt["schema"] != BUILD_WORKSPACE_SCHEMA
        or receipt["kind"] != "ds5bridge_local_build"
        or not _is_int(receipt["build_uid"])
        or not 0 <= receipt["build_uid"] <= 0xFFFFFFFF
        or not _is_int(receipt["build_gid"])
        or not 0 <= receipt["build_gid"] <= 0xFFFFFFFF
    ):
        raise PurgeError(f"unsupported local-build workspace receipt at {directory}")

    if "download" in entries:
        download_metadata = planner.directory(entries["download"], modes={0o700})
        download_entries = planner.entries(entries["download"])
        if not set(download_entries).issubset({"ds5bridge-kernel-source.tar.zst"}):
            raise PurgeError(f"local-build download has an unexpected file at {directory}")
        for path in download_entries.values():
            planner.regular(path, modes={0o600}, maximum=MAX_BUILD_ARCHIVE_SIZE)
        planner.add_directory(entries["download"], download_metadata)

    if "builder" in entries:
        builder_metadata = planner.directory(entries["builder"], modes={0o700, 0o555})
        builder_entries = planner.entries(entries["builder"])
        allowed_builder = {
            "ds5bridge-steamos-builder-x86_64.oci.tar.zst": MAX_BUILDER_ARCHIVE_SIZE,
            "builder.oci.tar": MAX_BUILDER_UNCOMPRESSED_SIZE,
        }
        if not set(builder_entries).issubset(allowed_builder):
            raise PurgeError(f"local-build builder has an unexpected file at {directory}")
        for name, path in builder_entries.items():
            planner.regular(path, modes={0o600, 0o444}, maximum=allowed_builder[name])
        planner.add_directory(entries["builder"], builder_metadata)

    if "headers" in entries:
        headers_metadata = planner.directory(entries["headers"], modes={0o700, 0o555})
        headers_entries = planner.entries(entries["headers"])
        allowed_headers = {
            "ds5bridge-steamos-headers.pkg.tar.zst": MAX_HEADERS_ARCHIVE_SIZE,
            "headers.json": MAX_JSON_SIZE,
        }
        if not set(headers_entries).issubset(allowed_headers):
            raise PurgeError(f"local-build headers have an unexpected file at {directory}")
        for name, path in headers_entries.items():
            planner.regular(path, modes={0o600, 0o444}, maximum=allowed_headers[name])
        planner.add_directory(entries["headers"], headers_metadata)

    if "source" in entries:
        source_metadata = planner.directory(entries["source"], modes={0o700, 0o555})
        _walk_root_owned_build_tree(planner, entries["source"])
        planner.add_directory(entries["source"], source_metadata)
    for name in ("output-a", "output-b"):
        if name in entries:
            _validate_build_output(planner, entries[name])
    for name in ("artifact-a.tar", "artifact-b.tar"):
        if name in entries:
            planner.regular(entries[name], modes={0o600}, maximum=MAX_BUILD_ARCHIVE_SIZE)
    if "headers.tar" in entries:
        planner.regular(entries["headers.tar"], modes={0o600}, maximum=MAX_HEADERS_STREAM_SIZE)

    if "oci-user" in entries:
        uid = int(receipt["build_uid"])
        gid = int(receipt["build_gid"])
        oci_path = entries["oci-user"]
        oci_metadata = planner.lstat(oci_path)
        if oci_metadata.st_uid == uid:
            oci_metadata = planner.directory(oci_path, owner=uid, modes={0o700})
            if oci_metadata.st_gid != gid:
                raise PurgeError(
                    f"local-build OCI storage gid does not match its receipt at {directory}"
                )
            planner.opaque_trees.append(
                OpaqueTree(
                    _node(oci_path, oci_metadata, "opaque"),
                    planner.owner,
                    uid,
                    gid,
                )
            )
        elif oci_metadata.st_uid == planner.owner:
            oci_metadata = planner.directory(
                oci_path, owner=planner.owner, modes={0o700}
            )
            if planner.entries(oci_path):
                raise PurgeError(
                    f"manager-owned local-build OCI initialization is not empty at {directory}"
                )
            planner.add_directory(oci_path, oci_metadata)
        else:
            raise PurgeError(f"local-build OCI storage owner is invalid at {directory}")
    planner.add_directory(directory, metadata)


def _validate_kernel(planner: _Planner, directory: Path) -> None:
    metadata = planner.directory(directory, modes={0o700, 0o711, 0o755})
    entries = planner.entries(directory)
    if not set(entries).issubset(
        {"state", "cache", "downloads", "builds", "build-inputs"}
    ):
        raise PurgeError(f"kernel state has an unexpected entry at {directory}")

    if "state" in entries:
        state_metadata = planner.directory(entries["state"], modes={0o700})
        state_entries = planner.entries(entries["state"])
        if not set(state_entries).issubset({"state.json", ".state.json.lock"}):
            raise PurgeError(f"kernel manager state has an unexpected entry at {entries['state']}")
        if "state.json" in state_entries:
            contents, _ = planner.regular(
                state_entries["state.json"], modes={0o600}, maximum=MAX_JSON_SIZE
            )
            _validate_kernel_state(_json_without_duplicates(contents, "kernel manager state"))
            planner.categories.add("kernel_state")
        if ".state.json.lock" in state_entries:
            planner.empty_lock(state_entries[".state.json.lock"])
        planner.add_directory(entries["state"], state_metadata)

    if "cache" in entries:
        cache_metadata = planner.directory(entries["cache"], modes={0o700})
        for name, cache_entry in sorted(planner.entries(entries["cache"]).items()):
            if HEX64_RE.fullmatch(name) is not None:
                _validate_cache_entry(planner, cache_entry, expected_digest=name)
            elif INCOMING_RE.fullmatch(name) is not None:
                _validate_cache_entry(planner, cache_entry, expected_digest=None)
            else:
                raise PurgeError(f"unexpected kernel cache entry {cache_entry}")
        planner.add_directory(entries["cache"], cache_metadata)
        planner.categories.add("kernel_cache")

    if "downloads" in entries:
        _validate_downloads(planner, entries["downloads"])
        planner.categories.add("kernel_downloads")

    if "build-inputs" in entries:
        _validate_builder_cache(planner, entries["build-inputs"])
        planner.categories.add("kernel_builder_cache")

    if "builds" in entries:
        _validate_build_root(planner, entries["builds"])
        planner.categories.add("kernel_builds")

    planner.add_directory(directory, metadata)


def _validate_builder_cache(planner: _Planner, directory: Path) -> None:
    metadata = planner.directory(directory, modes={0o700})
    for digest, entry in sorted(planner.entries(directory).items()):
        if HEX64_RE.fullmatch(digest) is None:
            raise PurgeError(f"unexpected local-build builder cache entry {entry}")
        entry_metadata = planner.directory(entry, modes={0o700})
        files = planner.entries(entry)
        allowed = {
            "receipt.json",
            "ds5bridge-steamos-builder-x86_64.oci.tar.zst",
        }
        if not set(files).issubset(allowed) or (
            "ds5bridge-steamos-builder-x86_64.oci.tar.zst" in files
            and "receipt.json" not in files
        ):
            raise PurgeError(f"invalid local-build builder cache layout at {entry}")
        if "receipt.json" in files:
            receipt_bytes, _ = planner.regular(
                files["receipt.json"], modes={0o600, 0o400}, maximum=MAX_JSON_SIZE
            )
            receipt = _require_keys(
                _json_without_duplicates(receipt_bytes, "builder cache receipt"),
                {
                    "schema",
                    "kind",
                    "provider",
                    "architecture",
                    "file",
                    "size",
                    "sha256",
                    "uncompressed_size",
                    "uncompressed_sha256",
                },
                "builder cache receipt",
            )
            if (
                not _is_int(receipt["schema"])
                or receipt["schema"] != 1
                or receipt["kind"] != "ds5bridge_steamos_builder"
                or receipt["provider"] != "steamos"
                or receipt["architecture"] != "x86_64"
                or receipt["file"] != "ds5bridge-steamos-builder-x86_64.oci.tar.zst"
                or not _is_int(receipt["size"])
                or not 1 <= receipt["size"] <= MAX_BUILDER_ARCHIVE_SIZE
                or receipt["sha256"] != digest
                or not _is_int(receipt["uncompressed_size"])
                or not 1
                <= receipt["uncompressed_size"]
                <= MAX_BUILDER_UNCOMPRESSED_SIZE
                or not isinstance(receipt["uncompressed_sha256"], str)
                or HEX64_RE.fullmatch(receipt["uncompressed_sha256"]) is None
            ):
                raise PurgeError(f"invalid local-build builder receipt at {entry}")
            archive_name = "ds5bridge-steamos-builder-x86_64.oci.tar.zst"
            if archive_name in files:
                planner.regular_metadata(
                    files[archive_name],
                    modes={0o600, 0o400},
                    exact_size=int(receipt["size"]),
                )
        planner.add_directory(entry, entry_metadata)
    planner.add_directory(directory, metadata)


def _validate_build_root(planner: _Planner, directory: Path) -> None:
    metadata = planner.directory(directory, modes={0o700, 0o711})
    for name, workspace in sorted(planner.entries(directory).items()):
        if BUILD_RE.fullmatch(name) is None:
            raise PurgeError(f"unexpected local-build workspace {workspace}")
        _validate_build_workspace(planner, workspace)
    planner.add_directory(directory, metadata)


def _finish_plan(planner: _Planner, root: Path) -> PurgePlan:
    directories = tuple(
        sorted(planner.directories, key=lambda item: (-len(item.path.parts), str(item.path)))
    )
    files = tuple(
        sorted(
            planner.files,
            key=lambda item: (
                item.path.name == ".bootstrap.lock",
                -len(item.path.parts),
                str(item.path),
            ),
        )
    )
    return PurgePlan(
        root=root,
        files=files,
        links=tuple(sorted(planner.links, key=lambda item: str(item.path))),
        directories=directories,
        opaque_trees=tuple(sorted(planner.opaque_trees, key=lambda item: str(item.node.path))),
        categories=tuple(sorted(planner.categories)),
    )


def inspect_state(root: Path, owner: int = 0) -> PurgePlan | None:
    """Validate all retained state and return a complete immutable delete plan."""

    try:
        root.lstat()
    except FileNotFoundError:
        return None
    planner = _Planner(root, owner)
    root_metadata = planner.directory(root, modes={0o700, 0o755})
    entries = planner.entries(root)
    allowed = {
        ".bootstrap.lock",
        PURGE_REQUEST_FILE,
        "current",
        "versions",
        "integration-activation.json",
        "integration-readiness.json",
        "settings.json",
        "lifecycle.json",
        "kernel",
    }
    if not set(entries).issubset(allowed):
        unexpected = sorted(set(entries) - allowed)
        raise PurgeError(f"retained state has unexpected entries: {unexpected}")

    if ".bootstrap.lock" in entries:
        planner.empty_lock(entries[".bootstrap.lock"])
    if PURGE_REQUEST_FILE in entries:
        planner.empty_lock(entries[PURGE_REQUEST_FILE])

    releases: set[str] = set()
    if "versions" in entries:
        versions_metadata = planner.directory(entries["versions"], modes={0o755})
        for release_id, directory in sorted(planner.entries(entries["versions"]).items()):
            if HEX64_RE.fullmatch(release_id) is None:
                raise PurgeError(f"unexpected installed release directory {directory}")
            _validate_version(planner, directory, release_id)
            releases.add(release_id)
        planner.add_directory(entries["versions"], versions_metadata)
        planner.categories.add("versioned_userspace")

    if "current" in entries:
        metadata = planner.lstat(entries["current"])
        if not stat.S_ISLNK(metadata.st_mode) or metadata.st_uid != owner or metadata.st_nlink != 1:
            raise PurgeError(f"unsafe current release link at {entries['current']}")
        target = os.readlink(entries["current"])
        match = re.fullmatch(r"versions/([0-9a-f]{64})", target)
        if match is None or match.group(1) not in releases:
            raise PurgeError(f"current release link has an unsupported target at {entries['current']}")
        planner.links.append(_node(entries["current"], metadata, "link"))

    if "settings.json" in entries:
        contents, _ = planner.regular(
            entries["settings.json"], modes={0o600}, maximum=MAX_SETTINGS_SIZE
        )
        _validate_settings(_json_without_duplicates(contents, "settings.json"))
        planner.categories.add("settings")

    if "integration-activation.json" in entries:
        contents, _ = planner.regular(
            entries["integration-activation.json"],
            modes={0o600},
            maximum=MAX_SETTINGS_SIZE,
        )
        _validate_integration_activation(
            _json_without_duplicates(contents, "integration activation")
        )
        planner.categories.add("integration_activation")

    if "integration-readiness.json" in entries:
        contents, _ = planner.regular(
            entries["integration-readiness.json"],
            modes={0o600},
            maximum=MAX_SETTINGS_SIZE,
        )
        _validate_integration_readiness(
            _json_without_duplicates(contents, "integration readiness")
        )
        planner.categories.add("integration_readiness")

    if "lifecycle.json" in entries:
        contents, _ = planner.regular(
            entries["lifecycle.json"], modes={0o600}, maximum=MAX_SETTINGS_SIZE
        )
        _validate_lifecycle(_json_without_duplicates(contents, "lifecycle.json"))
        planner.categories.add("lifecycle_settings")

    if "kernel" in entries:
        _validate_kernel(planner, entries["kernel"])

    planner.add_directory(root, root_metadata)
    return _finish_plan(planner, root)


def inspect_build_scratch(root: Path, owner: int = 0) -> PurgePlan | None:
    """Validate the fixed external local-build scratch tree."""

    try:
        root.lstat()
    except FileNotFoundError:
        return None
    if root.name != "ds5bridge":
        raise PurgeError(f"invalid local-build scratch root at {root}")
    planner = _Planner(root, owner)
    root_metadata = planner.directory(root, modes={0o700, 0o711})
    entries = planner.entries(root)
    if not set(entries).issubset({"kernel-builds"}):
        unexpected = sorted(set(entries) - {"kernel-builds"})
        raise PurgeError(f"local-build scratch has unexpected entries: {unexpected}")
    if "kernel-builds" in entries:
        _validate_build_root(planner, entries["kernel-builds"])
        planner.categories.add("kernel_build_scratch")
    planner.add_directory(root, root_metadata)
    return _finish_plan(planner, root)


def inspect_loaded_attempt(
    root: Path, owner: int = 0
) -> dict[str, object] | None:
    """Return only a fully validated manager-owned current load record."""

    try:
        root.lstat()
    except FileNotFoundError:
        return None
    planner = _Planner(root, owner)
    planner.directory(root, modes={0o700, 0o755})
    kernel = root / "kernel"
    try:
        kernel.lstat()
    except FileNotFoundError:
        return None
    planner.directory(kernel, modes={0o700, 0o711, 0o755})
    state_directory = kernel / "state"
    try:
        state_directory.lstat()
    except FileNotFoundError:
        return None
    planner.directory(state_directory, modes={0o700})
    entries = planner.entries(state_directory)
    if not set(entries).issubset({"state.json", ".state.json.lock"}):
        raise PurgeError(
            f"kernel manager state has an unexpected entry at {state_directory}"
        )
    if ".state.json.lock" in entries:
        planner.empty_lock(entries[".state.json.lock"])
    if "state.json" not in entries:
        return None
    contents, _ = planner.regular(
        entries["state.json"], modes={0o600}, maximum=MAX_JSON_SIZE
    )
    return _validate_kernel_state(
        _json_without_duplicates(contents, "kernel manager state")
    )


def _same_node(node: PlannedNode) -> os.stat_result:
    try:
        metadata = node.path.lstat()
    except OSError as error:
        raise PurgeError(f"planned purge path changed at {node.path}: {error}") from error
    kind_matches = {
        "file": stat.S_ISREG(metadata.st_mode),
        "link": stat.S_ISLNK(metadata.st_mode),
        "directory": stat.S_ISDIR(metadata.st_mode) and not stat.S_ISLNK(metadata.st_mode),
        "opaque": stat.S_ISDIR(metadata.st_mode) and not stat.S_ISLNK(metadata.st_mode),
    }.get(node.kind, False)
    if metadata.st_dev != node.device or metadata.st_ino != node.inode or not kind_matches:
        raise PurgeError(f"planned purge path was replaced at {node.path}")
    return metadata


def _secure_executable(name: str) -> Path:
    for directory in (Path("/usr/bin"), Path("/usr/local/bin"), Path("/bin")):
        candidate = directory / name
        try:
            metadata = candidate.lstat()
        except FileNotFoundError:
            continue
        if (
            stat.S_ISREG(metadata.st_mode)
            and not stat.S_ISLNK(metadata.st_mode)
            and metadata.st_uid == 0
            and not metadata.st_mode & 0o022
            and metadata.st_mode & 0o111
        ):
            return candidate
        raise PurgeError(f"unsafe required executable {candidate}")
    raise PurgeError(f"required executable is unavailable: {name}")


def _remove_opaque_as_user(tree: OpaqueTree) -> None:
    metadata = _same_node(tree.node)
    if metadata.st_uid != tree.uid or metadata.st_gid != tree.gid or _mode(metadata) != 0o700:
        raise PurgeError(f"local-build OCI storage changed at {tree.node.path}")
    guard = _BuildTraversalGuard.open(tree.node.path.parent, tree.manager_uid)
    try:
        _prepare_opaque_runtime(tree)
    except BaseException as error:
        try:
            guard.close()
        except PurgeError as close_error:
            raise PurgeError(
                f"{error}; local-build traversal restoration failed: {close_error}"
            ) from error
        raise
    with guard:
        metadata = _same_node(tree.node)
        if (
            metadata.st_uid != tree.uid
            or metadata.st_gid != tree.gid
            or _mode(metadata) != 0o700
        ):
            raise PurgeError(f"local-build OCI storage changed at {tree.node.path}")
        setpriv = _secure_executable("setpriv")
        podman = _secure_executable("podman")
        find = _secure_executable("find")
        environment = {
            "HOME": str(tree.node.path / "home"),
            "XDG_RUNTIME_DIR": str(tree.node.path / "runtime"),
            "TMPDIR": str(tree.node.path / "tmp"),
            "PATH": "/usr/bin:/bin",
            "LC_ALL": "C",
        }
        identity = [
            str(setpriv),
            "--reuid",
            str(tree.uid),
            "--regid",
            str(tree.gid),
            "--clear-groups",
            "--",
        ]
        try:
            reset = subprocess.run(
                identity
                + [
                    str(podman),
                    "--cgroup-manager=cgroupfs",
                    "--root",
                    str(tree.node.path / "storage"),
                    "--runroot",
                    str(tree.node.path / "runroot"),
                    "--tmpdir",
                    str(tree.node.path / "tmp"),
                    "system",
                    "reset",
                    "--force",
                ],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                cwd="/",
                env=environment,
                timeout=120,
                check=False,
            )
            if reset.returncode != 0:
                detail = reset.stderr.decode("utf-8", "replace").strip()
                raise PurgeError(
                    "local-build rootless Podman reset failed "
                    f"({reset.returncode}): {detail}"
                )
            completed = subprocess.run(
                identity
                + [
                    str(find),
                    str(tree.node.path),
                    "-xdev",
                    "-mindepth",
                    "1",
                    "-delete",
                ],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                cwd="/",
                env=environment,
                timeout=120,
                check=False,
            )
        except PurgeError:
            raise
        except (OSError, subprocess.TimeoutExpired) as error:
            raise PurgeError(f"cannot remove local-build OCI storage: {error}") from error
        if completed.returncode != 0:
            detail = completed.stderr.decode("utf-8", "replace").strip()
            raise PurgeError(
                f"local-build OCI storage cleanup failed ({completed.returncode}): {detail}"
            )
        metadata = _same_node(tree.node)
        if (
            metadata.st_uid != tree.uid
            or metadata.st_gid != tree.gid
            or _mode(metadata) != 0o700
        ):
            raise PurgeError(f"local-build OCI storage changed at {tree.node.path}")
        try:
            if next(tree.node.path.iterdir(), None) is not None:
                raise PurgeError(
                    f"local-build OCI storage is not empty at {tree.node.path}"
                )
            tree.node.path.rmdir()
        except OSError as error:
            raise PurgeError(
                f"cannot remove empty local-build OCI storage {tree.node.path}: {error}"
            ) from error


def _prepare_opaque_runtime(tree: OpaqueTree) -> None:
    _same_node(tree.node)
    manager_gid = os.getegid()
    for name in ("home", "runtime", "tmp", "storage", "runroot"):
        path = tree.node.path / name
        try:
            metadata = path.lstat()
        except FileNotFoundError:
            try:
                path.mkdir(mode=0o700)
                path.chmod(0o700)
                os.chown(path, tree.uid, tree.gid)
                metadata = path.lstat()
            except OSError as error:
                raise PurgeError(
                    f"cannot prepare local-build OCI directory {path}: {error}"
                ) from error
        except OSError as error:
            raise PurgeError(
                f"cannot inspect local-build OCI directory {path}: {error}"
            ) from error
        if (
            not stat.S_ISDIR(metadata.st_mode)
            or stat.S_ISLNK(metadata.st_mode)
            or _mode(metadata) != 0o700
            or metadata.st_mode & 0o6000
        ):
            raise PurgeError(f"unsafe local-build OCI directory at {path}")
        if metadata.st_uid == tree.uid and metadata.st_gid == tree.gid:
            continue
        if (
            metadata.st_uid != tree.manager_uid
            or metadata.st_gid != manager_gid
            or next(path.iterdir(), None) is not None
        ):
            raise PurgeError(f"unsafe local-build OCI directory at {path}")
        device = metadata.st_dev
        inode = metadata.st_ino
        try:
            os.chown(path, tree.uid, tree.gid)
            metadata = path.lstat()
        except OSError as error:
            raise PurgeError(
                f"cannot finish local-build OCI directory {path}: {error}"
            ) from error
        if (
            metadata.st_dev != device
            or metadata.st_ino != inode
            or metadata.st_uid != tree.uid
            or metadata.st_gid != tree.gid
            or _mode(metadata) != 0o700
        ):
            raise PurgeError(f"local-build OCI directory changed at {path}")
    _same_node(tree.node)


def execute_plan(
    plan: PurgePlan,
    opaque_remover: Callable[[OpaqueTree], None] | None = None,
) -> tuple[str, ...]:
    """Execute a previously validated plan without any recursive root deletion."""

    remove_opaque = opaque_remover or _remove_opaque_as_user
    for tree in plan.opaque_trees:
        remove_opaque(tree)
    for node in plan.links:
        _same_node(node)
        node.path.unlink()
    for node in plan.files:
        _same_node(node)
        node.path.unlink()
    for node in plan.directories:
        _same_node(node)
        try:
            node.path.rmdir()
        except OSError as error:
            raise PurgeError(f"cannot remove validated directory {node.path}: {error}") from error
    try:
        descriptor = os.open(
            plan.root.parent,
            os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
        )
    except OSError as error:
        raise PurgeError(f"cannot open purge parent {plan.root.parent}: {error}") from error
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)
    return plan.categories


def purge_state(
    root: Path,
    owner: int = 0,
    opaque_remover: Callable[[OpaqueTree], None] | None = None,
) -> tuple[str, ...]:
    plan = inspect_state(root, owner)
    if plan is None:
        return ()
    return execute_plan(plan, opaque_remover)


def inspect_managed_state(
    state_root: Path,
    scratch_root: Path,
    owner: int = 0,
) -> tuple[PurgePlan, ...]:
    """Validate persistent state and external build scratch before mutation."""

    plans = tuple(
        plan
        for plan in (
            inspect_state(state_root, owner),
            inspect_build_scratch(scratch_root, owner),
        )
        if plan is not None
    )
    identities = {
        (node.device, node.inode)
        for plan in plans
        for node in (
            *plan.files,
            *plan.links,
            *plan.directories,
            *(tree.node for tree in plan.opaque_trees),
        )
    }
    node_count = sum(
        len(plan.files)
        + len(plan.links)
        + len(plan.directories)
        + len(plan.opaque_trees)
        for plan in plans
    )
    if len(identities) != node_count:
        raise PurgeError("managed purge plans contain aliased paths")
    return plans


def execute_plans(
    plans: Iterable[PurgePlan],
    opaque_remover: Callable[[OpaqueTree], None] | None = None,
) -> tuple[str, ...]:
    categories: set[str] = set()
    for plan in plans:
        categories.update(execute_plan(plan, opaque_remover))
    return tuple(sorted(categories))


def _format_categories(categories: Iterable[str]) -> str:
    values = tuple(categories)
    return ",".join(values) if values else "empty"


def _write_purge_request(root: Path, owner: int) -> None:
    path = root / PURGE_REQUEST_FILE
    created = False
    try:
        descriptor = os.open(
            path,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
            0o600,
        )
        created = True
    except FileExistsError:
        try:
            descriptor = os.open(path, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
        except OSError as error:
            raise PurgeError(f"cannot open purge request {path}: {error}") from error
    except OSError as error:
        raise PurgeError(f"cannot create purge request {path}: {error}") from error
    try:
        metadata = os.fstat(descriptor)
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != owner
            or metadata.st_nlink != 1
            or metadata.st_size != 0
        ):
            raise PurgeError(f"unsafe purge request at {path}")
        os.fchmod(descriptor, 0o600)
        os.fsync(descriptor)
    except Exception:
        os.close(descriptor)
        if created:
            try:
                path.unlink()
            except FileNotFoundError:
                pass
        raise
    os.close(descriptor)
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def request_purge(root: Path = Path("/var/lib/ds5bridge"), owner: int = 0) -> None:
    """Record an explicit purge request for package formats without purge."""

    parent = root.parent
    try:
        parent_metadata = parent.lstat()
    except OSError as error:
        raise PurgeError(f"cannot inspect purge-request parent {parent}: {error}") from error
    if (
        not stat.S_ISDIR(parent_metadata.st_mode)
        or stat.S_ISLNK(parent_metadata.st_mode)
        or parent_metadata.st_uid != owner
        or parent_metadata.st_mode & 0o022
    ):
        raise PurgeError(f"unsafe purge-request parent at {parent}")
    try:
        root.mkdir(mode=0o755)
    except FileExistsError:
        pass
    except OSError as error:
        raise PurgeError(f"cannot create retained-state root {root}: {error}") from error
    root_metadata = root.lstat()
    if (
        not stat.S_ISDIR(root_metadata.st_mode)
        or stat.S_ISLNK(root_metadata.st_mode)
        or root_metadata.st_uid != owner
        or _mode(root_metadata) not in {0o700, 0o755}
    ):
        raise PurgeError(f"unsafe retained-state root at {root}")

    lock = _acquire_fixed_lock(root, owner)
    if lock is None:
        raise PurgeError("retained-state root disappeared before purge request")
    try:
        inspect_state(root, owner)
        _write_purge_request(root, owner)
    finally:
        os.close(lock)


def _path_present(path: Path) -> bool:
    try:
        path.lstat()
        return True
    except FileNotFoundError:
        return False


def _daemon_accepting(path: Path) -> bool:
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return False
    if not stat.S_ISSOCK(metadata.st_mode):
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


def _require_fixed_runtime_idle() -> None:
    if _daemon_accepting(FIXED_RUNTIME_SOCKET):
        raise PurgeError("the DS5Bridge daemon is still accepting connections")
    runtime = tuple(path for path in FIXED_RUNTIME_PATHS if _path_present(path))
    if runtime:
        raise PurgeError(
            "project runtime is not empty: " + ", ".join(str(path) for path in runtime)
        )


def _require_fixed_purge_idle() -> None:
    integration = tuple(path for path in FIXED_INTEGRATION_PATHS if _path_present(path))
    if integration:
        raise PurgeError(
            "fixed system integration is still installed: "
            + ", ".join(str(path) for path in integration)
        )
    _require_fixed_runtime_idle()


def _acquire_fixed_lock(root: Path, owner: int) -> int | None:
    try:
        metadata = root.lstat()
    except FileNotFoundError:
        return None
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or stat.S_ISLNK(metadata.st_mode)
        or metadata.st_uid != owner
        or _mode(metadata) not in {0o700, 0o755}
    ):
        raise PurgeError(f"unsafe retained-state root at {root}")
    path = root / ".bootstrap.lock"
    try:
        descriptor = os.open(
            path,
            os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW,
            0o600,
        )
    except OSError as error:
        raise PurgeError(f"cannot open fixed purge lock {path}: {error}") from error
    try:
        lock_metadata = os.fstat(descriptor)
        if (
            not stat.S_ISREG(lock_metadata.st_mode)
            or lock_metadata.st_uid != owner
            or lock_metadata.st_nlink != 1
            or _mode(lock_metadata) != 0o600
            or lock_metadata.st_size != 0
        ):
            raise PurgeError(f"unsafe fixed purge lock at {path}")
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise PurgeError("another DS5Bridge bootstrap or purge operation is running") from error
        return descriptor
    except Exception:
        os.close(descriptor)
        raise


def main(arguments: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate or purge fixed DS5Bridge state")
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--check", action="store_true")
    action.add_argument("--purge", action="store_true")
    action.add_argument("--request", action="store_true")
    options = parser.parse_args(arguments)
    root = Path("/var/lib/ds5bridge")
    lock: int | None = None
    try:
        if options.request:
            if os.geteuid() != 0:
                raise PurgeError("recording a package purge request requires root")
            _require_fixed_runtime_idle()
            request_purge(root, 0)
            print(
                "recorded DS5Bridge purge request; remove the package after unloading "
                "the project kernel bundle"
            )
            return 0
        if options.purge:
            _require_fixed_purge_idle()
            lock = _acquire_fixed_lock(root, 0)
        plans = inspect_managed_state(root, FIXED_BUILD_SCRATCH_PARENT, 0)
        if not plans:
            print("DS5Bridge retained state is absent")
            return 0
        if options.purge:
            categories = execute_plans(plans)
            print(f"purged DS5Bridge retained state: {_format_categories(categories)}")
        else:
            categories = tuple(
                sorted({category for plan in plans for category in plan.categories})
            )
            print(f"validated DS5Bridge retained state: {_format_categories(categories)}")
        return 0
    except PurgeError as error:
        print(f"refusing DS5Bridge purge: {error}", file=os.sys.stderr)
        return 1
    finally:
        if lock is not None:
            os.close(lock)


if __name__ == "__main__":
    raise SystemExit(main())
