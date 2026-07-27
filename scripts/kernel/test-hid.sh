#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file="$repo_dir/kernel/targets/targets.json"
output_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$repo_dir/artifacts/kernel"}
helper="$repo_dir/target/debug/stage3-hid-test"
target_id=
cycles=25
reports=512
fixture_name=ds5bridge_stage3_test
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
hid_device=
hidraw_node=
hidg_node=
hidg_class=
disconnect_pid=
disconnect_log=
fixture_created=false
module_loaded=false
loaded_udc_core=false
loaded_libcomposite=false
loaded_usb_f_hid=false
expected_usb_descriptor_sha256=71951c43de1b24b2cccce4c88231aa46b20edb336e0658397263835b80c77f47
expected_report_descriptor_sha256=020ffe88b6b45e46ad2faf068c1bbc1fc6147ed525e21fcbaa377280c8799900
report_descriptor='\x06\x00\xff\x09\x01\xa1\x01\x85\x01\x75\x08\x95\x3f\x09\x01\x81\x02\x85\x02\x95\x3f\x09\x02\x91\x02\x85\x05\x95\x28\x09\x05\xb1\x02\x85\x09\x95\x13\x09\x09\xb1\x02\x85\x20\x95\x3f\x09\x20\xb1\x02\xc0'

usage() {
    printf '%s\n' \
        'usage: test-hid.sh --target ID [--output-root DIR] [--helper FILE] [--cycles N] [--reports N]' \
        '' \
        'Runs the fixed Stage 3 bidirectional HID contract on the exact kernel.'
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

    for ((attempt = 0; attempt < 200; attempt++)); do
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

disconnect_helper_ready() {
    [[ -r $disconnect_log ]] && rg -q '^ready$' "$disconnect_log"
}

disconnect_helper_stopped() {
    ! kill -0 "$disconnect_pid" 2>/dev/null
}

stop_disconnect_helper() {
    if [[ -n $disconnect_pid ]]; then
        if kill -0 "$disconnect_pid" 2>/dev/null; then
            sudo kill "$disconnect_pid" 2>/dev/null || true
        fi
        wait "$disconnect_pid" 2>/dev/null || true
        disconnect_pid=
    fi
}

remove_fixture() {
    local failed=false

    [[ $fixture_created == true ]] || return 0
    stop_disconnect_helper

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
    remove_fixture || cleanup_failed=true
    if [[ $module_loaded == true && -d /sys/module/ds5bridge_vhci ]]; then
        sudo rmmod ds5bridge_vhci || cleanup_failed=true
    fi
    module_loaded=false
    if [[ $loaded_usb_f_hid == true && -d /sys/module/usb_f_hid ]]; then
        sudo modprobe --remove usb_f_hid || cleanup_failed=true
    fi
    if [[ $loaded_libcomposite == true && -d /sys/module/libcomposite ]]; then
        sudo modprobe --remove libcomposite || cleanup_failed=true
    fi
    if [[ $loaded_udc_core == true && -d /sys/module/udc_core ]]; then
        sudo modprobe --remove udc-core || cleanup_failed=true
    fi
    [[ -z $disconnect_log ]] || rm -f -- "$disconnect_log"
    if [[ $status -eq 0 && $cleanup_failed == true ]]; then
        printf 'Stage 3 cleanup did not restore the initial module state\n' >&2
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
        --helper)
            helper=${2:-}
            shift 2
            ;;
        --cycles)
            cycles=${2:-}
            shift 2
            ;;
        --reports)
            reports=${2:-}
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
if [[ ! $reports =~ ^[1-9][0-9]*$ ]] || ((reports < 64)); then
    printf -- '--reports must be an integer of at least 64\n' >&2
    exit 2
fi
[[ -x $helper ]] || {
    printf 'Stage 3 helper is missing or not executable: %s\n' "$helper" >&2
    printf 'build it in distrobox: cargo build -p ds5-gadget-hid --bin stage3-hid-test\n' >&2
    exit 2
}

for command in jq modinfo mountpoint od readlink rg sha256sum sudo tr udevadm; do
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
[[ ! -d /sys/module/ds5bridge_vhci ]] || {
    printf 'ds5bridge_vhci is already loaded; refusing to change existing state\n' >&2
    exit 1
}

