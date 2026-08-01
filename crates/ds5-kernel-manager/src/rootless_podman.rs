//! Fixed global options for isolated rootless Podman jobs.
//!
//! The daemon is a root system service and deliberately launches Podman as the
//! authorized desktop user with an empty environment and private storage. That
//! worker has no user systemd/DBus session, so Podman's default `systemd`
//! cgroup manager cannot be used. Podman's automatic fallback is too late for
//! Buildah's OCI runtime invocation; pass `cgroupfs` explicitly before every
//! subcommand instead.

use std::path::Path;
use std::process::Command;

pub(crate) const CGROUP_MANAGER_ARGUMENT: &str = "--cgroup-manager=cgroupfs";

pub(crate) fn configure_isolated(command: &mut Command, oci_root: &Path) {
    command
        .arg(CGROUP_MANAGER_ARGUMENT)
        .arg("--root")
        .arg(oci_root.join("storage"))
        .arg("--runroot")
        .arg(oci_root.join("runroot"))
        .arg("--tmpdir")
        .arg(oci_root.join("tmp"));
}
