#!/usr/bin/python3
"""Require a vMAJOR.MINOR.PATCH tag to match every shipped version."""

from __future__ import annotations

import json
import re
import sys
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
TAG = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")


class ReleaseVersionError(RuntimeError):
    """A source version cannot be published under the requested tag."""


def _toml_version(path: Path) -> str:
    try:
        value = tomllib.loads(path.read_text())["package"]["version"]
    except (OSError, KeyError, TypeError, tomllib.TOMLDecodeError) as error:
        raise ReleaseVersionError(
            f"cannot read package version from {path}: {error}"
        ) from error
    if not isinstance(value, str):
        raise ReleaseVersionError(f"package version in {path} is not a string")
    return value


def _json_version(path: Path, *, key: str = "version") -> str:
    try:
        value = json.loads(path.read_text())[key]
    except (OSError, KeyError, TypeError, json.JSONDecodeError) as error:
        raise ReleaseVersionError(f"cannot read {key} from {path}: {error}") from error
    if not isinstance(value, str):
        raise ReleaseVersionError(f"{key} in {path} is not a string")
    return value


def source_versions() -> dict[Path, str]:
    cargo_manifests = sorted((ROOT / "crates").glob("*/Cargo.toml"))
    cargo_manifests.append(ROOT / "ui/desktop/src-tauri/Cargo.toml")
    package_manifests = sorted((ROOT / "ui").glob("*/package.json"))
    versions = {path: _toml_version(path) for path in cargo_manifests}
    versions.update({path: _json_version(path) for path in package_manifests})
    tauri = ROOT / "ui/desktop/src-tauri/tauri.conf.json"
    versions[tauri] = _json_version(tauri)
    return versions


def verify(tag: str) -> str:
    if TAG.fullmatch(tag) is None:
        raise ReleaseVersionError(
            f"release tag {tag!r} must use canonical vMAJOR.MINOR.PATCH form"
        )
    expected = tag.removeprefix("v")
    mismatches = [
        f"{path.relative_to(ROOT)}={version}"
        for path, version in source_versions().items()
        if version != expected
    ]
    if mismatches:
        raise ReleaseVersionError(
            f"release tag {tag} disagrees with source versions: "
            + ", ".join(mismatches)
        )
    return expected


def main(arguments: list[str]) -> int:
    if len(arguments) != 1:
        print("usage: verify-release-tag.py vMAJOR.MINOR.PATCH", file=sys.stderr)
        return 2
    try:
        version = verify(arguments[0])
    except ReleaseVersionError as error:
        print(f"release version verification failed: {error}", file=sys.stderr)
        return 1
    print(version)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
