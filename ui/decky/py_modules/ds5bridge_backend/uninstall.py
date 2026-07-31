"""Deferred cleanup used only by Decky Loader's uninstall hook.

Decky Loader invokes the same backend hook while replacing an installed plugin.
The hook therefore publishes a fixed, root-owned cleanup job and returns.  A
fresh plugin instance cancels that job from ``_main``; if the plugin directory
does not return before the grace period, the independent job asks the verified
daemon to remove its kernel state, removes fixed system integration, and finally
purges only schema-validated DS5Bridge state.

Neither the panel nor the cleanup process accepts a caller-selected command,
URL, module name, or deletion path.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import re
import secrets
import socket
import stat
import subprocess
import syslog
import time
import zipfile
from collections.abc import Callable
from contextlib import contextmanager
from pathlib import Path
from typing import Protocol


CONTROL_SOCKET = Path("/run/ds5bridge/control.sock")
DEFAULT_RUNTIME_ROOT = Path("/run/ds5bridge-decky-uninstall")
DEFAULT_GRACE_SECONDS = 15.0
MAX_CONTROL_LINE = 64 * 1024
MAX_MARKER_SIZE = 4 * 1024
MAX_SOURCE_SIZE = 512 * 1024
CONTROL_TIMEOUT_SECONDS = 300.0
CLEANUP_IDLE_TIMEOUT_SECONDS = 2 * 60 * 60.0
CLEANUP_IDLE_POLL_SECONDS = 5.0
SUPPORTED_PROTOCOLS = {13, 14, 15, 16, 17}
FIXED_METHODS = {"status", "system.remove", "system.unload"}
TOKEN_RE = re.compile(r"[0-9a-f]{64}")
JOB_RE = re.compile(r"job-([0-9a-f]{64})[.]pyz")
MARKER_SCHEMA = 1


class UninstallError(RuntimeError):
    """The managed installation could not be proven safe to remove."""


class UninstallCancelled(UninstallError):
    """A replacement plugin instance cancelled deferred cleanup."""


class DaemonRejected(UninstallError):
    """The daemon rejected one fixed cleanup operation."""

    def __init__(self, method: str, code: object, detail: object) -> None:
        self.method = method
        self.code = code
        self.detail = detail
        super().__init__(f"daemon rejected {method} ({code}): {detail}")


class Bootstrap(Protocol):
    owner: int
    layout: object

    def cleanup_status(self) -> dict[str, object]: ...

    def start_daemon_for_uninstall(self) -> dict[str, object]: ...

    def remove_for_uninstall(self) -> dict[str, object]: ...

    def purge_for_uninstall(self) -> dict[str, object]: ...


ControlRequest = Callable[[str], dict[str, object]]
ContinueCheck = Callable[[], bool]


def control_request(method: str) -> dict[str, object]:
    """Send one fixed no-argument request on a fresh cleanup connection."""

    if method not in FIXED_METHODS:
        raise UninstallError(f"unsupported uninstall control method {method!r}")
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        client.settimeout(CONTROL_TIMEOUT_SECONDS)
        try:
            client.connect(str(CONTROL_SOCKET))
        except OSError as error:
            raise UninstallError(f"cannot reach the DS5Bridge daemon: {error}") from error
        request = (
            json.dumps(
                {"id": 1, "method": method, "params": {}},
                separators=(",", ":"),
            ).encode("utf-8")
            + b"\n"
        )
        client.sendall(request)
        deadline = time.monotonic() + CONTROL_TIMEOUT_SECONDS
        buffer = bytearray()
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise UninstallError(f"daemon request {method} timed out")
            client.settimeout(remaining)
            try:
                chunk = client.recv(4096)
            except (OSError, TimeoutError) as error:
                raise UninstallError(f"daemon request {method} timed out") from error
            if not chunk:
                raise UninstallError(f"daemon closed the {method} request")
            buffer.extend(chunk)
            if len(buffer) > MAX_CONTROL_LINE:
                raise UninstallError("daemon returned an oversized control message")
            while b"\n" in buffer:
                raw, _, remainder = buffer.partition(b"\n")
                buffer = bytearray(remainder)
                try:
                    message = json.loads(raw)
                except (UnicodeDecodeError, json.JSONDecodeError) as error:
                    raise UninstallError(f"daemon returned invalid JSON: {error}") from error
                if not isinstance(message, dict) or message.get("id") != 1:
                    continue
                version = message.get("version")
                if type(version) is not int or version not in SUPPORTED_PROTOCOLS:
                    raise UninstallError(f"unsupported daemon protocol {version!r}")
                error = message.get("error")
                if error is not None:
                    if not isinstance(error, dict):
                        raise UninstallError(
                            f"daemon rejected {method} without an error object"
                        )
                    code = error.get("code", "unknown")
                    detail = error.get("message", "no detail")
                    raise DaemonRejected(method, code, detail)
                result = message.get("result")
                if not isinstance(result, dict):
                    raise UninstallError(f"daemon returned no status for {method}")
                result["_protocol_version"] = version
                return result
    finally:
        client.close()


def _runtime_empty(status: dict[str, object]) -> bool:
    system = status.get("system")
    if not isinstance(system, dict):
        raise UninstallError("daemon status has no system lifecycle")
    bundle = system.get("bundle")
    if not isinstance(bundle, dict):
        raise UninstallError("daemon status has no kernel bundle")
    return (
        bundle.get("state") == "missing"
        and bundle.get("udc_present") is False
        and bundle.get("uac_state_present") is False
        and bundle.get("uac_device_present") is False
    )


def _runtime_owned(status: dict[str, object]) -> bool:
    system = status.get("system")
    bundle = system.get("bundle") if isinstance(system, dict) else None
    ownership = bundle.get("ownership") if isinstance(bundle, dict) else None
    return (
        isinstance(ownership, dict)
        and ownership.get("current_boot_recorded") is True
    )


def _job_running(status: dict[str, object]) -> bool:
    system = status.get("system")
    job = system.get("job") if isinstance(system, dict) else None
    return isinstance(job, dict) and job.get("state") == "running"


def _wait_for_background_remove(
    receipt: dict[str, object],
    request: ControlRequest,
    continue_if: ContinueCheck,
    deadline: float,
) -> None:
    protocol = receipt.pop("_protocol_version", None)
    job_id = receipt.get("job_id")
    if (
        protocol not in {16, 17}
        or receipt.get("accepted") is not True
        or type(job_id) is not int
        or job_id <= 0
    ):
        raise UninstallError("daemon returned an invalid module-removal receipt")

    while True:
        _require_continuation(continue_if)
        status = request("status")
        if status.pop("_protocol_version", None) != protocol:
            raise UninstallError("daemon protocol changed while removing modules")
        system = status.get("system")
        job = system.get("job") if isinstance(system, dict) else None
        if not isinstance(job, dict) or job.get("id") != job_id:
            raise UninstallError("daemon lost the accepted module-removal job")
        state = job.get("state")
        if state == "succeeded":
            if system.get("module_phase") != "absent":
                raise UninstallError(
                    "daemon completed module removal without reaching the absent state"
                )
            return
        if state == "failed":
            reason = job.get("reason", "unknown")
            detail = job.get("detail", "no detail")
            raise UninstallError(f"daemon module removal failed ({reason}): {detail}")
        if state != "running":
            raise UninstallError(f"daemon returned invalid module-removal state {state!r}")
        if time.monotonic() >= deadline:
            raise UninstallError("timed out waiting for daemon module removal")
        time.sleep(CLEANUP_IDLE_POLL_SECONDS)


def _require_continuation(check: ContinueCheck) -> None:
    if not check():
        raise UninstallCancelled("a replacement Decky plugin cancelled cleanup")


def cleanup_installation(
    bootstrap: Bootstrap,
    request: ControlRequest = control_request,
    continue_if: ContinueCheck = lambda: True,
) -> tuple[str, ...]:
    """Remove modules, fixed integration and retained state in that order."""

    completed: list[str] = []
    _require_continuation(continue_if)
    status = bootstrap.cleanup_status()
    installed = status.get("installed") is True
    daemon_running = status.get("daemon_running") is True
    runtime_residue = status.get("runtime_residue")
    if not isinstance(runtime_residue, list):
        raise UninstallError("bootstrap status has invalid runtime residue")

    if not daemon_running and runtime_residue:
        if not installed:
            raise UninstallError(
                "managed runtime remains but the verified daemon installation is unavailable"
            )
        _require_continuation(continue_if)
        bootstrap.start_daemon_for_uninstall()
        daemon_running = True
        completed.append("daemon_started_for_cleanup")

    if daemon_running:
        deadline = time.monotonic() + CLEANUP_IDLE_TIMEOUT_SECONDS
        while True:
            _require_continuation(continue_if)
            daemon_status = request("status")
            protocol = daemon_status.pop("_protocol_version", None)
            if _job_running(daemon_status):
                if time.monotonic() >= deadline:
                    raise UninstallError(
                        "timed out waiting for the active kernel operation before cleanup"
                    )
                time.sleep(CLEANUP_IDLE_POLL_SECONDS)
                continue
            try:
                if protocol in {16, 17}:
                    _require_continuation(continue_if)
                    receipt = request("system.remove")
                    _wait_for_background_remove(
                        receipt, request, continue_if, deadline
                    )
                    completed.append("kernel_state_removed")
                elif protocol in {14, 15}:
                    _require_continuation(continue_if)
                    request("system.remove")
                    completed.append("kernel_state_removed")
                elif protocol == 13 and _runtime_owned(daemon_status):
                    _require_continuation(continue_if)
                    request("system.unload")
                    completed.append("kernel_modules_stopped")
                elif protocol == 13 and not _runtime_empty(daemon_status):
                    raise UninstallError(
                        "legacy daemon reports kernel runtime that it does not own"
                    )
                elif protocol not in SUPPORTED_PROTOCOLS:
                    raise UninstallError(f"unsupported daemon protocol {protocol!r}")
            except DaemonRejected as error:
                if error.code != "lifecycle_busy" or time.monotonic() >= deadline:
                    raise
                _require_continuation(continue_if)
                time.sleep(CLEANUP_IDLE_POLL_SECONDS)
                continue
            break

    _require_continuation(continue_if)
    status = bootstrap.cleanup_status()
    if status.get("installed") is True:
        bootstrap.remove_for_uninstall()
        completed.append("system_integration_removed")

    _require_continuation(continue_if)
    status = bootstrap.cleanup_status()
    if status.get("retained_state") is True:
        bootstrap.purge_for_uninstall()
        completed.append("retained_state_purged")

    return tuple(completed)


def _mode(metadata: os.stat_result) -> int:
    return stat.S_IMODE(metadata.st_mode)


def _fsync_directory(path: Path) -> None:
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def _prepare_runtime_root(root: Path, owner: int) -> None:
    try:
        root.mkdir(mode=0o700)
    except FileExistsError:
        pass
    except OSError as error:
        raise UninstallError(f"cannot create deferred-uninstall runtime: {error}") from error
    try:
        metadata = root.lstat()
    except OSError as error:
        raise UninstallError(f"cannot inspect deferred-uninstall runtime: {error}") from error
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or stat.S_ISLNK(metadata.st_mode)
        or metadata.st_uid != owner
        or _mode(metadata) != 0o700
    ):
        raise UninstallError(f"unsafe deferred-uninstall runtime at {root}")


@contextmanager
def _runtime_lock(root: Path, owner: int):
    _prepare_runtime_root(root, owner)
    path = root / ".lock"
    try:
        descriptor = os.open(
            path,
            os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW,
            0o600,
        )
    except OSError as error:
        raise UninstallError(f"cannot open deferred-uninstall lock: {error}") from error
    try:
        metadata = os.fstat(descriptor)
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != owner
            or metadata.st_nlink != 1
            or _mode(metadata) != 0o600
            or metadata.st_size != 0
        ):
            raise UninstallError(f"unsafe deferred-uninstall lock at {path}")
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        yield
    finally:
        os.close(descriptor)


def _marker_path(root: Path) -> Path:
    return root / "pending.json"


def _job_path(root: Path, token: str) -> Path:
    if TOKEN_RE.fullmatch(token) is None:
        raise UninstallError("invalid deferred-uninstall token")
    return root / f"job-{token}.pyz"


def _read_marker(root: Path, owner: int) -> dict[str, object] | None:
    path = _marker_path(root)
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except FileNotFoundError:
        return None
    except OSError as error:
        raise UninstallError(f"cannot open deferred-uninstall marker: {error}") from error
    try:
        metadata = os.fstat(descriptor)
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != owner
            or metadata.st_nlink != 1
            or _mode(metadata) != 0o600
            or metadata.st_size > MAX_MARKER_SIZE
        ):
            raise UninstallError(f"unsafe deferred-uninstall marker at {path}")
        contents = bytearray()
        while len(contents) <= metadata.st_size:
            chunk = os.read(descriptor, metadata.st_size - len(contents))
            if not chunk:
                break
            contents.extend(chunk)
    finally:
        os.close(descriptor)
    try:
        marker = json.loads(bytes(contents))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise UninstallError(f"invalid deferred-uninstall marker: {error}") from error
    if not isinstance(marker, dict) or marker.get("schema") != MARKER_SCHEMA:
        raise UninstallError("unsupported deferred-uninstall marker")
    token = marker.get("token")
    state = marker.get("state")
    job = marker.get("job")
    expected_keys = {"schema", "token", "state", "job"}
    if state == "failed":
        expected_keys.add("error")
    if (
        set(marker) != expected_keys
        or not isinstance(token, str)
        or TOKEN_RE.fullmatch(token) is None
        or state not in {"pending", "running", "failed"}
        or job != f"job-{token}.pyz"
    ):
        raise UninstallError("invalid deferred-uninstall marker fields")
    error = marker.get("error")
    if state == "failed" and (not isinstance(error, str) or len(error) > 1024):
        raise UninstallError("invalid deferred-uninstall failure detail")
    return marker


def _write_marker(root: Path, owner: int, marker: dict[str, object]) -> None:
    contents = (json.dumps(marker, sort_keys=True, separators=(",", ":")) + "\n").encode()
    if len(contents) > MAX_MARKER_SIZE:
        raise UninstallError("deferred-uninstall marker is too large")
    temporary = root / f".pending-{secrets.token_hex(16)}"
    descriptor = -1
    try:
        descriptor = os.open(
            temporary,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
            0o600,
        )
        offset = 0
        while offset < len(contents):
            written = os.write(descriptor, contents[offset:])
            if written <= 0:
                raise UninstallError("cannot write deferred-uninstall marker")
            offset += written
        os.fsync(descriptor)
        metadata = os.fstat(descriptor)
        if metadata.st_uid != owner or metadata.st_nlink != 1 or _mode(metadata) != 0o600:
            raise UninstallError(f"unsafe temporary uninstall marker at {temporary}")
        os.close(descriptor)
        descriptor = -1
        os.replace(temporary, _marker_path(root))
        _fsync_directory(root)
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def _clear_marker(root: Path, owner: int, token: str) -> bool:
    with _runtime_lock(root, owner):
        marker = _read_marker(root, owner)
        if marker is None or marker.get("token") != token:
            return False
        _marker_path(root).unlink()
        _fsync_directory(root)
        return True


def cancel_pending_cleanup(
    runtime_root: Path = DEFAULT_RUNTIME_ROOT, owner: int = 0
) -> dict[str, object] | None:
    """Cancel the old version's job when a replacement plugin starts."""

    try:
        runtime_root.lstat()
    except FileNotFoundError:
        return None
    with _runtime_lock(runtime_root, owner):
        marker = _read_marker(runtime_root, owner)
        if marker is None:
            return None
        _marker_path(runtime_root).unlink()
        _fsync_directory(runtime_root)
        return marker


