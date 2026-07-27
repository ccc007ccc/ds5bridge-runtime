#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file="$repo_dir/kernel/targets/targets.json"
target_id=
output_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$repo_dir/artifacts/kernel"}

while (($#)); do
    case $1 in
        --target)
            target_id=${2:-}
            shift 2
            ;;
        --output-root)
            output_root=${2:-}
            shift 2
            ;;
        *)
            printf 'unknown argument: %s\n' "$1" >&2
            exit 2
            ;;
    esac
done

[[ -n $target_id ]] || {
    printf -- '--target is required\n' >&2
    exit 2
}
"$script_dir/validate-targets.sh" "$targets_file"

target=$(jq --arg id "$target_id" -cS '.targets[] | select(.id == $id)' "$targets_file")
[[ -n $target ]] || {
    printf 'unknown kernel target: %s\n' "$target_id" >&2
    exit 2
}

artifact_dir="$output_root/$target_id"
module="$artifact_dir/ds5bridge_vhci.ko"
compressed="$artifact_dir/ds5bridge_vhci.ko.zst"
manifest="$artifact_dir/manifest.json"
checksums="$artifact_dir/SHA256SUMS"

for path in "$module" "$compressed" "$manifest" "$checksums"; do
    [[ -f $path ]] || {
        printf 'missing build artifact: %s\n' "$path" >&2
        exit 1
    }
done

(
    cd "$artifact_dir"
    sha256sum --check --strict SHA256SUMS
)
zstd --test --quiet "$compressed"

kernel_release=$(jq -r '.kernel.release' <<< "$target")
kernel_package=$(jq -r '.kernel.package' <<< "$target")
kernel_version=$(jq -r '.kernel.version' <<< "$target")
headers_package=$(jq -r '.kernel.headers_package' <<< "$target")
headers_version=$(jq -r '.kernel.headers_version' <<< "$target")
target_sha256=$(printf '%s' "$target" | sha256sum | awk '{print $1}')
headers_sha256=$(jq -r '.kernel.headers_sha256' <<< "$target")
builder_base_image=$(jq -r '.builder.base_image' <<< "$target")
builder_context_sha256=$(
    cd "$repo_dir/tools/kernel-builder"
    sha256sum Containerfile build-module.sh pacman.conf | sha256sum | awk '{print $1}'
)
manifest_release=$(jq -r '.target.kernel_release' "$manifest")
manifest_target=$(jq -r '.target.id' "$manifest")
manifest_sha=$(jq -r '.module.sha256' "$manifest")
manifest_uncompressed_sha=$(jq -r '.module.uncompressed_sha256' "$manifest")
actual_sha=$(sha256sum "$compressed" | awk '{print $1}')
actual_uncompressed_sha=$(sha256sum "$module" | awk '{print $1}')
decompressed_sha=$(zstd --decompress --stdout "$compressed" | sha256sum | awk '{print $1}')
vermagic=$(modinfo -F vermagic "$module")
module_name=$(modinfo -F name "$module")
module_version=$(modinfo -F version "$module")
module_license=$(modinfo -F license "$module")
module_abi=$(modinfo -F ds5bridge_abi "$module")
module_stage=$(modinfo -F ds5bridge_stage "$module")
module_failpoints=$(modinfo -F ds5bridge_init_failpoints "$module")
module_upstream_commit=$(modinfo -F ds5bridge_upstream_commit "$module")

[[ $manifest_target == "$target_id" ]] || {
    printf 'manifest target mismatch: %s\n' "$manifest_target" >&2
    exit 1
}
[[ $manifest_release == "$kernel_release" ]] || {
    printf 'manifest kernel mismatch: %s\n' "$manifest_release" >&2
    exit 1
}
[[ $(jq -r '.target.kernel.package' "$manifest") == "$kernel_package" ]] || {
    printf 'manifest kernel package mismatch\n' >&2
    exit 1
}
[[ $(jq -r '.target.kernel.version' "$manifest") == "$kernel_version" ]] || {
    printf 'manifest kernel package version mismatch\n' >&2
    exit 1
}
[[ $(jq -r '.target.headers.package' "$manifest") == "$headers_package" ]] || {
    printf 'manifest headers package mismatch\n' >&2
    exit 1
}
[[ $(jq -r '.target.headers.version' "$manifest") == "$headers_version" ]] || {
    printf 'manifest headers package version mismatch\n' >&2
    exit 1
}
[[ $(jq -r '.target.lock_sha256' "$manifest") == "$target_sha256" ]] || {
    printf 'manifest target lock hash mismatch\n' >&2
    exit 1
}
[[ $(jq -r '.target.headers.sha256' "$manifest") == "$headers_sha256" ]] || {
    printf 'manifest headers hash mismatch\n' >&2
    exit 1
}
[[ $(jq -r '.builder.base_image' "$manifest") == "$builder_base_image" ]] || {
    printf 'manifest builder base image mismatch\n' >&2
    exit 1
}
[[ $(jq -r '.builder.context_sha256' "$manifest") == "$builder_context_sha256" ]] || {
    printf 'manifest builder source hash mismatch\n' >&2
    exit 1
}
for tool in gcc binutils make pahole python; do
    [[ $(jq -r ".toolchain.$tool" "$manifest") == $(jq -r ".toolchain.$tool" <<< "$target") ]] || {
        printf 'manifest toolchain mismatch: %s\n' "$tool" >&2
        exit 1
    }
done
[[ $manifest_sha == "$actual_sha" ]] || {
    printf 'manifest module hash mismatch\n' >&2
    exit 1
}
[[ $manifest_uncompressed_sha == "$actual_uncompressed_sha" ]] || {
    printf 'manifest uncompressed module hash mismatch\n' >&2
    exit 1
}
[[ $decompressed_sha == "$actual_uncompressed_sha" ]] || {
    printf 'compressed module does not expand to the verified module\n' >&2
    exit 1
}
case "$vermagic" in
    "$kernel_release "*) ;;
    *)
        printf 'module vermagic mismatch: %s\n' "$vermagic" >&2
        exit 1
        ;;
esac

[[ $module_name == ds5bridge_vhci ]]
[[ $module_license == GPL ]]
[[ $module_abi == 1 ]]
[[ $module_stage =~ ^[0-9]+$ ]]
[[ $module_failpoints =~ ^[0-9]+$ ]]
[[ $module_upstream_commit =~ ^[0-9a-f]{40}$ ]]
[[ $(jq -r '.module.name' "$manifest") == "$module_name" ]]
[[ $(jq -r '.module.version' "$manifest") == "$module_version" ]]
[[ $(jq -r '.module.abi' "$manifest") == "$module_abi" ]]
[[ $(jq -r '.module.implementation_stage' "$manifest") == "$module_stage" ]]
[[ $(jq -r '.module.init_failpoints' "$manifest") == "$module_failpoints" ]]
[[ $(jq -r '.module.upstream_commit' "$manifest") == "$module_upstream_commit" ]]
[[ $(jq -r '.module.vermagic' "$manifest") == "$vermagic" ]]

printf 'verified ds5bridge_vhci for %s\n' "$kernel_release"
