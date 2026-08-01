from __future__ import annotations

import fcntl
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock


DECKY_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DECKY_ROOT / "py_modules"))

from ds5bridge_backend import purge  # noqa: E402


def write_file(path: Path, contents: bytes, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(contents)
    path.chmod(mode)


def write_json(path: Path, value: object, mode: int = 0o600) -> None:
    write_file(path, (json.dumps(value, sort_keys=True) + "\n").encode(), mode)


def private_directory(path: Path, mode: int = 0o700) -> None:
    path.mkdir(parents=True, exist_ok=True)
    path.chmod(mode)


def manager_state() -> dict[str, object]:
    return {
        "schema": 5,
        "accepted_index": None,
        "selected_candidate": None,
        "last_known_good": None,
        "pending_attempt": None,
        "loaded_attempt": None,
        "quarantine": {},
    }


def cache_receipt(digest: str, gadget: bytes, vhci: bytes) -> dict[str, object]:
    def module(name: str, role: str, contents: bytes) -> dict[str, object]:
        return {
            "name": name,
            "role": role,
            "version": "0.1.0",
            "abi": 1,
            "implementation_stage": 8,
            "vermagic": "test-kernel SMP",
            "upstream_commit": None,
            "kernel_dependencies": [],
            "file": f"{name}.ko.zst",
            "size": 1,
            "compressed_sha256": "1" * 64,
            "uncompressed_file": f"{name}.ko",
            "uncompressed_size": len(contents),
            "uncompressed_sha256": hashlib.sha256(contents).hexdigest(),
        }

    return {
        "schema": 1,
        "bundle": {
            "origin": "signed_release",
            "target_id": "fixture",
            "architecture": "x86_64",
            "kernel_release": "test-kernel",
            "bundle_name": "ds5bridge-native-usb",
            "implementation_stage": 8,
            "descriptor_contract_revision": 2,
            "manifest_sha256": digest,
            "modules": [
                module("ds5bridge_gadget", "native-uac1-function", gadget),
                module("ds5bridge_vhci", "virtual-controller", vhci),
            ],
        },
    }


class PurgeTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name) / "ds5bridge"
        self.root.mkdir(mode=0o755)
        self.owner = os.geteuid()

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def test_current_developer_lifecycle_settings_are_supported_by_uninstall_purge(self) -> None:
        purge._validate_lifecycle(
            {"schema": 2, "load_policy": "startup", "developer_mode": True}
        )
        with self.assertRaisesRegex(purge.PurgeError, "schema or policy"):
            purge._validate_lifecycle(
                {"schema": 2, "load_policy": "startup", "developer_mode": "yes"}
            )

    def test_complete_supported_tree_is_planned_before_explicit_deletion(self) -> None:
        write_file(self.root / ".bootstrap.lock", b"")
        write_json(self.root / "settings.json", {"version": 1, "poll_mode": "realtime"})
        write_json(self.root / "lifecycle.json", {"schema": 1, "load_policy": "manual"})

        state = self.root / "kernel/state"
        private_directory(state)
        write_json(state / "state.json", manager_state())
        write_file(state / ".state.json.lock", b"")

        cache = self.root / "kernel/cache"
        private_directory(cache)
        digest = "a" * 64
        cache_entry = cache / digest
        private_directory(cache_entry)
        gadget = b"gadget-module"
        vhci = b"vhci-module"
        write_file(cache_entry / "ds5bridge_gadget.ko", gadget)
        write_file(cache_entry / "ds5bridge_vhci.ko", vhci)
        write_json(cache_entry / "receipt.json", cache_receipt(digest, gadget, vhci))

        private_directory(self.root / "kernel/downloads")
        downloads = self.root / "kernel/downloads/.download-1-2"
        private_directory(downloads)
        write_file(downloads / "ds5bridge_vhci.ko.zst", b"download")

        builder_digest = "b" * 64
        builder_cache_root = self.root / "kernel/build-inputs"
        private_directory(builder_cache_root)
        builder_cache = builder_cache_root / builder_digest
        private_directory(builder_cache)
        builder_archive = b"cached-builder"
        write_file(
            builder_cache / "ds5bridge-steamos-builder-x86_64.oci.tar.zst",
            builder_archive,
        )
        write_json(
            builder_cache / "receipt.json",
            {
                "schema": 1,
                "kind": "ds5bridge_steamos_builder",
                "provider": "steamos",
                "architecture": "x86_64",
                "file": "ds5bridge-steamos-builder-x86_64.oci.tar.zst",
                "size": len(builder_archive),
                "sha256": builder_digest,
                "uncompressed_size": 32,
                "uncompressed_sha256": "c" * 64,
            },
        )

        builds = self.root / "kernel/builds"
        private_directory(builds, 0o711)
        (self.root / "kernel").chmod(0o711)
        workspace = builds / ".build-3-4"
        private_directory(workspace, 0o711)
        write_json(
            workspace / "workspace.json",
            {
                "schema": 1,
                "kind": "ds5bridge_local_build",
                "build_uid": self.owner,
                "build_gid": os.getegid(),
            },
        )
        for name in ("download", "builder", "headers", "source", "output-a", "output-b"):
            private_directory(workspace / name)
        write_file(
            workspace / "download/ds5bridge-kernel-source.tar.zst", b"source"
        )
        private_directory(workspace / "source/ds5bridge-kernel")
        private_directory(workspace / "source/ds5bridge-kernel/kernel")
        write_file(
            workspace / "source/ds5bridge-kernel/kernel/bundle.json", b"{}\n"
        )
        write_file(workspace / "output-a/SHA256SUMS", b"fixture\n")
        write_file(workspace / "artifact-a.tar", b"tar")
        write_file(
            workspace / "builder/ds5bridge-steamos-builder-x86_64.oci.tar.zst",
            b"builder",
        )
        write_file(workspace / "builder/builder.oci.tar", b"oci")
        write_file(
            workspace / "headers/ds5bridge-steamos-headers.pkg.tar.zst",
            b"headers",
        )
        write_json(workspace / "headers/headers.json", {"schema": 1})
        write_file(workspace / "headers.tar", b"headers-stream")
        oci = workspace / "oci-user"
        private_directory(oci)
        private_directory(oci / "storage")
        write_file(oci / "storage/private", b"opaque")

        plan = purge.inspect_state(self.root, self.owner)

        self.assertIsNotNone(plan)
        assert plan is not None
        self.assertTrue(self.root.is_dir())
        self.assertEqual(
            set(plan.categories),
            {
                "settings",
                "lifecycle_settings",
                "kernel_state",
                "kernel_cache",
                "kernel_downloads",
                "kernel_builder_cache",
                "kernel_builds",
            },
        )
        self.assertEqual(len(plan.opaque_trees), 1)

        def remove_opaque(tree: purge.OpaqueTree) -> None:
            self.assertEqual(tree.manager_uid, self.owner)
            self.assertEqual(tree.uid, self.owner)
            self.assertEqual(tree.gid, os.getegid())
            (tree.node.path / "storage/private").unlink()
            (tree.node.path / "storage").rmdir()
            tree.node.path.rmdir()

        removed = purge.execute_plan(plan, remove_opaque)
        self.assertEqual(set(removed), set(plan.categories))
        self.assertFalse(self.root.exists())

    def test_external_build_scratch_is_validated_and_removed_with_retained_state(self) -> None:
        scratch = Path(self.temporary.name) / "scratch/ds5bridge"
        builds = scratch / "kernel-builds"
        workspace = builds / ".build-9-2"
        private_directory(scratch)
        private_directory(builds)
        private_directory(workspace)
        write_json(
            workspace / "workspace.json",
            {
                "schema": 1,
                "kind": "ds5bridge_local_build",
                "build_uid": self.owner,
                "build_gid": os.getegid(),
            },
        )

        plans = purge.inspect_managed_state(self.root, scratch, self.owner)

        self.assertEqual(len(plans), 2)
        self.assertIn(
            "kernel_build_scratch",
            {category for plan in plans for category in plan.categories},
        )
        removed = purge.execute_plans(plans)
        self.assertIn("kernel_build_scratch", removed)
        self.assertFalse(self.root.exists())
        self.assertFalse(scratch.exists())

    def test_unknown_external_scratch_blocks_all_plans_before_mutation(self) -> None:
        write_json(self.root / "settings.json", {"version": 1})
        scratch = Path(self.temporary.name) / "scratch/ds5bridge"
        private_directory(scratch)
        write_file(scratch / "foreign", b"not managed")

        with self.assertRaisesRegex(purge.PurgeError, "unexpected entries"):
            purge.inspect_managed_state(self.root, scratch, self.owner)

        self.assertTrue((self.root / "settings.json").exists())
        self.assertTrue((scratch / "foreign").exists())

    def test_external_build_workspace_uses_the_pinned_traversal_guard(self) -> None:
        scratch = Path(self.temporary.name) / "scratch/ds5bridge"
        workspace = scratch / "kernel-builds/.build-4-8"
        private_directory(scratch)
        private_directory(workspace.parent)
        private_directory(workspace)

        guard = purge._BuildTraversalGuard.open(workspace, self.owner)
        try:
            guard.expose()
            self.assertEqual(scratch.stat().st_mode & 0o7777, 0o711)
            self.assertEqual(workspace.parent.stat().st_mode & 0o7777, 0o711)
            self.assertEqual(workspace.stat().st_mode & 0o7777, 0o711)
        finally:
            guard.close()

        self.assertEqual(scratch.stat().st_mode & 0o7777, 0o700)
        self.assertEqual(workspace.parent.stat().st_mode & 0o7777, 0o700)
        self.assertEqual(workspace.stat().st_mode & 0o7777, 0o700)

    def test_signed_feedback_settings_schema_is_supported(self) -> None:
        write_json(
            self.root / "settings.json",
            {
                "version": 2,
                "rumble_intensity_adjustment": 45,
                "haptics_intensity_adjustment": -15,
                "trigger_intensity_adjustment": -40,
            },
        )

        plan = purge.inspect_state(self.root, self.owner)

        self.assertIsNotNone(plan)
        assert plan is not None
        self.assertEqual(plan.categories, ("settings",))

    def test_unknown_schema_extra_link_hardlink_and_mode_all_fail_closed(self) -> None:
        mutations = ("schema", "extra", "symlink", "hardlink", "mode")
        for mutation in mutations:
            with self.subTest(mutation=mutation):
                self.temporary.cleanup()
                self.temporary = tempfile.TemporaryDirectory()
                self.root = Path(self.temporary.name) / "ds5bridge"
                self.root.mkdir(mode=0o755)
                settings = self.root / "settings.json"
                write_json(settings, {"version": 1})
                if mutation == "schema":
                    write_json(settings, {"version": 3})
                elif mutation == "extra":
                    write_file(self.root / "foreign", b"no")
                elif mutation == "symlink":
                    settings.unlink()
                    settings.symlink_to("elsewhere")
                elif mutation == "hardlink":
                    os.link(settings, Path(self.temporary.name) / "outside")
                elif mutation == "mode":
                    settings.chmod(0o660)

                with self.assertRaises(purge.PurgeError):
                    purge.inspect_state(self.root, self.owner)
                self.assertTrue(self.root.exists())

    def test_replaced_node_is_refused_after_validation(self) -> None:
        settings = self.root / "settings.json"
        write_json(settings, {"version": 1})
        plan = purge.inspect_state(self.root, self.owner)
        assert plan is not None
        replacement = self.root / ".replacement"
        write_json(replacement, {"version": 1})
        os.replace(replacement, settings)

        with self.assertRaisesRegex(purge.PurgeError, "replaced"):
            purge.execute_plan(plan)
        self.assertTrue(settings.is_file())
        self.assertTrue(self.root.is_dir())

    def test_package_purge_request_is_private_idempotent_and_part_of_the_plan(self) -> None:
        purge.request_purge(self.root, self.owner)
        purge.request_purge(self.root, self.owner)
        marker = self.root / purge.PURGE_REQUEST_FILE

        self.assertEqual(marker.read_bytes(), b"")
        self.assertEqual(marker.stat().st_mode & 0o777, 0o600)
        plan = purge.inspect_state(self.root, self.owner)
        assert plan is not None
        purge.execute_plan(plan)
        self.assertFalse(self.root.exists())

    def test_package_purge_request_respects_the_shared_bootstrap_lock(self) -> None:
        lock_path = self.root / ".bootstrap.lock"
        write_file(lock_path, b"")
        descriptor = os.open(lock_path, os.O_RDWR)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(purge.PurgeError, "another DS5Bridge"):
                purge.request_purge(self.root, self.owner)
            self.assertFalse((self.root / purge.PURGE_REQUEST_FILE).exists())
        finally:
            os.close(descriptor)

    def test_package_purge_request_rejects_unknown_state_before_marking(self) -> None:
        write_file(self.root / "unknown", b"content")

        with self.assertRaisesRegex(purge.PurgeError, "unexpected entries"):
            purge.request_purge(self.root, self.owner)

        self.assertFalse((self.root / purge.PURGE_REQUEST_FILE).exists())

    def test_opaque_storage_requires_a_matching_workspace_receipt(self) -> None:
        private_directory(self.root / "kernel/builds")
        workspace = self.root / "kernel/builds/.build-1-1"
        private_directory(workspace)
        for name in ("download", "source", "output-a", "output-b", "oci-user"):
            private_directory(workspace / name)

        with self.assertRaisesRegex(purge.PurgeError, "workspace"):
            purge.inspect_state(self.root, self.owner)

    def test_receipted_workspace_is_recoverable_before_optional_children_exist(self) -> None:
        builds = self.root / "kernel/builds"
        private_directory(builds)
        workspace = builds / ".build-1-3"
        private_directory(workspace)
        write_json(
            workspace / "workspace.json",
            {
                "schema": 1,
                "kind": "ds5bridge_local_build",
                "build_uid": self.owner,
                "build_gid": os.getegid(),
            },
        )

        plan = purge.inspect_state(self.root, self.owner)
        self.assertIsNotNone(plan)
        assert plan is not None
        self.assertIn("kernel_builds", plan.categories)
        purge.execute_plan(plan)
        self.assertFalse(self.root.exists())

    def test_empty_manager_owned_oci_initialization_is_recoverable_but_content_is_not(self) -> None:
        builds = self.root / "kernel/builds"
        private_directory(builds)
        workspace = builds / ".build-1-2"
        private_directory(workspace)
        write_json(
            workspace / "workspace.json",
            {
                "schema": 1,
                "kind": "ds5bridge_local_build",
                "build_uid": self.owner + 1,
                "build_gid": os.getegid(),
            },
        )
        for name in ("download", "source", "output-a", "output-b", "oci-user"):
            private_directory(workspace / name)

        plan = purge.inspect_state(self.root, self.owner)
        self.assertIsNotNone(plan)
        assert plan is not None
        self.assertEqual(plan.opaque_trees, ())

        write_file(workspace / "oci-user/unexpected", b"content")
        with self.assertRaisesRegex(purge.PurgeError, "not empty"):
            purge.inspect_state(self.root, self.owner)

    def traversal_fixture(self) -> tuple[Path, Path, Path]:
        kernel = self.root / "kernel"
        builds = kernel / "builds"
        workspace = builds / ".build-8-13"
        private_directory(workspace)
        for path in (kernel, builds, workspace):
            path.chmod(0o700)
        return kernel, builds, workspace

    def test_build_traversal_guard_exposes_and_restores_every_private_parent(self) -> None:
        kernel, builds, workspace = self.traversal_fixture()
        guard = purge._BuildTraversalGuard.open(workspace, self.owner)

        with guard:
            for path in (kernel, builds, workspace):
                self.assertEqual(path.stat().st_mode & 0o7777, 0o711)

        for path in (kernel, builds, workspace):
            self.assertEqual(path.stat().st_mode & 0o7777, 0o700)

    def test_build_traversal_guard_restores_on_error_and_normalizes_crash_modes(self) -> None:
        kernel, builds, workspace = self.traversal_fixture()
        for path in (kernel, builds, workspace):
            path.chmod(0o711)
        guard = purge._BuildTraversalGuard.open(workspace, self.owner)
        for path in (kernel, builds, workspace):
            self.assertEqual(path.stat().st_mode & 0o7777, 0o700)

        with self.assertRaisesRegex(purge.PurgeError, "fixture failure"):
            with guard:
                raise purge.PurgeError("fixture failure")

        for path in (kernel, builds, workspace):
            self.assertEqual(path.stat().st_mode & 0o7777, 0o700)

    def test_build_traversal_guard_rejects_unsafe_metadata_and_replacement(self) -> None:
        _kernel, builds, workspace = self.traversal_fixture()
        builds.chmod(0o770)
        with self.assertRaisesRegex(purge.PurgeError, "unsafe"):
            purge._BuildTraversalGuard.open(workspace, self.owner)
        builds.chmod(0o700)
        with self.assertRaisesRegex(purge.PurgeError, "unsafe"):
            purge._BuildTraversalGuard.open(workspace, self.owner + 1)

        linked = builds / ".build-8-14"
        linked.symlink_to(workspace, target_is_directory=True)
        with self.assertRaises(purge.PurgeError):
            purge._BuildTraversalGuard.open(linked, self.owner)

        displaced = builds / ".build-8-15"
        guard = purge._BuildTraversalGuard.open(workspace, self.owner)
        guard.expose()
        workspace.rename(displaced)
        private_directory(workspace)
        with self.assertRaisesRegex(purge.PurgeError, "replaced"):
            guard.close()
        self.assertEqual(displaced.stat().st_mode & 0o7777, 0o700)

    def test_user_cleanup_empties_opaque_storage_before_root_removes_the_top(self) -> None:
        kernel, builds, workspace = self.traversal_fixture()
        oci = workspace / "oci-user"
        private_directory(oci)
        private_directory(oci / "storage")
        write_file(oci / "storage/private", b"opaque")
        private_directory(oci / "home")
        write_file(oci / "home/residue", b"ordinary")
        metadata = oci.lstat()
        tree = purge.OpaqueTree(
            purge._node(oci, metadata, "opaque"),
            self.owner,
            self.owner,
            os.getegid(),
        )

        calls = 0

        def fake_run(arguments: list[str], **kwargs) -> subprocess.CompletedProcess[bytes]:
            nonlocal calls
            calls += 1
            self.assertEqual(kwargs["env"]["HOME"], str(oci / "home"))
            self.assertEqual(kwargs["env"]["XDG_RUNTIME_DIR"], str(oci / "runtime"))
            self.assertEqual(kwargs["env"]["TMPDIR"], str(oci / "tmp"))
            prefix = [
                "/usr/bin/setpriv",
                "--reuid",
                str(self.owner),
                "--regid",
                str(os.getegid()),
                "--clear-groups",
                "--",
            ]
            if calls == 1:
                for name in ("home", "runtime", "tmp", "storage", "runroot"):
                    self.assertTrue((oci / name).is_dir())
                    self.assertEqual((oci / name).stat().st_mode & 0o7777, 0o700)
                self.assertEqual(
                    arguments,
                    prefix
                    + [
                        "/usr/bin/podman",
                        "--cgroup-manager=cgroupfs",
                        "--root",
                        str(oci / "storage"),
                        "--runroot",
                        str(oci / "runroot"),
                        "--tmpdir",
                        str(oci / "tmp"),
                        "system",
                        "reset",
                        "--force",
                    ],
                )
                (oci / "storage/private").unlink()
                (oci / "storage").rmdir()
            else:
                self.assertEqual(
                    arguments,
                    prefix
                    + [
                        "/usr/bin/find",
                        str(oci),
                        "-xdev",
                        "-mindepth",
                        "1",
                        "-delete",
                    ],
                )
                (oci / "home/residue").unlink()
                for name in ("home", "runtime", "tmp", "runroot"):
                    (oci / name).rmdir()
            return subprocess.CompletedProcess(arguments, 0, b"", b"")

        with (
            mock.patch.object(
                purge,
                "_secure_executable",
                side_effect=lambda name: Path("/usr/bin") / name,
            ),
            mock.patch.object(purge.subprocess, "run", side_effect=fake_run),
        ):
            purge._remove_opaque_as_user(tree)

        self.assertEqual(calls, 2)
        self.assertFalse(oci.exists())
        for path in (kernel, builds, workspace):
            self.assertEqual(path.stat().st_mode & 0o7777, 0o700)

    def test_user_cleanup_stops_before_find_when_podman_reset_fails(self) -> None:
        _kernel, _builds, workspace = self.traversal_fixture()
        oci = workspace / "oci-user"
        private_directory(oci)
        metadata = oci.lstat()
        tree = purge.OpaqueTree(
            purge._node(oci, metadata, "opaque"),
            self.owner,
            self.owner,
            os.getegid(),
        )

        with (
            mock.patch.object(
                purge,
                "_secure_executable",
                side_effect=lambda name: Path("/usr/bin") / name,
            ),
            mock.patch.object(
                purge.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(
                    [
                        "/usr/bin/setpriv",
                        "--reuid",
                    ],
                    125,
                    b"",
                    b"reset failed",
                ),
            ) as run,
        ):
            with self.assertRaisesRegex(purge.PurgeError, "Podman reset failed"):
                purge._remove_opaque_as_user(tree)

        self.assertEqual(run.call_count, 1)
        self.assertTrue(oci.exists())


if __name__ == "__main__":
    unittest.main()