def _read_source(path: Path, owner: int) -> bytes:
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError as error:
        raise UninstallError(f"cannot open cleanup source {path}: {error}") from error
    try:
        metadata = os.fstat(descriptor)
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != owner
            or metadata.st_nlink != 1
            or metadata.st_mode & 0o022
            or not 0 < metadata.st_size <= MAX_SOURCE_SIZE
        ):
            raise UninstallError(f"unsafe cleanup source at {path}")
        contents = bytearray()
        while len(contents) < metadata.st_size:
            chunk = os.read(descriptor, metadata.st_size - len(contents))
            if not chunk:
                break
            contents.extend(chunk)
        current = os.fstat(descriptor)
        identity = lambda value: (
            value.st_dev,
            value.st_ino,
            value.st_mode,
            value.st_uid,
            value.st_gid,
            value.st_nlink,
            value.st_size,
            value.st_mtime_ns,
            value.st_ctime_ns,
        )
        if len(contents) != metadata.st_size or identity(current) != identity(metadata):
            raise UninstallError(f"cleanup source changed while reading {path}")
        return bytes(contents)
    finally:
        os.close(descriptor)


def _write_job_archive(root: Path, owner: int, token: str) -> Path:
    backend = Path(__file__).absolute().parent
    members = {
        "ds5bridge_backend/__init__.py": _read_source(backend / "__init__.py", owner),
        "ds5bridge_backend/bootstrap.py": _read_source(backend / "bootstrap.py", owner),
        "ds5bridge_backend/purge.py": _read_source(backend / "purge.py", owner),
        "ds5bridge_backend/uninstall.py": _read_source(backend / "uninstall.py", owner),
        "__main__.py": (
            b"from ds5bridge_backend.uninstall import scheduled_main\n"
            b"raise SystemExit(scheduled_main())\n"
        ),
    }
    destination = _job_path(root, token)
    temporary = root / f".job-{token}-{secrets.token_hex(8)}"
    descriptor = -1
    try:
        descriptor = os.open(
            temporary,
            os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
            0o600,
        )
        with os.fdopen(descriptor, "w+b", closefd=False) as output:
            with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED) as archive:
                for name, contents in members.items():
                    entry = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
                    entry.compress_type = zipfile.ZIP_DEFLATED
                    entry.external_attr = 0o100600 << 16
                    archive.writestr(entry, contents)
            output.flush()
            os.fsync(output.fileno())
        metadata = os.fstat(descriptor)
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != owner
            or metadata.st_nlink != 1
            or _mode(metadata) != 0o600
        ):
            raise UninstallError(f"unsafe cleanup job at {temporary}")
        os.close(descriptor)
        descriptor = -1
        os.replace(temporary, destination)
        _fsync_directory(root)
        return destination
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def _python_executable(owner: int) -> Path:
    for candidate in (Path("/usr/bin/python3"), Path("/bin/python3")):
        try:
            resolved = candidate.resolve(strict=True)
            metadata = resolved.stat()
        except FileNotFoundError:
            continue
        if (
            stat.S_ISREG(metadata.st_mode)
            and metadata.st_uid == owner
            and not metadata.st_mode & 0o022
            and metadata.st_mode & 0o111
        ):
            return resolved
        raise UninstallError(f"unsafe Python interpreter at {resolved}")
    raise UninstallError("no trusted Python interpreter is available")


