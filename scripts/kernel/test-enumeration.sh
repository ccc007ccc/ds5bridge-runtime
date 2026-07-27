#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file="$repo_dir/kernel/targets/targets.json"
output_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$repo_dir/artifacts/kernel"}
target_id=
cycles=1
trace_output=
temporary_trace=false
trace_created=false
fixture_name=ds5bridge_stage2_test
gadget_root=/sys/kernel/config/usb_gadget
gadget="$gadget_root/$fixture_name"
config="$gadget/configs/c.1"
function="$gadget/functions/hid.usb0"
udc_name=ds5bridge-vhci-udc.0
udc_class="/sys/class/udc/$udc_name"
hcd_device=/sys/bus/platform/devices/ds5bridge-vhci-hcd.0
udc_device=/sys/bus/platform/devices/ds5bridge-vhci-udc.0
connect_ready="$udc_device/connect_ready"
hcd_driver=/sys/bus/platform/drivers/ds5bridge-vhci-hcd
udc_driver=/sys/bus/platform/drivers/ds5bridge-vhci-udc
protected_probe="$gadget_root/ds5bridge_probe"
protected_probe_present=false
protected_probe_udc=
usb_device=
root_bus=
usbmon_wait_pid=
fixture_created=false
module_loaded=false
loaded_udc_core=false
loaded_libcomposite=false
loaded_usb_f_hid=false
loaded_usbmon=false
expected_usb_descriptor_sha256=8796e5626e2ea0793f4f2dd16eb1179db8085eafab426f533efcf98887ce6a83
expected_report_descriptor_sha256=17ab19e3c2253128a02072256dd4907d8606d9550310053eb9536ad48cad8227
report_descriptor='\x06\x00\xff\x09\x01\xa1\x01\x15\x00\x26\xff\x00\x75\x08\x95\x08\x09\x01\x81\x02\x95\x08\x09\x01\x91\x02\xc0'

usage() {
    printf '%s\n' \
        'usage: test-enumeration.sh --target ID [--output-root DIR] [--cycles N] [--trace-output FILE]' \
        '' \
        'Enumerates the fixed Stage 2 HID fixture on the exact-kernel controller.'
}

write_attr() {
    local path=$1
    local value=$2

    printf '%s\n' "$value" | sudo tee "$path" >/dev/null
}

assert_attr() {
    local path=$1
    local expected=$2
    local label=$3
    local actual

    actual=$(< "$path")
    [[ $actual == "$expected" ]] || {
        printf '%s mismatch: expected %s, found %s\n' \
            "$label" "$expected" "$actual" >&2
        return 1
    }
}

wait_for() {
    local description=$1
    shift
    local attempt

    for ((attempt = 0; attempt < 100; attempt++)); do
        if "$@"; then
            return 0
        fi
        sleep 0.05
    done

    printf 'timed out waiting for %s\n' "$description" >&2
    return 1
}

path_exists() {
    [[ -e $1 || -L $1 ]]
}

path_absent() {
    [[ ! -e $1 && ! -L $1 ]]
}

udc_is_configured() {
    [[ -r $udc_class/state && $(< "$udc_class/state") == configured ]]
}

udc_is_detached() {
    [[ -r $udc_class/state && $(< "$udc_class/state") == 'not attached' ]]
}

stop_usbmon() {
    local wait_status=0

    if [[ -n $usbmon_wait_pid ]]; then
        wait "$usbmon_wait_pid" || wait_status=$?
        if ((wait_status != 0 && wait_status != 124)); then
            printf 'usbmon reader exited unexpectedly: %d\n' "$wait_status" >&2
            return 1
        fi
    fi
    usbmon_wait_pid=
}