"$script_dir/verify-artifact.sh" --target "$target_id" --output-root "$output_root"
module="$output_root/$target_id/ds5bridge_vhci.ko"
[[ $(modinfo -F ds5bridge_abi "$module") == 1 ]] || {
    printf 'HID test requires module ABI 1\n' >&2
    exit 1
}
module_stage=$(modinfo -F ds5bridge_stage "$module")
if [[ ! $module_stage =~ ^[0-9]+$ ]] || ((module_stage < 3)); then
    printf 'HID test requires implementation Stage 3 or later\n' >&2
    exit 1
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

sudo insmod "$module"
module_loaded=true
wait_for 'project UDC registration' path_exists "$udc_class"
wait_for 'unbound project UDC' udc_is_detached
assert_attr "$connect_ready" 0 'initial connection gate'
if printf '1\n' | sudo tee "$connect_ready" >/dev/null 2>&1; then
    printf 'connection gate opened without a gadget pullup request\n' >&2
    exit 1
fi
assert_attr "$connect_ready" 0 'rejected unbound connection gate'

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

sudo mkdir "$gadget"
fixture_created=true
sudo mkdir "$gadget/strings/0x409"
sudo mkdir "$config"
sudo mkdir "$config/strings/0x409"
write_attr "$gadget/idVendor" 0x1d6b
write_attr "$gadget/idProduct" 0x0105
write_attr "$gadget/bcdUSB" 0x0200
write_attr "$gadget/bcdDevice" 0x0300
write_attr "$gadget/bDeviceClass" 0
write_attr "$gadget/bDeviceSubClass" 0
write_attr "$gadget/bDeviceProtocol" 0
write_attr "$gadget/bMaxPacketSize0" 64
write_attr "$gadget/max_speed" high-speed
write_attr "$gadget/strings/0x409/manufacturer" 'ds5bridge project'
write_attr "$gadget/strings/0x409/product" 'Stage 3 HID fixture'
write_attr "$gadget/strings/0x409/serialnumber" stage3-fixture
write_attr "$config/MaxPower" 2
write_attr "$config/bmAttributes" 0x80
write_attr "$config/strings/0x409/configuration" 'Stage 3 HID'
sudo mkdir "$function"
write_attr "$function/protocol" 0
write_attr "$function/subclass" 0
write_attr "$function/report_length" 64
write_attr "$function/interval" 4
write_attr "$function/no_out_endpoint" 0
printf '%b' "$report_descriptor" | sudo tee "$function/report_desc" >/dev/null
report_source_hash=$(sha256sum "$function/report_desc" | awk '{print $1}')
[[ $report_source_hash == "$expected_report_descriptor_sha256" ]] || {
    printf 'ConfigFS report descriptor hash mismatch: %s\n' "$report_source_hash" >&2
    exit 1
}
sudo ln -s "$function" "$config/hid.usb0"

