#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file="$repo_dir/kernel/targets/targets.json"
output_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$repo_dir/artifacts/kernel"}
target_id=
cycles=1
test_failpoints=false
loaded_udc_core=false
hcd_device=/sys/bus/platform/devices/ds5bridge-vhci-hcd.0
udc_device=/sys/bus/platform/devices/ds5bridge-vhci-udc.0
hcd_driver=/sys/bus/platform/drivers/ds5bridge-vhci-hcd
udc_driver=/sys/bus/platform/drivers/ds5bridge-vhci-udc
udc_class=/sys/class/udc/ds5bridge-vhci-udc.0
last_root_bus=

usage() {
    printf '%s\n' \
        'usage: test-load.sh --target ID [--output-root DIR] [--cycles N] [--fault-injection]' \
        '' \
        'Runs the exact-kernel controller registration and teardown tests.'
}

cleanup() {
    if [[ -d /sys/module/ds5bridge_vhci ]]; then
        printf 'cleaning up loaded ds5bridge_vhci module\n' >&2
        sudo rmmod ds5bridge_vhci || true
    fi
    if [[ $loaded_udc_core == true && -d /sys/module/udc_core ]]; then
        printf 'restoring initially unloaded udc-core module\n' >&2
        sudo modprobe --remove udc-core || true
    fi
}
trap cleanup EXIT INT TERM

assert_absent() {
    local path

    [[ ! -d /sys/module/ds5bridge_vhci ]] || {
        printf 'ds5bridge_vhci remained loaded\n' >&2
        return 1
    }
    for path in "$hcd_device" "$udc_device" "$hcd_driver" "$udc_driver" "$udc_class"; do
        [[ ! -e $path && ! -L $path ]] || {
            printf 'controller resource remained after teardown: %s\n' "$path" >&2
            return 1
        }
    done
    if [[ -n $last_root_bus && -e $last_root_bus ]]; then
        printf 'USB root bus remained after teardown: %s\n' "$last_root_bus" >&2
        return 1
    fi
}

assert_registered_disconnected() {
    local abi_path=/sys/module/ds5bridge_vhci/parameters/abi_version
    local fail_path=/sys/module/ds5bridge_vhci/parameters/init_fail_step
    local connect_ready_path="$udc_device/connect_ready"
    local candidate
    local candidate_name
    local bus_number
    local udc_state
    local -a usb_roots=()

    [[ -d /sys/module/ds5bridge_vhci ]] || {
        printf 'module is not present after insmod\n' >&2
        return 1
    }
    [[ -r $abi_path && $(< "$abi_path") == "$expected_abi" ]] || {
        printf 'loaded module did not expose ABI %s\n' "$expected_abi" >&2
        return 1
    }
    [[ -r $fail_path && $(< "$fail_path") == 0 ]] || {
        printf 'normal load retained an initialization failure point\n' >&2
        return 1
    }
    for candidate in "$hcd_device" "$udc_device" "$hcd_driver" "$udc_driver" "$udc_class"; do
        [[ -e $candidate ]] || {
            printf 'registered controller resource is missing: %s\n' "$candidate" >&2
            return 1
        }
    done
    [[ -r $connect_ready_path && $(< "$connect_ready_path") == 0 ]] || {
        printf 'UDC connection gate is missing or initially open\n' >&2
        return 1
    }

    shopt -s nullglob
    for candidate in "$hcd_device"/usb*; do
        candidate_name=${candidate##*/}
        if [[ -d $candidate && $candidate_name =~ ^usb[0-9]+$ ]]; then
            usb_roots+=("$candidate")
        fi
    done
    shopt -u nullglob
    ((${#usb_roots[@]} == 1)) || {
        printf 'expected one virtual root bus, found %d\n' "${#usb_roots[@]}" >&2
        return 1
    }

    last_root_bus=${usb_roots[0]}
    bus_number=${last_root_bus##*/usb}
    [[ ! -e /sys/bus/usb/devices/"$bus_number"-1 ]] || {
        printf 'unbound root port unexpectedly exposed a USB device\n' >&2
        return 1
    }
    [[ -r $udc_class/state ]] || {
        printf 'UDC state is not readable\n' >&2
        return 1
    }
    udc_state=$(< "$udc_class/state")
    [[ $udc_state == 'not attached' ]] || {
        printf 'unbound UDC is not disconnected: %s\n' "$udc_state" >&2
        return 1
    }
}

run_registration_cycle() {
    sudo insmod "$module"
    assert_registered_disconnected
    sudo rmmod ds5bridge_vhci
    assert_absent
}

run_failure_matrix() {
    local step

    for ((step = 1; step <= failpoint_count; step++)); do
        printf 'testing initialization failure point %d/%d\n' "$step" "$failpoint_count"
        if sudo insmod "$module" init_fail_step="$step" 2>/dev/null; then
            printf 'failure point %d unexpectedly allowed module load\n' "$step" >&2
            return 1
        fi
        assert_absent
    done
}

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
        --cycles)
            cycles=${2:-}
            shift 2
            ;;
        --fault-injection)
            test_failpoints=true
            shift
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
[[ $cycles =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--cycles must be a positive integer\n' >&2
    exit 2
}

target=$(jq --arg id "$target_id" -cS '.targets[] | select(.id == $id)' "$targets_file")
[[ -n $target ]] || {
    printf 'unknown kernel target: %s\n' "$target_id" >&2
    exit 2
}

expected_release=$(jq -r '.kernel.release' <<< "$target")
expected_abi=1
minimum_stage=2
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
module_stage=$(modinfo -F ds5bridge_stage "$module")
failpoint_count=$(modinfo -F ds5bridge_init_failpoints "$module")

if [[ ! $module_stage =~ ^[0-9]+$ ]] || ((module_stage < minimum_stage)); then
    printf 'test requires implementation stage %s or later, artifact is stage %s\n' \
        "$minimum_stage" "$module_stage" >&2
    exit 1
fi
[[ $failpoint_count =~ ^[1-9][0-9]*$ ]] || {
    printf 'artifact has invalid failure point metadata: %s\n' "$failpoint_count" >&2
    exit 1
}

assert_absent
sudo -v
if [[ ! -d /sys/module/udc_core ]]; then
    sudo modprobe udc-core
    loaded_udc_core=true
fi

if [[ $test_failpoints == true ]]; then
    run_failure_matrix
fi

for ((cycle = 1; cycle <= cycles; cycle++)); do
    run_registration_cycle
done

if [[ $loaded_udc_core == true ]]; then
    sudo modprobe --remove udc-core
    loaded_udc_core=false
fi

printf 'Stage %s lifecycle passed: %d registration cycles' "$module_stage" "$cycles"
if [[ $test_failpoints == true ]]; then
    printf ', %d initialization failure points' "$failpoint_count"
fi
printf ' on %s\n' "$running_release"
