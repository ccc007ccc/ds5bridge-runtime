#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file="$repo_dir/kernel/targets/targets.json"
container_engine=${CONTAINER_ENGINE:-podman}
build_image=true
target_id=
output_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$repo_dir/artifacts/kernel"}

usage() {
    printf '%s\n' \
        'usage: build-local.sh [--target ID] [--no-image-build] [--output-root DIR]' \
        '' \
        'Builds ds5bridge_vhci with the exact SteamOS target container.'
}

while (($#)); do
    case $1 in
        --target)
            target_id=${2:-}
            shift 2
            ;;
        --no-image-build)
            build_image=false
            shift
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

command -v jq >/dev/null || {
    printf 'jq is required\n' >&2
    exit 2
}
command -v "$container_engine" >/dev/null || {
    printf 'container engine not found: %s\n' "$container_engine" >&2
    exit 2
}
"$script_dir/validate-targets.sh" "$targets_file"

if [[ -z $target_id ]]; then
    target_id=$(jq -r '.targets[0].id' "$targets_file")
fi

target=$(jq --arg id "$target_id" -cS '.targets[] | select(.id == $id)' "$targets_file")
[[ -n $target ]] || {
    printf 'unknown kernel target: %s\n' "$target_id" >&2
    exit 2
}

json_value() {
    jq -er "$1" <<< "$target"
}

base_image=$(json_value '.builder.base_image')
keyring_url=$(json_value '.builder.holo_keyring_url')
keyring_sha256=$(json_value '.builder.holo_keyring_sha256')
kernel_release=$(json_value '.kernel.release')
kernel_package=$(json_value '.kernel.package')
kernel_version=$(json_value '.kernel.version')
headers_package=$(json_value '.kernel.headers_package')
headers_version=$(json_value '.kernel.headers_version')
headers_sha256=$(json_value '.kernel.headers_sha256')
gcc_version=$(json_value '.toolchain.gcc')
binutils_version=$(json_value '.toolchain.binutils')
make_version=$(json_value '.toolchain.make')
pahole_version=$(json_value '.toolchain.pahole')
python_version=$(json_value '.toolchain.python')
image_tag="localhost/ds5bridge-kernel-builder:$target_id"
target_sha256=$(printf '%s' "$target" | sha256sum | awk '{print $1}')
builder_context_sha256=$(
    cd "$repo_dir/tools/kernel-builder"
    sha256sum Containerfile build-module.sh pacman.conf | sha256sum | awk '{print $1}'
)

if [[ $build_image == true ]]; then
    "$container_engine" build \
        --file "$repo_dir/tools/kernel-builder/Containerfile" \
        --build-arg "BASE_IMAGE=$base_image" \
        --build-arg "HOLO_KEYRING_URL=$keyring_url" \
        --build-arg "HOLO_KEYRING_SHA256=$keyring_sha256" \
        --build-arg "GCC_VERSION=$gcc_version" \
        --build-arg "BINUTILS_VERSION=$binutils_version" \
        --build-arg "MAKE_VERSION=$make_version" \
        --build-arg "PAHOLE_VERSION=$pahole_version" \
        --build-arg "PYTHON_VERSION=$python_version" \
        --build-arg "HEADERS_PACKAGE=$headers_package" \
        --build-arg "HEADERS_VERSION=$headers_version" \
        --build-arg "HEADERS_SHA256=$headers_sha256" \
        --build-arg "KERNEL_RELEASE=$kernel_release" \
        --label "org.ds5bridge.kernel-target=$target_id" \
        --label "org.ds5bridge.target-lock-sha256=$target_sha256" \
        --label "org.ds5bridge.builder-context-sha256=$builder_context_sha256" \
        --tag "$image_tag" \
        "$repo_dir/tools/kernel-builder"
fi

image_metadata=$("$container_engine" image inspect "$image_tag")
builder_image_id=$(jq -er '.[0].Id' <<< "$image_metadata")
image_target_sha256=$(jq -er \
    '.[0].Config.Labels["org.ds5bridge.target-lock-sha256"] // .[0].Labels["org.ds5bridge.target-lock-sha256"]' \
    <<< "$image_metadata")
image_builder_context_sha256=$(jq -r \
    '.[0].Config.Labels["org.ds5bridge.builder-context-sha256"] // .[0].Labels["org.ds5bridge.builder-context-sha256"] // empty' \
    <<< "$image_metadata")
[[ $image_target_sha256 == "$target_sha256" ]] || {
    printf 'builder image target lock mismatch; rebuild without --no-image-build\n' >&2
    exit 1
}
[[ $image_builder_context_sha256 == "$builder_context_sha256" ]] || {
    printf 'builder image source mismatch; rebuild without --no-image-build\n' >&2
    exit 1
}

source_revision=$(git -C "$repo_dir" rev-parse HEAD)
source_date_epoch=$(git -C "$repo_dir" show -s --format=%ct HEAD)
source_dirty=false
[[ -z $(git -C "$repo_dir" status --porcelain --untracked-files=normal) ]] || source_dirty=true
target_output="$output_root/$target_id"
mkdir -p "$target_output"

run_args=(
    run --rm --network=none
    --volume "$repo_dir:/src:ro"
    --volume "$target_output:/out:rw"
    --env "TARGET_ID=$target_id"
    --env "KERNEL_RELEASE=$kernel_release"
    --env "KERNEL_PACKAGE=$kernel_package"
    --env "KERNEL_VERSION=$kernel_version"
    --env "HEADERS_PACKAGE=$headers_package"
    --env "HEADERS_VERSION=$headers_version"
    --env "HEADERS_SHA256=$headers_sha256"
    --env "TARGET_SHA256=$target_sha256"
    --env "BUILDER_BASE_IMAGE=$base_image"
    --env "BUILDER_IMAGE_ID=$builder_image_id"
    --env "BUILDER_CONTEXT_SHA256=$builder_context_sha256"
    --env "SOURCE_REVISION=$source_revision"
    --env "SOURCE_DATE_EPOCH=$source_date_epoch"
    --env "SOURCE_DIRTY=$source_dirty"
)

if [[ $(basename -- "$container_engine") == podman ]]; then
    run_args+=(--userns=keep-id --user "$(id -u):$(id -g)")
else
    run_args+=(--user "$(id -u):$(id -g)")
fi

"$container_engine" "${run_args[@]}" "$image_tag"
"$script_dir/verify-artifact.sh" --target "$target_id" --output-root "$output_root"
