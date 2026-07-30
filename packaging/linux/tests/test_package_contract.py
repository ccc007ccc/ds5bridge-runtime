from __future__ import annotations

import importlib.util
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

LINUX_ROOT = Path(__file__).resolve().parents[1]
REPOSITORY = LINUX_ROOT.parents[1]


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


build_packages = load_module(
    "ds5bridge_build_packages", LINUX_ROOT / "build-packages.py"
)
verify_packages = load_module(
    "ds5bridge_verify_packages", LINUX_ROOT / "verify-packages.py"
)


def elf(contents: bytes) -> bytes:
    header = bytearray(64)
    header[:4] = b"\x7fELF"
    header[4] = 2
    header[5] = 1
    header[18:20] = (62).to_bytes(2, "little")
    return bytes(header) + b"GLIBC_2.39\0" + contents


def fixture_payload(purge_source: bytes) -> dict[str, tuple[bytes, int]]:
    result = {
        f"/{name}": (f"fixture:{name}\n".encode(), mode)
        for name, mode in verify_packages.EXPECTED_FILES.items()
    }
    result["/usr/bin/ds5bridge"] = (elf(b"desktop"), 0o755)
    result["/usr/bin/ds5bridged"] = (elf(b"daemon"), 0o755)
    result["/usr/bin/ds5bridge-purge"] = (purge_source, 0o755)
    result["/usr/lib/ds5bridge/libds5_uhid_hook.so"] = (elf(b"hook"), 0o644)
    result["/usr/lib/systemd/system/ds5bridge.service"] = (
        b"ExecStart=/usr/bin/ds5bridged --quiet\n",
        0o644,
    )
    result["/usr/lib/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf"] = (
        b"Environment=LD_PRELOAD=/usr/lib/ds5bridge/libds5_uhid_hook.so\n",
        0o644,
    )
    return result


class PackageContractTests(unittest.TestCase):
    def test_provider_fixture_is_explicit_for_all_three_package_families(self) -> None:
        providers = build_packages._read_providers(REPOSITORY)
        self.assertEqual(providers["architecture"], "x86_64")
        self.assertEqual(providers["glibc_minimum"], "2.39")
        self.assertEqual(
            {name: value["artifact"] for name, value in providers["providers"].items()},
            {"debian": "deb", "fedora": "rpm", "arch": "pkg.tar.zst"},
        )

    def test_all_script_formats_share_the_exact_purge_source_and_safe_service_verbs(
        self,
    ) -> None:
        purge_source = (
            REPOSITORY / "ui/decky/py_modules/ds5bridge_backend/purge.py"
        ).read_bytes()
        digest = build_packages.hashlib.sha256(purge_source).hexdigest()
        providers = build_packages._read_providers(REPOSITORY)["providers"]
        deb = build_packages._deb_scripts(purge_source)
        arch = build_packages._arch_install_script(purge_source).encode()
        rpm = build_packages._rpm_spec(
            providers["fedora"], "0.1.0", purge_source
        ).encode()

        verify_packages._verify_scripts(
            {name: contents for name, (contents, _mode) in deb.items()}, digest
        )
        verify_packages._verify_scripts({"arch": arch}, digest)
        verify_packages._verify_scripts({"rpm": rpm}, digest)
        self.assertIn(b'[ -z "${2:-}" ]', deb["postinst"][0])
        self.assertIn(b'if [ "$1" -eq 1 ]; then', rpm)
        self.assertIn(b"|| return 1", arch)
        self.assertIn(b"|| exit 1", rpm)
        self.assertNotIn(
            "systemctl enable ds5bridge.service", build_packages._daemon_reload_script()
        )
        for name, script in {**deb, "arch": (arch, 0o644)}.items():
            completed = subprocess.run(
                ["/bin/sh", "-n"],
                input=script[0],
                capture_output=True,
                check=False,
            )
            self.assertEqual(
                completed.returncode,
                0,
                f"{name}: {completed.stderr.decode('utf-8', 'replace')}",
            )

    def test_declared_glibc_baseline_rejects_newer_binaries(self) -> None:
        with self.assertRaisesRegex(build_packages.PackageError, "GLIBC_2.40"):
            build_packages._validate_elf(Path("future"), elf(b"GLIBC_2.40\0"))

    def test_package_builds_are_deterministic_and_have_identical_payloads(self) -> None:
        purge_source = (
            REPOSITORY / "ui/decky/py_modules/ds5bridge_backend/purge.py"
        ).read_bytes()
        payload = fixture_payload(purge_source)
        providers = build_packages._read_providers(REPOSITORY)["providers"]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            first_deb = root / "first.deb"
            second_deb = root / "second.deb"
            first_arch = root / "first.pkg.tar.zst"
            second_arch = root / "second.pkg.tar.zst"
            first_rpm = root / "first.rpm"
            second_rpm = root / "second.rpm"
            for destination in (first_deb, second_deb):
                build_packages._build_deb(
                    destination,
                    payload,
                    providers["debian"],
                    "0.1.0",
                    1,
                    purge_source,
                )
            for destination in (first_arch, second_arch):
                build_packages._build_arch(
                    destination,
                    payload,
                    providers["arch"],
                    "0.1.0",
                    1,
                    purge_source,
                )

            self.assertEqual(first_deb.read_bytes(), second_deb.read_bytes())
            self.assertEqual(first_arch.read_bytes(), second_arch.read_bytes())
            rpm_payload = None
            if shutil.which("rpmbuild") is not None:
                for destination in (first_rpm, second_rpm):
                    build_packages._build_rpm(
                        destination,
                        payload,
                        providers["fedora"],
                        "0.1.0",
                        1,
                        purge_source,
                    )
                self.assertEqual(first_rpm.read_bytes(), second_rpm.read_bytes())
                if (
                    shutil.which("rpm") is not None
                    and shutil.which("bsdtar") is not None
                ):
                    rpm_payload = verify_packages._verify_rpm(
                        first_rpm, providers["fedora"], purge_source
                    )
            deb_payload = verify_packages._verify_deb(
                first_deb, providers["debian"], purge_source
            )
            arch_payload = verify_packages._verify_arch(
                first_arch, providers["arch"], purge_source
            )
            self.assertEqual(deb_payload.digests, arch_payload.digests)
            if rpm_payload is not None:
                self.assertEqual(deb_payload.digests, rpm_payload.digests)
            self.assertEqual(
                (deb_payload.version, deb_payload.release),
                (arch_payload.version, arch_payload.release),
            )


if __name__ == "__main__":
    unittest.main()