def schedule_cleanup(
    bootstrap: Bootstrap,
    plugin_root: Path | None = None,
    runtime_root: Path = DEFAULT_RUNTIME_ROOT,
    grace_seconds: float = DEFAULT_GRACE_SECONDS,
) -> str:
    """Publish and launch one fixed cleanup job, returning its opaque token."""

    if os.geteuid() != bootstrap.owner:
        raise UninstallError("deferred Decky cleanup requires the installation owner")
    if not 0 <= grace_seconds <= 300:
        raise UninstallError("invalid deferred-uninstall grace period")
    package_root = plugin_root or Path(getattr(bootstrap.layout, "package_root"))
    if not package_root.is_absolute():
        raise UninstallError("the Decky plugin root must be absolute")
    token = secrets.token_hex(32)
    with _runtime_lock(runtime_root, bootstrap.owner):
        job = _write_job_archive(runtime_root, bootstrap.owner, token)
        marker = {
            "schema": MARKER_SCHEMA,
            "token": token,
            "state": "pending",
            "job": job.name,
        }
        _write_marker(runtime_root, bootstrap.owner, marker)
    interpreter = _python_executable(bootstrap.owner)
    try:
        subprocess.Popen(
            [
                str(interpreter),
                str(job),
                "--token",
                token,
                "--plugin-root",
                str(package_root),
                "--runtime-root",
                str(runtime_root),
                "--grace-seconds",
                str(grace_seconds),
                "--owner",
                str(bootstrap.owner),
            ],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            cwd="/",
            env={"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C"},
            close_fds=True,
            start_new_session=True,
        )
    except OSError as error:
        _clear_marker(runtime_root, bootstrap.owner, token)
        try:
            job.unlink()
        except FileNotFoundError:
            pass
        raise UninstallError(f"cannot launch deferred cleanup: {error}") from error
    return token