remove_fixture() {
    local failed=false

    [[ $fixture_created == true ]] || return 0

    if [[ -e $gadget/UDC && -n $(< "$gadget/UDC") ]]; then
        write_attr "$gadget/UDC" '' || failed=true
        if [[ -n $usb_device ]]; then
            wait_for 'host device removal during cleanup' path_absent "$usb_device" || failed=true
        fi
    fi
    [[ ! -L $config/hid.usb0 ]] || sudo unlink "$config/hid.usb0" || failed=true
    [[ ! -d $function ]] || sudo rmdir "$function" || failed=true
    [[ ! -d $config/strings/0x409 ]] || sudo rmdir "$config/strings/0x409" || failed=true
    [[ ! -d $config ]] || sudo rmdir "$config" || failed=true
    [[ ! -d $gadget/strings/0x409 ]] || sudo rmdir "$gadget/strings/0x409" || failed=true
    [[ ! -d $gadget ]] || sudo rmdir "$gadget" || failed=true
    if [[ ! -d $gadget ]]; then
        fixture_created=false
    else
        failed=true
    fi

    [[ $failed == false ]]
}

cleanup() {
    local status=$1
    local cleanup_failed=false

    trap - EXIT
    set +e
    stop_usbmon || cleanup_failed=true
    remove_fixture || cleanup_failed=true
    if [[ $module_loaded == true && -d /sys/module/ds5bridge_vhci ]]; then
        sudo rmmod ds5bridge_vhci || cleanup_failed=true
    fi
    module_loaded=false
    if [[ $loaded_usbmon == true && -d /sys/module/usbmon ]]; then
        sudo modprobe --remove usbmon || cleanup_failed=true
    fi
    if [[ $loaded_usb_f_hid == true && -d /sys/module/usb_f_hid ]]; then
        sudo modprobe --remove usb_f_hid || cleanup_failed=true
    fi
    if [[ $loaded_libcomposite == true && -d /sys/module/libcomposite ]]; then
        sudo modprobe --remove libcomposite || cleanup_failed=true
    fi
    if [[ $loaded_udc_core == true && -d /sys/module/udc_core ]]; then
        sudo modprobe --remove udc-core || cleanup_failed=true
    fi
    if [[ $trace_created == true && $temporary_trace == true && $status -eq 0 &&
          $cleanup_failed == false ]]; then
        rm -f -- "$trace_output"
    elif [[ $trace_created == true ]]; then
        printf 'usbmon trace retained at %s\n' "$trace_output" >&2
    fi
    if [[ $status -eq 0 && $cleanup_failed == true ]]; then
        printf 'Stage 2 cleanup did not restore the initial module state\n' >&2
        status=1
    fi
    exit "$status"
}

