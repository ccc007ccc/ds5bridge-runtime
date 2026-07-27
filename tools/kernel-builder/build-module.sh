#!/usr/bin/env bash

set -euo pipefail

required=(
    TARGET_ID
    KERNEL_RELEASE
    KERNEL_PACKAGE
    KERNEL_VERSION
    HEADERS_PACKAGE
    HEADERS_VERSION
    HEADERS_SHA256
    TARGET_SHA256
    BUILDER_BASE_IMAGE
    BUILDER_IMAGE_ID
    BUILDER_CONTEXT_SHA256
    SOURCE_REVISION
    SOURCE_DATE_EPOCH
    SOURCE_DIRTY
)

for name in "${required[@]}"; do
    if [[ -z ${!name:-} ]]; then
        printf 'missing required environment variable: %s\n' "$name" >&2
        exit 2
    fi
done

source_root=${SOURCE_ROOT:-/src}
output_root=${OUTPUT_ROOT:-/out}
kernel_tree="/usr/lib/modules/$KERNEL_RELEASE/build"
build_root=/build/ds5bridge
module_root="$build_root/kernel"

[[ -d $source_root/kernel ]] || {
    printf 'kernel source directory not found: %s/kernel\n' "$source_root" >&2
    exit 2
}
[[ -d $kernel_tree ]] || {
    printf 'target kernel build tree not found: %s\n' "$kernel_tree" >&2
    exit 2
}
[[ -d $output_root && -w $output_root ]] || {
    printf 'output directory is not writable: %s\n' "$output_root" >&2
    exit 2
}

mkdir -p "$module_root/include" "$module_root/src"
cp -a "$source_root/kernel/Kbuild" "$source_root/kernel/Makefile" "$module_root/"
cp -a "$source_root/kernel/include/." "$module_root/include/"
cp -a "$source_root/kernel/src/." "$module_root/src/"

export KBUILD_BUILD_TIMESTAMP="@$SOURCE_DATE_EPOCH"
export SOURCE_DATE_EPOCH

make -C "$kernel_tree" \
    M="$module_root" \
    W=1 \
    KCFLAGS="-fdebug-prefix-map=$build_root=/usr/src/ds5bridge -ffile-prefix-map=$build_root=/usr/src/ds5bridge" \
    modules

module="$module_root/ds5bridge_vhci.ko"
[[ -f $module ]] || {
    printf 'expected module was not produced: %s\n' "$module" >&2
    exit 1
}

module_name=$(modinfo -F name "$module")
module_version=$(modinfo -F version "$module")
module_license=$(modinfo -F license "$module")
module_abi=$(modinfo -F ds5bridge_abi "$module")
module_stage=$(modinfo -F ds5bridge_stage "$module")
module_failpoints=$(modinfo -F ds5bridge_init_failpoints "$module")
module_upstream_commit=$(modinfo -F ds5bridge_upstream_commit "$module")
vermagic=$(modinfo -F vermagic "$module")

[[ $module_name == ds5bridge_vhci ]] || {
    printf 'unexpected module name: %s\n' "$module_name" >&2
    exit 1
}
[[ $module_license == GPL ]] || {
    printf 'unexpected module license: %s\n' "$module_license" >&2
    exit 1
}
[[ $module_abi =~ ^[0-9]+$ ]] || {
    printf 'invalid module ABI metadata: %s\n' "$module_abi" >&2
    exit 1
}
[[ $module_stage =~ ^[0-9]+$ ]] || {
    printf 'invalid implementation stage metadata: %s\n' "$module_stage" >&2
    exit 1
}
[[ $module_failpoints =~ ^[0-9]+$ ]] || {
    printf 'invalid initialization failpoint metadata: %s\n' "$module_failpoints" >&2
    exit 1
}
[[ $module_upstream_commit =~ ^[0-9a-f]{40}$ ]] || {
    printf 'invalid upstream commit metadata: %s\n' "$module_upstream_commit" >&2
    exit 1
}
case "$vermagic" in
    "$KERNEL_RELEASE "*) ;;
    *)
        printf 'vermagic does not match %s: %s\n' "$KERNEL_RELEASE" "$vermagic" >&2
        exit 1
        ;;