def _plugin_present(plugin_root: Path) -> bool:
    try:
        plugin_root.lstat()
        return True
    except FileNotFoundError:
        return False


def _claim_cleanup(
    runtime_root: Path, owner: int, token: str, plugin_root: Path
) -> bool:
    with _runtime_lock(runtime_root, owner):
        marker = _read_marker(runtime_root, owner)
        if marker is None or marker.get("token") != token:
            return False
        if _plugin_present(plugin_root):
            _marker_path(runtime_root).unlink()
            _fsync_directory(runtime_root)
            return False
        marker["state"] = "running"
        marker.pop("error", None)
        _write_marker(runtime_root, owner, marker)
        return True


def _cleanup_still_authorized(
    runtime_root: Path, owner: int, token: str, plugin_root: Path
) -> bool:
    if _plugin_present(plugin_root):
        return False
    with _runtime_lock(runtime_root, owner):
        marker = _read_marker(runtime_root, owner)
        return (
            marker is not None
            and marker.get("token") == token
            and marker.get("state") == "running"
        )


def _record_failure(runtime_root: Path, owner: int, token: str, error: Exception) -> None:
    with _runtime_lock(runtime_root, owner):
        marker = _read_marker(runtime_root, owner)
        if marker is None or marker.get("token") != token:
            return
        marker["state"] = "failed"
        marker["error"] = str(error)[:1024]
        _write_marker(runtime_root, owner, marker)