trap 'cleanup "$?"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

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
        --trace-output)
            trace_output=${2:-}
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
[[ $cycles =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--cycles must be a positive integer\n' >&2
    exit 2
}

for command in awk jq mktemp modinfo mountpoint od readlink realpath sha256sum sudo timeout tr udevadm; do
    command -v "$command" >/dev/null || {
        printf 'required command not found: %s\n' "$command" >&2
        exit 2
    }
done

target=$(jq --arg id "$target_id" -cS '.targets[] | select(.id == $id)' "$targets_file")
[[ -n $target ]] || {
    printf 'unknown kernel target: %s\n' "$target_id" >&2
    exit 2
}

expected_release=$(jq -r '.kernel.release' <<< "$target")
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
mountpoint -q /sys/kernel/config || {
    printf 'ConfigFS is not mounted at /sys/kernel/config\n' >&2
    exit 1
}
mountpoint -q /sys/kernel/debug || {
    printf 'debugfs is not mounted at /sys/kernel/debug\n' >&2
    exit 1
}
[[ ! -d /sys/module/ds5bridge_vhci ]] || {
    printf 'ds5bridge_vhci is already loaded; refusing to change existing state\n' >&2
    exit 1
}
"$script_dir/verify-artifact.sh" --target "$target_id" --output-root "$output_root"
module="$output_root/$target_id/ds5bridge_vhci.ko"
[[ $(modinfo -F ds5bridge_abi "$module") == 1 ]] || {
    printf 'enumeration test requires module ABI 1\n' >&2
    exit 1
}
module_stage=$(modinfo -F ds5bridge_stage "$module")
if [[ ! $module_stage =~ ^[0-9]+$ ]] || ((module_stage < 2)); then
    printf 'enumeration test requires implementation Stage 2 or later\n' >&2
    exit 1
fi

if [[ -z $trace_output ]]; then
    trace_output=$(mktemp -p "${TMPDIR:-/tmp}" ds5bridge-stage2-usbmon.XXXXXX)
    temporary_trace=true
    trace_created=true
else
    trace_output=$(realpath -m -- "$trace_output")
    [[ ! -e $trace_output ]] || {
        printf 'trace output already exists: %s\n' "$trace_output" >&2
        exit 1
    }
    : > "$trace_output"
    trace_created=true
fi
sudo -v
if [[ ! -d /sys/module/udc_core ]]; then
    sudo modprobe udc-core
    loaded_udc_core=true
fi
if [[ ! -d /sys/module/libcomposite ]]; then
    sudo modprobe libcomposite
    loaded_libcomposite=true
fi
[[ -d $gadget_root ]] || {
    printf 'ConfigFS usb_gadget subsystem is unavailable at %s\n' "$gadget_root" >&2
    exit 1
}
[[ ! -e $gadget && ! -L $gadget ]] || {
    printf 'fixture already exists; refusing ownership conflict: %s\n' "$gadget" >&2
    exit 1
}
if [[ -d $protected_probe ]]; then
    protected_probe_present=true
    protected_probe_udc=$(< "$protected_probe/UDC")
fi
if [[ ! -d /sys/module/usb_f_hid ]]; then
    sudo modprobe usb_f_hid
    loaded_usb_f_hid=true
fi
if [[ ! -d /sys/module/usbmon ]]; then
    sudo modprobe usbmon
    loaded_usbmon=true
fi

sudo insmod "$module"
module_loaded=true
[[ -d $udc_class ]] || {
    printf 'project UDC was not registered: %s\n' "$udc_class" >&2
    exit 1
}
wait_for 'unbound project UDC' udc_is_detached
assert_attr "$connect_ready" 0 'initial connection gate'

shopt -s nullglob
usb_roots=("$hcd_device"/usb*)
shopt -u nullglob
valid_roots=()
for candidate in "${usb_roots[@]}"; do
    candidate_name=${candidate##*/}
    if [[ -d $candidate && $candidate_name =~ ^usb[0-9]+$ ]]; then
        valid_roots+=("$candidate")
    fi
done
((${#valid_roots[@]} == 1)) || {
    printf 'expected one project root bus, found %d\n' "${#valid_roots[@]}" >&2
    exit 1
}
root_bus=${valid_roots[0]##*/usb}
usb_device="/sys/bus/usb/devices/$root_bus-1"
usbmon_source="/sys/kernel/debug/usb/usbmon/${root_bus}u"
sudo test -r "$usbmon_source" || {
    printf 'per-bus usbmon source is unavailable: %s\n' "$usbmon_source" >&2
    exit 1
}

sudo mkdir "$gadget"
fixture_created=true
sudo mkdir "$gadget/strings/0x409"
sudo mkdir "$config"
sudo mkdir "$config/strings/0x409"
write_attr "$gadget/idVendor" 0x1d6b
write_attr "$gadget/idProduct" 0x0104
write_attr "$gadget/bcdUSB" 0x0200
write_attr "$gadget/bcdDevice" 0x0200
write_attr "$gadget/bDeviceClass" 0
write_attr "$gadget/bDeviceSubClass" 0
write_attr "$gadget/bDeviceProtocol" 0
write_attr "$gadget/bMaxPacketSize0" 64
write_attr "$gadget/max_speed" high-speed
write_attr "$gadget/strings/0x409/manufacturer" 'ds5bridge project'
write_attr "$gadget/strings/0x409/product" 'Stage 2 enumeration fixture'
write_attr "$gadget/strings/0x409/serialnumber" stage2-fixture
write_attr "$config/MaxPower" 2
write_attr "$config/bmAttributes" 0x80
write_attr "$config/strings/0x409/configuration" 'Stage 2 HID'
sudo mkdir "$function"
write_attr "$function/protocol" 0
write_attr "$function/subclass" 0
write_attr "$function/report_length" 8
write_attr "$function/interval" 4
write_attr "$function/no_out_endpoint" 0
printf '%b' "$report_descriptor" | sudo tee "$function/report_desc" >/dev/null
report_source_hash=$(sha256sum "$function/report_desc" | awk '{print $1}')
[[ $report_source_hash == "$expected_report_descriptor_sha256" ]] || {
    printf 'ConfigFS report descriptor hash mismatch: %s\n' "$report_source_hash" >&2
    exit 1
}
sudo ln -s "$function" "$config/hid.usb0"

# Root opens usbmon; the calling user intentionally owns the redirected trace.
# shellcheck disable=SC2024
sudo timeout --signal=TERM 6s cat "$usbmon_source" > "$trace_output" &
usbmon_wait_pid=$!
sleep 0.05
[[ -d /proc/$usbmon_wait_pid ]] || {
    printf 'usbmon reader failed to start\n' >&2
    exit 1
}

find_hid_device() {
    local hid_candidate
    local hid_real
    local usb_real

    usb_real=$(readlink -f "$usb_device")
    shopt -s nullglob
    for hid_candidate in /sys/bus/hid/devices/0003:1D6B:0104.*; do
        hid_real=$(readlink -f "$hid_candidate")
        if [[ $hid_real == "$usb_real/"* && -r $hid_candidate/report_descriptor ]]; then
            printf '%s\n' "$hid_candidate"
            shopt -u nullglob
            return 0
        fi
    done
    shopt -u nullglob
    return 1
}

verify_enumerated_device() {
    local descriptor_hex
    local descriptor_hash
    local hid_device
    local report_hex
    local report_hash

    assert_attr "$usb_device/idVendor" 1d6b 'host idVendor'
    assert_attr "$usb_device/idProduct" 0104 'host idProduct'
    assert_attr "$usb_device/bcdDevice" 0200 'host bcdDevice'
    assert_attr "$usb_device/product" 'Stage 2 enumeration fixture' 'host product'
    assert_attr "$usb_device/manufacturer" 'ds5bridge project' 'host manufacturer'
    assert_attr "$usb_device/serial" stage2-fixture 'host serial'
    descriptor_hex=$(od -An -v -t x1 "$usb_device/descriptors" | tr -d ' \n')
    [[ ${#descriptor_hex} -eq 118 ]] || {
        printf 'host USB descriptor length is %d, expected 59\n' \
            "$(( ${#descriptor_hex} / 2 ))" >&2
        return 1
    }
    descriptor_hash=$(sha256sum "$usb_device/descriptors" | awk '{print $1}')
    [[ $descriptor_hash == "$expected_usb_descriptor_sha256" ]] || {
        printf 'host USB descriptor hash mismatch: %s\n' "$descriptor_hash" >&2
        return 1
    }
    wait_for 'host HID device' find_hid_device >/dev/null
    hid_device=$(find_hid_device)
    report_hex=$(od -An -v -t x1 "$hid_device/report_descriptor" | tr -d ' \n')
    [[ ${#report_hex} -eq 54 ]] || {
        printf 'host HID report descriptor length is %d, expected 27\n' \
            "$(( ${#report_hex} / 2 ))" >&2
        return 1
    }
    report_hash=$(sha256sum "$hid_device/report_descriptor" | awk '{print $1}')
    [[ $report_hash == "$expected_report_descriptor_sha256" ]] || {
        printf 'host HID report descriptor hash mismatch: %s\n' "$report_hash" >&2
        return 1
    }
}

bind_fixture() {
    write_attr "$gadget/UDC" "$udc_name"
    assert_attr "$connect_ready" 0 'gated connection'
    [[ ! -e $usb_device && ! -L $usb_device ]] || {
        printf 'host USB device appeared before the connection gate opened\n' >&2
        return 1
    }
    write_attr "$connect_ready" 1
    assert_attr "$connect_ready" 1 'open connection gate'
    wait_for 'host USB device' path_exists "$usb_device"
    wait_for 'configured project UDC' udc_is_configured
    udevadm settle --timeout=5
    verify_enumerated_device
}

unbind_fixture() {
    write_attr "$gadget/UDC" ''
    assert_attr "$connect_ready" 0 'reset connection gate'
    wait_for 'host USB device removal' path_absent "$usb_device"
    wait_for 'detached project UDC' udc_is_detached
    udevadm settle --timeout=5
}

bind_fixture
stop_usbmon

trace_has_setup() {
    local request_type=$1
    local request=$2
    local value=${3:-}
    local setup_index=${4:-}
    local setup_length=${5:-}

    awk -v bus="$root_bus" -v request_type="$request_type" \
        -v request="$request" -v value="$value" -v setup_index="$setup_index" \
        -v setup_length="$setup_length" '
        $3 == "S" && $5 == "s" {
            split($4, endpoint, ":")
            if ((endpoint[2] + 0) != (bus + 0) || endpoint[4] != "0")
                next
            if (tolower($6) != request_type || tolower($7) != request)
                next
            if (value != "" && tolower($8) != value)
                next
            if (setup_index != "" && tolower($9) != setup_index)
                next
            if (setup_length != "" && tolower($10) != setup_length)
                next
            found = 1
        }
        END { exit(found ? 0 : 1) }
    ' "$trace_output"
}

trace_has_setup 80 06 0100 0000 || {
    printf 'usbmon did not capture GET_DESCRIPTOR(Device)\n' >&2
    exit 1
}
trace_has_setup 80 06 0200 0000 || {
    printf 'usbmon did not capture GET_DESCRIPTOR(Configuration)\n' >&2
    exit 1
}
trace_has_setup 00 05 || {
    printf 'usbmon did not capture SET_ADDRESS\n' >&2
    exit 1
}
trace_has_setup 00 09 0001 0000 || {
    printf 'usbmon did not capture SET_CONFIGURATION(1)\n' >&2
    exit 1
}
trace_has_setup 81 06 2200 0000 001b || {
    printf 'usbmon did not capture GET_DESCRIPTOR(HID report)\n' >&2
    exit 1
}

if ! awk -v bus="$root_bus" '
    $3 == "C" {
        split($4, endpoint, ":")
        if ((endpoint[2] + 0) == (bus + 0) && endpoint[4] == "0" && $5 != "0") {
            print
            failed = 1
        }
    }
    END { exit(failed ? 1 : 0) }
' "$trace_output"; then
    printf 'usbmon captured a failed EP0 completion\n' >&2
    exit 1
fi

unbind_fixture
for ((cycle = 2; cycle <= cycles; cycle++)); do
    bind_fixture
    unbind_fixture
done

remove_fixture
sudo rmmod ds5bridge_vhci
module_loaded=false
[[ ! -d /sys/module/ds5bridge_vhci ]] || {
    printf 'project module remained loaded\n' >&2
    exit 1
}
[[ ! -e $udc_class && ! -L $udc_class ]] || {
    printf 'project UDC remained after module unload\n' >&2
    exit 1
}
[[ ! -e $hcd_device && ! -L $hcd_device ]] || {
    printf 'project HCD device remained after module unload\n' >&2
    exit 1
}
for resource in "$udc_device" "$hcd_driver" "$udc_driver" "$udc_class"; do
    [[ ! -e $resource && ! -L $resource ]] || {
        printf 'project controller resource remained after module unload: %s\n' \
            "$resource" >&2
        exit 1
    }
done
[[ ! -e /sys/bus/usb/devices/usb"$root_bus" &&
   ! -L /sys/bus/usb/devices/usb"$root_bus" ]] || {
    printf 'project root bus remained after module unload\n' >&2
    exit 1
}
[[ ! -e $gadget && ! -L $gadget ]] || {
    printf 'Stage 2 fixture remained after cleanup\n' >&2
    exit 1
}
if [[ $protected_probe_present == true ]]; then
    [[ -d $protected_probe && $(< "$protected_probe/UDC") == "$protected_probe_udc" ]] || {
        printf 'pre-existing ds5bridge_probe state changed during the test\n' >&2
        exit 1
    }
else
    [[ ! -e $protected_probe && ! -L $protected_probe ]] || {
        printf 'ds5bridge_probe appeared during the test\n' >&2
        exit 1
    }
fi

printf 'Stage 2 enumeration passed: %d bind/unbind cycles on %s\n' \
    "$cycles" "$running_release"
