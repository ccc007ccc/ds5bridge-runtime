#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file="$repo_dir/kernel/targets/targets.json"
output_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$repo_dir/artifacts/kernel"}
target_id=
loaded=false

usage() {
    printf '%s\n' 'usage: test-load.sh --target ID [--output-root DIR]'
}

cleanup() {
    if [[ $loaded == true && -d /sys/module/ds5bridge_vhci ]]; then
        printf 'cleaning up loaded ds5bridge_vhci module\n' >&2
        sudo rmmod ds5bridge_vhci || true
    fi
}
trap cleanup EXIT INT TERM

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
        --help|-h)
            usage
            exit 0
            ;;
        *)
            printf 'unknown argument: %s\n' "$1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

[[ -n $target_id ]] || {
    printf -- '--target is required\n' >&2
    exit 2
}

target=$(jq --arg id "$target_id" -cS '.targets[] | select(.id == $id)' "$targets_file")
[[ -n $target ]] || {
    printf 'unknown kernel target: %s\n' "$target_id" >&2
    exit 2
}

expected_release=$(jq -r '.kernel.release' <<< "$target")
expected_abi=1
running_release=$(uname -r)
[[ $running_release == "$expected_release" ]] || {
    printf 'running kernel does not match artifact\nexpected: %s\nrunning:  %s\n' \
        "$expected_release" "$running_release" >&2
    exit 1
}

[[ $(< /proc/sys/kernel/modules_disabled) == 0 ]] || {
    printf 'kernel module loading is disabled\n' >&2
    exit 1
}

if [[ -r /sys/module/module/parameters/sig_enforce ]] &&
   [[ $(< /sys/module/module/parameters/sig_enforce) == Y ]]; then
    printf 'this unsigned development module cannot pass signature enforcement\n' >&2
    exit 1
fi

[[ ! -d /sys/module/ds5bridge_vhci ]] || {
    printf 'ds5bridge_vhci is already loaded; refusing to change existing state\n' >&2
    exit 1
}

"$script_dir/verify-artifact.sh" --target "$target_id" --output-root "$output_root"
module="$output_root/$target_id/ds5bridge_vhci.ko"

sudo insmod "$module"
loaded=true

abi_path=/sys/module/ds5bridge_vhci/parameters/abi_version
[[ -r $abi_path ]] || {
    printf 'loaded module did not expose ABI parameter\n' >&2
    exit 1
}
[[ $(< "$abi_path") == "$expected_abi" ]] || {
    printf 'unexpected loaded module ABI: %s\n' "$(< "$abi_path")" >&2
    exit 1
}

sudo rmmod ds5bridge_vhci
loaded=false
[[ ! -d /sys/module/ds5bridge_vhci ]] || {
    printf 'module remained present after rmmod\n' >&2
    exit 1
}

printf 'load/unload smoke test passed for %s\n' "$running_release"