esac

install -m 0644 "$module" "$output_root/ds5bridge_vhci.ko"
zstd --compress --force --quiet --threads=1 --ultra -19 \
    "$output_root/ds5bridge_vhci.ko" \
    -o "$output_root/ds5bridge_vhci.ko.zst"

module_sha256=$(sha256sum "$output_root/ds5bridge_vhci.ko" | awk '{print $1}')
compressed_sha256=$(sha256sum "$output_root/ds5bridge_vhci.ko.zst" | awk '{print $1}')
gcc_version=$(pacman -Q gcc | awk '{print $2}')
binutils_version=$(pacman -Q binutils | awk '{print $2}')
make_version=$(pacman -Q make | awk '{print $2}')
pahole_version=$(pacman -Q pahole | awk '{print $2}')
python_version=$(pacman -Q python | awk '{print $2}')

jq --null-input \
    --arg target_id "$TARGET_ID" \
    --arg architecture x86_64 \
    --arg kernel_release "$KERNEL_RELEASE" \
    --arg kernel_package "$KERNEL_PACKAGE" \
    --arg kernel_version "$KERNEL_VERSION" \
    --arg headers_package "$HEADERS_PACKAGE" \
    --arg headers_version "$HEADERS_VERSION" \
    --arg headers_sha256 "$HEADERS_SHA256" \
    --arg target_sha256 "$TARGET_SHA256" \
    --arg module_name "$module_name" \
    --arg module_version "$module_version" \
    --arg module_abi "$module_abi" \
    --arg module_stage "$module_stage" \
    --arg module_failpoints "$module_failpoints" \
    --arg module_upstream_commit "$module_upstream_commit" \
    --arg vermagic "$vermagic" \
    --arg source_revision "$SOURCE_REVISION" \
    --arg source_date_epoch "$SOURCE_DATE_EPOCH" \
    --argjson source_dirty "$SOURCE_DIRTY" \
    --arg gcc "$gcc_version" \
    --arg binutils "$binutils_version" \
    --arg make "$make_version" \
    --arg pahole "$pahole_version" \
    --arg python "$python_version" \
    --arg builder_base_image "$BUILDER_BASE_IMAGE" \
    --arg builder_image_id "$BUILDER_IMAGE_ID" \
    --arg builder_context_sha256 "$BUILDER_CONTEXT_SHA256" \
    --arg module_sha256 "$module_sha256" \
    --arg compressed_sha256 "$compressed_sha256" \
    '{
        schema: 1,
        target: {
            id: $target_id,
            architecture: $architecture,
            kernel_release: $kernel_release,
            lock_sha256: $target_sha256,
            kernel: {
                package: $kernel_package,
                version: $kernel_version
            },
            headers: {
                package: $headers_package,
                version: $headers_version,
                sha256: $headers_sha256
            }
        },
        module: {
            name: $module_name,
            version: $module_version,
            abi: ($module_abi | tonumber),
            implementation_stage: ($module_stage | tonumber),
            init_failpoints: ($module_failpoints | tonumber),
            upstream_commit: $module_upstream_commit,
            vermagic: $vermagic,
            file: "ds5bridge_vhci.ko.zst",
            sha256: $compressed_sha256,
            uncompressed_sha256: $module_sha256
        },
        source: {
            revision: $source_revision,
            date_epoch: ($source_date_epoch | tonumber),
            dirty: $source_dirty
        },
        toolchain: {
            gcc: $gcc,
            binutils: $binutils,
            make: $make,
            pahole: $pahole,
            python: $python
        },
        builder: {
            base_image: $builder_base_image,
            local_image_id: $builder_image_id,
            context_sha256: $builder_context_sha256
        }
    }' > "$output_root/manifest.json"

(
    cd "$output_root"
    sha256sum ds5bridge_vhci.ko ds5bridge_vhci.ko.zst manifest.json \
        > SHA256SUMS
)

printf 'built %s %s for %s\n' "$module_name" "$module_version" "$KERNEL_RELEASE"