def _remove_job(path: Path, owner: int, token: str) -> None:
    if path.name != f"job-{token}.pyz" or JOB_RE.fullmatch(path.name) is None:
        return
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return
    if (
        not stat.S_ISREG(metadata.st_mode)
        or stat.S_ISLNK(metadata.st_mode)
        or metadata.st_uid != owner
        or metadata.st_nlink != 1
        or _mode(metadata) != 0o600
    ):
        return
    path.unlink()
    _fsync_directory(path.parent)


def run_deferred_cleanup(
    token: str,
    bootstrap: Bootstrap,
    plugin_root: Path,
    runtime_root: Path,
    grace_seconds: float,
) -> tuple[str, ...] | None:
    """Wait, distinguish update from uninstall, then run fixed cleanup."""

    time.sleep(grace_seconds)
    if not _claim_cleanup(runtime_root, bootstrap.owner, token, plugin_root):
        return None
    continuation = lambda: _cleanup_still_authorized(
        runtime_root, bootstrap.owner, token, plugin_root
    )
    try:
        completed = cleanup_installation(bootstrap, continue_if=continuation)
    except UninstallCancelled:
        _clear_marker(runtime_root, bootstrap.owner, token)
        return None
    except Exception as error:
        _record_failure(runtime_root, bootstrap.owner, token, error)
        raise
    _clear_marker(runtime_root, bootstrap.owner, token)
    return completed