find_hidg_node() {
    local class_device
    local wanted

    [[ -r $function/dev ]] || return 1
    wanted=$(< "$function/dev")
    shopt -s nullglob
    for class_device in /sys/class/hidg/hidg*; do
        if [[ -r $class_device/dev && $(< "$class_device/dev") == "$wanted" &&
              -c /dev/${class_device##*/} ]]; then
            hidg_class=$class_device
            hidg_node=/dev/${class_device##*/}
            shopt -u nullglob
            return 0
        fi
    done
    shopt -u nullglob
    return 1
}

find_hid_device() {
    local candidate
    local candidate_real
    local usb_real

    usb_real=$(readlink -f "$usb_device")
    shopt -s nullglob
    for candidate in /sys/bus/hid/devices/0003:1D6B:0105.*; do
        candidate_real=$(readlink -f "$candidate")
        if [[ $candidate_real == "$usb_real/"* && -r $candidate/report_descriptor ]]; then
            hid_device=$candidate
            shopt -u nullglob
            return 0
        fi
    done
    shopt -u nullglob
    return 1
}

find_hidraw_node() {
    local candidate

    [[ -n $hid_device ]] || return 1
    shopt -s nullglob
    for candidate in "$hid_device"/hidraw/hidraw*; do
        if [[ -c /dev/${candidate##*/} ]]; then
            hidraw_node=/dev/${candidate##*/}
            shopt -u nullglob
            return 0
        fi
    done
    shopt -u nullglob
    return 1
}

verify_enumerated_device() {
    local descriptor_hash
    local report_hash

    assert_attr "$usb_device/idVendor" 1d6b 'host idVendor'
    assert_attr "$usb_device/idProduct" 0105 'host idProduct'
    assert_attr "$usb_device/bcdDevice" 0300 'host bcdDevice'
    assert_attr "$usb_device/product" 'Stage 3 HID fixture' 'host product'
    assert_attr "$usb_device/speed" 480 'host speed'
    descriptor_hash=$(sha256sum "$usb_device/descriptors" | awk '{print $1}')
    [[ $descriptor_hash == "$expected_usb_descriptor_sha256" ]] || {
        printf 'host USB descriptor hash mismatch: %s\n' "$descriptor_hash" >&2
        return 1
    }
    hid_device=
    hidraw_node=
    wait_for 'fixture HID device' find_hid_device
    report_hash=$(sha256sum "$hid_device/report_descriptor" | awk '{print $1}')
    [[ $report_hash == "$expected_report_descriptor_sha256" ]] || {
        printf 'host HID report descriptor hash mismatch: %s\n' "$report_hash" >&2
        return 1
    }
    wait_for 'fixture hidraw node' find_hidraw_node
}

bind_fixture() {
    assert_attr "$connect_ready" 0 'closed connection gate'
    write_attr "$gadget/UDC" "$udc_name"
    wait_for 'fixture hidg node' find_hidg_node
    wait_for 'gated project UDC' udc_is_detached
    [[ ! -e $usb_device && ! -L $usb_device ]] || {
        printf 'host USB device appeared before feature reports were preloaded\n' >&2
        return 1
    }
    sudo "$helper" preload --gadget "$hidg_node"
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
    wait_for 'fixture hidg class removal' path_absent "$hidg_class"
    wait_for 'fixture hidg node removal' path_absent "$hidg_node"
    udevadm settle --timeout=5
}

close_host_connection() {
    write_attr "$connect_ready" 0
    assert_attr "$connect_ready" 0 'closed connection gate'
    wait_for 'host USB device removal after gate close' path_absent "$usb_device"
    wait_for 'detached project UDC after gate close' udc_is_detached
    if ! path_exists "$hidg_class" || ! path_exists "$hidg_node"; then
        printf 'gadget HID node disappeared while the composite gadget remained bound\n' >&2
        return 1
    fi
}

reopen_host_connection() {
    write_attr "$connect_ready" 1
    assert_attr "$connect_ready" 1 'reopened connection gate'
    wait_for 'host USB device after gate reopen' path_exists "$usb_device"
    wait_for 'configured project UDC after gate reopen' udc_is_configured
    udevadm settle --timeout=5
    verify_enumerated_device
}

bind_fixture
sudo "$helper" exercise --gadget "$hidg_node" --host "$hidraw_node" --reports "$reports"
close_host_connection
reopen_host_connection
sudo "$helper" exercise --gadget "$hidg_node" --host "$hidraw_node" --reports 64

disconnect_log=$(mktemp -p "${TMPDIR:-/tmp}" ds5bridge-stage3-disconnect.XXXXXX)
# The helper runs as root; the calling user intentionally owns its test log.
# shellcheck disable=SC2024
sudo "$helper" wait-disconnect --gadget "$hidg_node" --timeout-seconds 10 \
    >"$disconnect_log" 2>&1 &
disconnect_pid=$!
wait_for 'blocked gadget reader startup' disconnect_helper_ready
unbind_fixture
wait_for 'blocked gadget reader exit' disconnect_helper_stopped
if ! wait "$disconnect_pid"; then
    printf 'blocked gadget reader failed after unbind:\n' >&2
    cat "$disconnect_log" >&2
    disconnect_pid=
    exit 1
fi
disconnect_pid=
rg -q '^disconnected$' "$disconnect_log" || {
    printf 'blocked gadget reader did not report disconnect\n' >&2
    cat "$disconnect_log" >&2
    exit 1
}

for ((cycle = 2; cycle <= cycles; cycle++)); do
    bind_fixture
    unbind_fixture
done

old_hidg_node=$hidg_node
old_hidg_class=$hidg_class
remove_fixture
wait_for 'fixture hidg class removal' path_absent "$old_hidg_class"
wait_for 'fixture hidg node removal' path_absent "$old_hidg_node"
sudo rmmod ds5bridge_vhci
module_loaded=false

for resource in \
    /sys/module/ds5bridge_vhci "$hcd_device" "$udc_device" \
    "$hcd_driver" "$udc_driver" "$udc_class" \
    "/sys/bus/usb/devices/usb$root_bus" "$gadget"; do
    [[ ! -e $resource && ! -L $resource ]] || {
        printf 'owned resource remained after Stage 3 teardown: %s\n' "$resource" >&2
        exit 1
    }
done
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

printf 'Stage 3 HID passed: feature GET_REPORT, %d full-duplex reports, %d bind/unbind cycles on %s\n' \
    "$reports" "$cycles" "$running_release"