def _journal(priority: int, message: str) -> None:
    try:
        syslog.openlog("ds5bridge-decky-uninstall")
        syslog.syslog(priority, message)
    except OSError:
        pass


def scheduled_main(arguments: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--token", required=True)
    parser.add_argument("--plugin-root", required=True)
    parser.add_argument("--runtime-root", required=True)
    parser.add_argument("--grace-seconds", required=True, type=float)
    parser.add_argument("--owner", required=True, type=int)
    options = parser.parse_args(arguments)
    token = options.token
    plugin_root = Path(options.plugin_root)
    runtime_root = Path(options.runtime_root)
    job = _job_path(runtime_root, token)
    try:
        if os.geteuid() != options.owner:
            raise UninstallError("deferred cleanup is running as the wrong owner")
        if not plugin_root.is_absolute() or not runtime_root.is_absolute():
            raise UninstallError("deferred cleanup paths must be absolute")
        if not 0 <= options.grace_seconds <= 300:
            raise UninstallError("invalid deferred-uninstall grace period")
        from .bootstrap import Bootstrap as InstalledBootstrap
        from .bootstrap import Layout

        completed = run_deferred_cleanup(
            token,
            InstalledBootstrap(Layout(plugin_root), expected_owner=options.owner),
            plugin_root,
            runtime_root,
            options.grace_seconds,
        )
        if completed is not None:
            _journal(syslog.LOG_INFO, "completed cleanup: " + ", ".join(completed))
        return 0
    except Exception as error:
        _journal(syslog.LOG_ERR, f"cleanup failed: {error}")
        return 1
    finally:
        try:
            _remove_job(job, options.owner, token)
        except OSError:
            pass
