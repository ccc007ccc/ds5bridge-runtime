#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file="$repo_dir/kernel/targets/targets.json"
output_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$repo_dir/artifacts/kernel"}
helper="$repo_dir/target/debug/stage3-hid-test"
target_id=
seconds=60
cycles=10
recovery=false
system_suspend_seconds=0
confirm_system_suspend=false
test_stage=6
fixture_name=ds5bridge_stage6_test
rejection_fixture_name=ds5bridge_stage6_bandwidth_rejection
gadget_root=/sys/kernel/config/usb_gadget
gadget="$gadget_root/$fixture_name"
config="$gadget/configs/c.1"
audio_function="$gadget/functions/uac2.usb0"
hid_function="$gadget/functions/hid.usb0"
rejection_gadget="$gadget_root/$rejection_fixture_name"
rejection_config="$rejection_gadget/configs/c.1"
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
dummy_hcd_initial=false
usb_device=
root_bus=
gadget_card=
gadget_card_number=
host_card=
host_card_number=
hid_device=
hidraw_node=
hidg_node=
hidg_class=
fixture_created=false
rejection_fixture_created=false
module_loaded=false
loaded_udc_core=false
loaded_libcomposite=false
loaded_u_audio=false
loaded_usb_f_uac2=false
loaded_usb_f_hid=false
loaded_snd_usb_audio=false
audio_services_quiesced=false
temp_dir=
host_capture_pid=
host_playback_pid=
gadget_capture_pid=
gadget_playback_pid=
hid_pid=
monitor_pid=
declare -A initial_sound_cards=()
audio_units=(
    filter-chain.service
    wireplumber.service
    pipewire-pulse.service
    pipewire-pulse.socket
    pipewire.service
    pipewire.socket
)
active_audio_units=()
report_descriptor='\x06\x00\xff\x09\x01\xa1\x01\x85\x01\x75\x08\x95\x3f\x09\x01\x81\x02\x85\x02\x95\x3f\x09\x02\x91\x02\x85\x05\x95\x28\x09\x05\xb1\x02\x85\x09\x95\x13\x09\x09\xb1\x02\x85\x20\x95\x3f\x09\x20\xb1\x02\xc0'
rejection_report_descriptor='\x06\x00\xff\x09\x01\xa1\x01\x75\x08\x96\x00\x0c\x09\x01\x81\x02\xc0'

usage() {
    printf '%s\n' \
        'usage: test-full-duplex.sh --target ID [--output-root DIR] [--helper FILE] [--seconds N] [--cycles N] [--recovery] [--system-suspend-seconds N --confirm-system-suspend]' \
        '' \
        'Runs the fixed Stage 6 UAC2 full-duplex plus HID contract on the exact kernel.' \
        'With --recovery, also runs the Stage 7 process-death and controller-recovery contract.' \
        'System suspend is refused unless --confirm-system-suspend is also present.'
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

process_running() {
    kill -0 "$1" 2>/dev/null
}

process_stopped() {
    ! kill -0 "$1" 2>/dev/null
}

udc_is_configured() {
    [[ -r $udc_class/state && $(< "$udc_class/state") == configured ]]
}

udc_is_detached() {
    [[ -r $udc_class/state && $(< "$udc_class/state") == 'not attached' ]]
}

host_audio_urbs_present() {
    local urbs

    [[ -r $hcd_device/urbs ]] || return 1
    urbs=$(< "$hcd_device/urbs")
    [[ $(rg -c -- '-iso' <<< "$urbs" || true) -ge 2 ]]
}

host_audio_urbs_absent() {
    [[ -r $hcd_device/urbs ]] && ! rg -q -- '-iso' "$hcd_device/urbs"
}

stop_process() {
    local pid=$1
    local attempt

    [[ -n $pid ]] || return 0
    if kill -0 "$pid" 2>/dev/null; then
        kill -TERM "$pid" 2>/dev/null || sudo kill -TERM "$pid" 2>/dev/null || true
        for ((attempt = 0; attempt < 50; attempt++)); do
            kill -0 "$pid" 2>/dev/null || break
            sleep 0.02
        done
        if kill -0 "$pid" 2>/dev/null; then
            kill -KILL "$pid" 2>/dev/null || sudo kill -KILL "$pid" 2>/dev/null || true
        fi
    fi
    wait "$pid" 2>/dev/null || true
}

stop_test_processes() {
    stop_process "$monitor_pid"
    stop_process "$hid_pid"
    stop_process "$gadget_capture_pid"
    stop_process "$gadget_playback_pid"
    stop_process "$host_capture_pid"
    stop_process "$host_playback_pid"
    monitor_pid=
    hid_pid=
    gadget_capture_pid=
    gadget_playback_pid=
    host_capture_pid=
    host_playback_pid=
}

quiesce_audio_services() {
    local unit

    for unit in "${audio_units[@]}"; do
        if systemctl --user is-active --quiet "$unit"; then
            active_audio_units+=("$unit")
        fi
    done
    if ((${#active_audio_units[@]})); then
        audio_services_quiesced=true
        systemctl --user stop "${active_audio_units[@]}"
    fi
}

restore_audio_services() {
    [[ $audio_services_quiesced == true ]] || return 0
    systemctl --user start "${active_audio_units[@]}"
    audio_services_quiesced=false
}

remove_rejection_fixture() {
    local failed=false
    local index

    [[ $rejection_fixture_created == true ]] || return 0

    if [[ -e $rejection_gadget/UDC && -n $(< "$rejection_gadget/UDC") ]]; then
        write_attr "$connect_ready" 0 || failed=true
        write_attr "$rejection_gadget/UDC" '' || failed=true
        wait_for 'bandwidth rejection device removal' \
            path_absent "$usb_device" || failed=true
        wait_for 'detached project UDC after bandwidth rejection' \
            udc_is_detached || failed=true
    fi
    for ((index = 0; index < 3; index++)); do
        [[ ! -L $rejection_config/hid.usb$index ]] ||
            sudo unlink "$rejection_config/hid.usb$index" || failed=true
    done
    for ((index = 0; index < 3; index++)); do
        [[ ! -d $rejection_gadget/functions/hid.usb$index ]] ||
            sudo rmdir "$rejection_gadget/functions/hid.usb$index" || failed=true
    done
    [[ ! -d $rejection_config/strings/0x409 ]] ||
        sudo rmdir "$rejection_config/strings/0x409" || failed=true
    [[ ! -d $rejection_config ]] || sudo rmdir "$rejection_config" || failed=true
    [[ ! -d $rejection_gadget/strings/0x409 ]] ||
        sudo rmdir "$rejection_gadget/strings/0x409" || failed=true
    [[ ! -d $rejection_gadget ]] || sudo rmdir "$rejection_gadget" || failed=true
    if [[ ! -d $rejection_gadget ]]; then
        rejection_fixture_created=false
    else
        failed=true
    fi

    [[ $failed == false ]]
}

remove_fixture() {
    local failed=false

    [[ $fixture_created == true ]] || return 0
    stop_test_processes

    if [[ -e $gadget/UDC && -n $(< "$gadget/UDC") ]]; then
        write_attr "$gadget/UDC" '' || failed=true
        if [[ -n $usb_device ]]; then
            wait_for 'host device removal during cleanup' path_absent "$usb_device" || failed=true
        fi
    fi
    [[ ! -L $config/hid.usb0 ]] || sudo unlink "$config/hid.usb0" || failed=true
    [[ ! -L $config/uac2.usb0 ]] || sudo unlink "$config/uac2.usb0" || failed=true
    [[ ! -d $hid_function ]] || sudo rmdir "$hid_function" || failed=true
    [[ ! -d $audio_function ]] || sudo rmdir "$audio_function" || failed=true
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
    remove_rejection_fixture || cleanup_failed=true
    remove_fixture || cleanup_failed=true
    if [[ $module_loaded == true && -d /sys/module/ds5bridge_vhci ]]; then
        sudo rmmod ds5bridge_vhci || cleanup_failed=true
    fi
    module_loaded=false
    if [[ $loaded_snd_usb_audio == true && -d /sys/module/snd_usb_audio ]]; then
        sudo modprobe --remove snd_usb_audio || cleanup_failed=true
    fi
    if [[ $loaded_usb_f_hid == true && -d /sys/module/usb_f_hid ]]; then
        sudo modprobe --remove usb_f_hid || cleanup_failed=true
    fi
    if [[ $loaded_usb_f_uac2 == true && -d /sys/module/usb_f_uac2 ]]; then
        sudo modprobe --remove usb_f_uac2 || cleanup_failed=true
    fi
    if [[ $loaded_u_audio == true && -d /sys/module/u_audio ]]; then
        sudo modprobe --remove u_audio || cleanup_failed=true
    fi
    if [[ $loaded_libcomposite == true && -d /sys/module/libcomposite ]]; then
        sudo modprobe --remove libcomposite || cleanup_failed=true
    fi
    if [[ $loaded_udc_core == true && -d /sys/module/udc_core ]]; then
        sudo modprobe --remove udc-core || cleanup_failed=true
    fi
    restore_audio_services || cleanup_failed=true
    if [[ -n $temp_dir && -d $temp_dir ]]; then
        if [[ $status -eq 0 && $cleanup_failed == false ]]; then
            rm -rf -- "$temp_dir"
        else
            printf 'Stage %d test data retained at %s\n' "$test_stage" "$temp_dir" >&2
        fi
    fi
    if [[ $status -eq 0 && $cleanup_failed == true ]]; then
        printf 'Stage %d cleanup did not restore the initial module state\n' "$test_stage" >&2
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
        --seconds)
            seconds=${2:-}
            shift 2
            ;;
        --cycles)
            cycles=${2:-}
            shift 2
            ;;
        --recovery)
            recovery=true
            test_stage=7
            shift
            ;;
        --system-suspend-seconds)
            system_suspend_seconds=${2:-}
            recovery=true
            test_stage=7
            shift 2
            ;;
        --confirm-system-suspend)
            confirm_system_suspend=true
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
[[ $seconds =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--seconds must be a positive integer\n' >&2
    exit 2
}
[[ $cycles =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--cycles must be a positive integer\n' >&2
    exit 2
}
[[ $system_suspend_seconds =~ ^[0-9]+$ ]] || {
    printf -- '--system-suspend-seconds must be a non-negative integer\n' >&2
    exit 2
}
if ((system_suspend_seconds > 0)) && [[ $confirm_system_suspend != true ]]; then
    printf -- 'refusing to suspend this system without --confirm-system-suspend\n' >&2
    exit 2
fi
if ((system_suspend_seconds == 0)) && [[ $confirm_system_suspend == true ]]; then
    printf -- '--confirm-system-suspend requires --system-suspend-seconds N with N > 0\n' >&2
    exit 2
fi
[[ -x $helper ]] || {
    printf 'Stage 6 helper is missing or not executable: %s\n' "$helper" >&2
    printf 'build it in distrobox: cargo build -p ds5-gadget-hid --bin stage3-hid-test\n' >&2
    exit 2
}

for command in aplay arecord awk cmp date dd jq lsusb modinfo mountpoint \
    od openssl perl readlink rg sha256sum sudo systemctl timeout tr udevadm wc; do
    command -v "$command" >/dev/null || {
        printf 'required command not found: %s\n' "$command" >&2
        exit 2
    }
done
if ((system_suspend_seconds > 0)); then
    command -v rtcwake >/dev/null || {
        printf 'required command not found: rtcwake\n' >&2
        exit 2
    }
fi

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
    printf 'full-duplex test requires module ABI 1\n' >&2
    exit 1
}
module_stage=$(modinfo -F ds5bridge_stage "$module")
if [[ ! $module_stage =~ ^[0-9]+$ ]] || ((module_stage < test_stage)); then
    printf 'test requires implementation Stage %d or later, artifact is Stage %s\n' \
        "$test_stage" "$module_stage" >&2
    exit 1
fi

sudo -v
if [[ -d /sys/module/dummy_hcd ]]; then
    dummy_hcd_initial=true
fi
if [[ ! -d /sys/module/udc_core ]]; then
    sudo modprobe udc-core
    loaded_udc_core=true
fi
if [[ ! -d /sys/module/libcomposite ]]; then
    sudo modprobe libcomposite
    loaded_libcomposite=true
fi
if [[ ! -d /sys/module/u_audio ]]; then
    loaded_u_audio=true
fi
if [[ ! -d /sys/module/usb_f_uac2 ]]; then
    sudo modprobe usb_f_uac2
    loaded_usb_f_uac2=true
fi
if [[ ! -d /sys/module/usb_f_hid ]]; then
    sudo modprobe usb_f_hid
    loaded_usb_f_hid=true
fi
if [[ ! -d /sys/module/snd_usb_audio ]]; then
    sudo modprobe snd-usb-audio
    loaded_snd_usb_audio=true
fi
[[ -d $gadget_root ]] || {
    printf 'ConfigFS usb_gadget subsystem is unavailable at %s\n' "$gadget_root" >&2
    exit 1
}
[[ ! -e $gadget && ! -L $gadget ]] || {
    printf 'fixture already exists; refusing ownership conflict: %s\n' "$gadget" >&2
    exit 1
}
[[ ! -e $rejection_gadget && ! -L $rejection_gadget ]] || {
    printf 'fixture already exists; refusing ownership conflict: %s\n' \
        "$rejection_gadget" >&2
    exit 1
}
if [[ -d $protected_probe ]]; then
    protected_probe_present=true
    protected_probe_udc=$(< "$protected_probe/UDC")
fi

quiesce_audio_services

shopt -s nullglob
for card in /sys/class/sound/card[0-9]*; do
    initial_sound_cards[$(readlink -f "$card")]=1
done
shopt -u nullglob

temp_dir=$(mktemp -d -p "${TMPDIR:-/tmp}" "ds5bridge-stage${test_stage}.XXXXXX")

sudo insmod "$module"
module_loaded=true
wait_for 'project UDC registration' path_exists "$udc_class"
wait_for 'unbound project UDC' udc_is_detached
assert_attr "$connect_ready" 0 'initial connection gate'

find_project_root() {
    local candidate
    local candidate_name
    local -a roots=()

    shopt -s nullglob
    for candidate in "$hcd_device"/usb*; do
        candidate_name=${candidate##*/}
        if [[ -d $candidate && $candidate_name =~ ^usb[0-9]+$ ]]; then
            roots+=("$candidate")
        fi
    done
    shopt -u nullglob
    ((${#roots[@]} == 1)) || return 1
    root_bus=${roots[0]##*/usb}
    usb_device="/sys/bus/usb/devices/$root_bus-1"
}

wait_for 'project root bus' find_project_root

run_bandwidth_rejection() {
    local after
    local attempt
    local before
    local expected
    local function
    local index
    local rejection_seen=false

    assert_attr "$connect_ready" 0 \
        'closed connection gate before bandwidth rejection'
    assert_attr "$hcd_device/bandwidth_rejections" 0 \
        'initial bandwidth rejection count'
    before=$(< "$hcd_device/bandwidth_rejections")
    expected=$((before + 1))

    sudo mkdir "$rejection_gadget"
    rejection_fixture_created=true
    sudo mkdir "$rejection_gadget/strings/0x409"
    sudo mkdir "$rejection_config"
    sudo mkdir "$rejection_config/strings/0x409"
    write_attr "$rejection_gadget/idVendor" 0x1d6b
    write_attr "$rejection_gadget/idProduct" 0x0109
    write_attr "$rejection_gadget/bcdUSB" 0x0200
    write_attr "$rejection_gadget/bcdDevice" 0x0600
    write_attr "$rejection_gadget/bMaxPacketSize0" 64
    write_attr "$rejection_gadget/max_speed" high-speed
    write_attr "$rejection_gadget/strings/0x409/manufacturer" 'ds5bridge project'
    write_attr "$rejection_gadget/strings/0x409/product" \
        'Stage 6 bandwidth rejection fixture'
    write_attr "$rejection_gadget/strings/0x409/serialnumber" \
        stage6-bandwidth-rejection
    write_attr "$rejection_config/MaxPower" 2
    write_attr "$rejection_config/bmAttributes" 0x80
    write_attr "$rejection_config/strings/0x409/configuration" \
        'Stage 6 bandwidth rejection'

    for ((index = 0; index < 3; index++)); do
        function="$rejection_gadget/functions/hid.usb$index"
        sudo mkdir "$function"
        write_attr "$function/protocol" 0
        write_attr "$function/subclass" 0
        # 0x0c00 encodes 1024 bytes with two HS transactions per microframe.
        write_attr "$function/report_length" 3072
        write_attr "$function/interval" 1
        write_attr "$function/no_out_endpoint" 1
        printf '%b' "$rejection_report_descriptor" |
            sudo tee "$function/report_desc" >/dev/null
        sudo ln -s "$function" "$rejection_config/hid.usb$index"
    done

    write_attr "$rejection_gadget/UDC" "$udc_name"
    wait_for 'gated bandwidth rejection fixture' udc_is_detached
    write_attr "$connect_ready" 1
    wait_for 'bandwidth rejection USB device' path_exists "$usb_device"
    assert_attr "$usb_device/idVendor" 1d6b 'bandwidth rejection host idVendor'
    assert_attr "$usb_device/idProduct" 0109 'bandwidth rejection host idProduct'

    for ((attempt = 0; attempt < 40; attempt++)); do
        if udc_is_configured; then
            printf 'over-budget periodic configuration unexpectedly reached configured\n' >&2
            return 1
        fi
        after=$(< "$hcd_device/bandwidth_rejections")
        if ((after > expected)); then
            printf 'bandwidth rejection count exceeded %d: found %s\n' \
                "$expected" "$after" >&2
            return 1
        fi
        [[ $after == "$expected" ]] && rejection_seen=true
        sleep 0.05
    done
    [[ $rejection_seen == true ]] || {
        printf 'bandwidth rejection count did not increment from %s\n' "$before" >&2
        return 1
    }

    remove_rejection_fixture
    assert_attr "$connect_ready" 0 'connection gate after bandwidth rejection'
    printf 'over-budget periodic configuration rejected exactly once\n'
}

run_bandwidth_rejection

sudo mkdir "$gadget"
fixture_created=true
sudo mkdir "$gadget/strings/0x409"
sudo mkdir "$config"
sudo mkdir "$config/strings/0x409"
write_attr "$gadget/idVendor" 0x1d6b
write_attr "$gadget/idProduct" 0x0108
write_attr "$gadget/bcdUSB" 0x0200
write_attr "$gadget/bcdDevice" 0x0600
write_attr "$gadget/bDeviceClass" 0
write_attr "$gadget/bDeviceSubClass" 0
write_attr "$gadget/bDeviceProtocol" 0
write_attr "$gadget/bMaxPacketSize0" 64
write_attr "$gadget/max_speed" high-speed
write_attr "$gadget/strings/0x409/manufacturer" 'ds5bridge project'
write_attr "$gadget/strings/0x409/product" 'Stage 6 full-duplex fixture'
write_attr "$gadget/strings/0x409/serialnumber" stage6-fixture
write_attr "$config/MaxPower" 2
write_attr "$config/bmAttributes" 0x80
write_attr "$config/strings/0x409/configuration" 'Stage 6 full duplex'

sudo mkdir "$audio_function"
write_attr "$audio_function/p_chmask" 0x3
write_attr "$audio_function/p_srate" 48000
write_attr "$audio_function/p_ssize" 2
write_attr "$audio_function/p_hs_bint" 4
write_attr "$audio_function/p_mute_present" 0
write_attr "$audio_function/p_volume_present" 0
write_attr "$audio_function/c_chmask" 0x33
write_attr "$audio_function/c_srate" 48000
write_attr "$audio_function/c_ssize" 2
write_attr "$audio_function/c_hs_bint" 4
write_attr "$audio_function/c_sync" adaptive
write_attr "$audio_function/c_mute_present" 0
write_attr "$audio_function/c_volume_present" 0
write_attr "$audio_function/req_number" 8

sudo mkdir "$hid_function"
write_attr "$hid_function/protocol" 0
write_attr "$hid_function/subclass" 0
write_attr "$hid_function/report_length" 64
write_attr "$hid_function/interval" 4
write_attr "$hid_function/no_out_endpoint" 0
printf '%b' "$report_descriptor" | sudo tee "$hid_function/report_desc" >/dev/null

sudo ln -s "$audio_function" "$config/uac2.usb0"
sudo ln -s "$hid_function" "$config/hid.usb0"

find_gadget_card() {
    local candidate
    local candidate_real

    shopt -s nullglob
    for candidate in /sys/class/sound/card[0-9]*; do
        candidate_real=$(readlink -f "$candidate")
        if [[ -z ${initial_sound_cards[$candidate_real]+present} &&
              -r $candidate/id && $(< "$candidate/id") == UAC2Gadget ]]; then
            gadget_card=$candidate
            gadget_card_number=${candidate##*/card}
            shopt -u nullglob
            [[ -c /dev/snd/pcmC${gadget_card_number}D0p &&
               -c /dev/snd/pcmC${gadget_card_number}D0c ]]
            return
        fi
    done
    shopt -u nullglob
    return 1
}

find_host_card() {
    local candidate
    local candidate_real
    local usb_real

    usb_real=$(readlink -f "$usb_device")
    shopt -s nullglob
    for candidate in /sys/class/sound/card[0-9]*; do
        candidate_real=$(readlink -f "$candidate")
        if [[ $candidate_real == "$usb_real/"* ]]; then
            host_card=$candidate
            host_card_number=${candidate##*/card}
            shopt -u nullglob
            [[ -c /dev/snd/pcmC${host_card_number}D0p &&
               -c /dev/snd/pcmC${host_card_number}D0c ]]
            return
        fi
    done
    shopt -u nullglob
    return 1
}

find_hidg_node() {
    local class_device
    local wanted

    [[ -r $hid_function/dev ]] || return 1
    wanted=$(< "$hid_function/dev")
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
    for candidate in /sys/bus/hid/devices/0003:1D6B:0108.*; do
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
    local descriptor_log="$temp_dir/lsusb-${1}.txt"
    local devnum
    local interval_count
    local interrupt_count
    local isoc_count
    local out_count
    local in_count

    assert_attr "$usb_device/idVendor" 1d6b 'host idVendor'
    assert_attr "$usb_device/idProduct" 0108 'host idProduct'
    assert_attr "$usb_device/bcdDevice" 0600 'host bcdDevice'
    assert_attr "$usb_device/product" 'Stage 6 full-duplex fixture' 'host product'
    assert_attr "$usb_device/speed" 480 'host speed'
    devnum=$(< "$usb_device/devnum")
    lsusb -v -s "$root_bus:$devnum" >"$descriptor_log" 2>&1
    rg -q 'bNrChannels[[:space:]]+4$' "$descriptor_log"
    rg -q 'bNrChannels[[:space:]]+2$' "$descriptor_log"
    rg -q 'Synch Type[[:space:]]+Adaptive$' "$descriptor_log"
    rg -q 'Synch Type[[:space:]]+Asynchronous$' "$descriptor_log"
    rg -q 'wMaxPacketSize[[:space:]]+0x0188[[:space:]]+1x 392 bytes$' "$descriptor_log"
    rg -q 'wMaxPacketSize[[:space:]]+0x00c4[[:space:]]+1x 196 bytes$' "$descriptor_log"
    interval_count=$(rg -c 'bInterval[[:space:]]+4$' "$descriptor_log")
    interrupt_count=$(rg -c 'Transfer Type[[:space:]]+Interrupt$' "$descriptor_log")
    isoc_count=$(rg -c 'Transfer Type[[:space:]]+Isochronous$' "$descriptor_log")
    out_count=$(rg -c 'bEndpointAddress.* EP [0-9]+ OUT$' "$descriptor_log")
    in_count=$(rg -c 'bEndpointAddress.* EP [0-9]+ IN$' "$descriptor_log")
    [[ $interval_count == 4 && $interrupt_count == 2 && $isoc_count == 2 &&
       $out_count == 2 && $in_count == 2 ]] || {
        printf 'fixture topology mismatch: interval=%s interrupt=%s iso=%s OUT=%s IN=%s\n' \
            "$interval_count" "$interrupt_count" "$isoc_count" "$out_count" "$in_count" >&2
        return 1
    }

    host_card=
    hid_device=
    hidraw_node=
    wait_for 'host USB ALSA card' find_host_card
    wait_for 'fixture HID device' find_hid_device
    wait_for 'fixture hidraw node' find_hidraw_node
}

bind_fixture() {
    local cycle=$1

    assert_attr "$connect_ready" 0 'closed connection gate'
    write_attr "$gadget/UDC" "$udc_name"
    wait_for 'gadget UAC2 ALSA card' find_gadget_card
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
    verify_enumerated_device "$cycle"
}

unbind_fixture() {
    local old_gadget_card=$gadget_card
    local old_hidg_class=$hidg_class
    local old_host_card=$host_card

    stop_test_processes
    write_attr "$gadget/UDC" ''
    assert_attr "$connect_ready" 0 'reset connection gate'
    wait_for 'host USB device removal' path_absent "$usb_device"
    [[ -z $old_host_card ]] || wait_for 'host ALSA card removal' path_absent "$old_host_card"
    [[ -z $old_gadget_card ]] || wait_for 'gadget ALSA card removal' path_absent "$old_gadget_card"
    [[ -z $old_hidg_class ]] || wait_for 'gadget HID removal' path_absent "$old_hidg_class"
    wait_for 'detached project UDC' udc_is_detached
    udevadm settle --timeout=5
    gadget_card=
    gadget_card_number=
    host_card=
    host_card_number=
    hid_device=
    hidraw_node=
    hidg_node=
    hidg_class=
}

close_host_connection() {
    local old_host_card=$host_card

    write_attr "$connect_ready" 0
    assert_attr "$connect_ready" 0 'closed connection gate'
    wait_for 'host USB removal after gate close' path_absent "$usb_device"
    wait_for 'host ALSA removal after gate close' path_absent "$old_host_card"
    wait_for 'detached project UDC after gate close' udc_is_detached
    path_exists "$gadget_card" || {
        printf 'gadget ALSA card disappeared while functions remained bound\n' >&2
        return 1
    }
    path_exists "$hidg_class" || {
        printf 'gadget HID node disappeared while functions remained bound\n' >&2
        return 1
    }
    host_card=
    host_card_number=
    hid_device=
    hidraw_node=
}

reopen_host_connection() {
    local cycle=$1

    write_attr "$connect_ready" 1
    wait_for 'host USB device after gate reopen' path_exists "$usb_device"
    wait_for 'configured project UDC after gate reopen' udc_is_configured
    udevadm settle --timeout=5
    verify_enumerated_device "$cycle-reopen"
}

make_pattern() {
    local output=$1
    local frame_count=$2
    local channels=$3
    local iv=$4
    local packet_bytes=$((48 * channels * 2))
    local byte_count=$((frame_count * channels * 2))
    local packet_count=$((byte_count / packet_bytes))

    ((byte_count % packet_bytes == 0)) || {
        printf 'pattern length is not an integral audio packet: %d\n' "$byte_count" >&2
        return 1
    }
    dd if=/dev/zero bs="$packet_bytes" count="$packet_count" status=none |
        openssl enc -aes-256-ctr -nosalt \
        -K 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f \
        -iv "$iv" >"$output"
}

find_capture_in_source() {
    perl -e '
        use strict;
        use warnings;
        local $/;
        open my $source_fh, "<:raw", $ARGV[0] or die "$ARGV[0]: $!\n";
        open my $capture_fh, "<:raw", $ARGV[1] or die "$ARGV[1]: $!\n";
        my $source = <$source_fh>;
        my $capture = <$capture_fh>;
        die "capture is too short to locate\n" if length($capture) < 64;
        my $prefix = substr($capture, 0, 64);
        my $offset = index($source, $prefix);
        die "capture prefix is absent from source\n" if $offset < 0;
        die "capture prefix is not unique\n"
            if index($source, $prefix, $offset + 1) >= 0;
        print $offset;
    ' "$1" "$2"
}

find_source_in_capture() {
    perl -e '
        use strict;
        use warnings;
        local $/;
        open my $source_fh, "<:raw", $ARGV[0] or die "$ARGV[0]: $!\n";
        open my $capture_fh, "<:raw", $ARGV[1] or die "$ARGV[1]: $!\n";
        my $source = <$source_fh>;
        my $capture = <$capture_fh>;
        die "source is too short to locate\n" if length($source) < 64;
        my $prefix = substr($source, 0, 64);
        my $offset = index($capture, $prefix);
        die "source prefix is absent from capture\n" if $offset < 0;
        die "source prefix is not unique\n"
            if index($capture, $prefix, $offset + 1) >= 0;
        print $offset;
    ' "$1" "$2"
}

start_urb_monitor() {
    local stop_file="$temp_dir/urb-monitor.stop"
    local result="$temp_dir/urb-monitor.result"

    rm -f -- "$stop_file" "$result"
    (
        max=0
        while [[ ! -e $stop_file ]]; do
            count=$(wc -l <"$hcd_device/urbs")
            ((count <= 128)) || {
                printf 'host URB queue exceeded bound: %d\n' "$count" >&2
                exit 1
            }
            ((count > max)) && max=$count
            sleep 0.02
        done
        printf '%d\n' "$max" >"$result"
    ) &
    monitor_pid=$!
}

stop_urb_monitor() {
    local stop_file="$temp_dir/urb-monitor.stop"
    local result="$temp_dir/urb-monitor.result"

    : >"$stop_file"
    if ! wait "$monitor_pid"; then
        monitor_pid=
        return 1
    fi
    monitor_pid=
    printf 'maximum concurrent host URBs: %s\n' "$(< "$result")"
}

wait_logged_process() {
    local pid=$1
    local label=$2
    local log=$3

    if ! wait "$pid"; then
        printf '%s failed:\n' "$label" >&2
        cat "$log" >&2
        return 1
    fi
}

run_full_duplex() {
    local verify_frames=$((seconds * 48000))
    local out_capture_bytes=$((verify_frames * 8))
    local in_verify_bytes=$((verify_frames * 4))
    local long_frames=$(((seconds + 4) * 48000))
    local in_source_frames=$(((seconds + 2) * 48000))
    local report_count=$(((seconds + 3) * 1000))
    local timeout_seconds=$((seconds + 25))
    local out_source="$temp_dir/out-source.raw"
    local out_capture="$temp_dir/out-capture.raw"
    local in_source="$temp_dir/in-source.raw"
    local in_capture="$temp_dir/in-capture.raw"
    local out_offset
    local in_offset
    local out_hash
    local in_hash
    local started_ns
    local elapsed_ms

    make_pattern "$out_source" "$long_frames" 4 202122232425262728292a2b2c2d2e2f
    make_pattern "$in_source" "$in_source_frames" 2 303132333435363738393a3b3c3d3e3f

    timeout --signal=TERM "${timeout_seconds}s" \
        arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -s "$long_frames" "$in_capture" \
        >"$temp_dir/full-host-capture.log" 2>&1 &
    host_capture_pid=$!
    timeout --signal=TERM "${timeout_seconds}s" \
        aplay -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 "$out_source" \
        >"$temp_dir/full-host-playback.log" 2>&1 &
    host_playback_pid=$!
    wait_for 'host full-duplex audio processes' process_running "$host_capture_pid"
    wait_for 'host playback process' process_running "$host_playback_pid"
    wait_for 'both host ISO directions' host_audio_urbs_present

    # Only device access needs root; the log remains user-owned.
    # shellcheck disable=SC2024
    sudo "$helper" exercise --gadget "$hidg_node" --host "$hidraw_node" \
        --reports "$report_count" >"$temp_dir/full-hid.log" 2>&1 &
    hid_pid=$!
    timeout --signal=TERM "${timeout_seconds}s" \
        arecord -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -s "$verify_frames" "$out_capture" \
        >"$temp_dir/full-gadget-capture.log" 2>&1 &
    gadget_capture_pid=$!
    timeout --signal=TERM "${timeout_seconds}s" \
        aplay -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 "$in_source" \
        >"$temp_dir/full-gadget-playback.log" 2>&1 &
    gadget_playback_pid=$!

    wait_for 'HID exercise process' process_running "$hid_pid"
    wait_for 'gadget capture process' process_running "$gadget_capture_pid"
    wait_for 'gadget playback process' process_running "$gadget_playback_pid"
    start_urb_monitor
    started_ns=$(date +%s%N)

    wait_logged_process "$gadget_capture_pid" 'gadget capture' "$temp_dir/full-gadget-capture.log"
    gadget_capture_pid=
    wait_logged_process "$gadget_playback_pid" 'gadget playback' "$temp_dir/full-gadget-playback.log"
    gadget_playback_pid=
    wait_logged_process "$host_playback_pid" 'host playback' "$temp_dir/full-host-playback.log"
    host_playback_pid=
    wait_logged_process "$host_capture_pid" 'host capture' "$temp_dir/full-host-capture.log"
    host_capture_pid=
    wait_logged_process "$hid_pid" 'HID full-duplex exercise' "$temp_dir/full-hid.log"
    hid_pid=
    elapsed_ms=$((( $(date +%s%N) - started_ns ) / 1000000))
    stop_urb_monitor
    cat "$temp_dir/full-hid.log"

    [[ $(wc -c <"$out_capture") == "$out_capture_bytes" ]]
    out_offset=$(find_capture_in_source "$out_source" "$out_capture")
    ((out_offset % 384 == 0)) || {
        printf 'ISO OUT capture starts inside a USB packet: %d\n' "$out_offset" >&2
        return 1
    }
    cmp -i "$out_offset":0 -n "$out_capture_bytes" -- "$out_source" "$out_capture"
    out_hash=$(sha256sum "$out_capture" | awk '{print $1}')

    in_offset=$(find_source_in_capture "$in_source" "$in_capture")
    ((in_offset % 192 == 0)) || {
        printf 'ISO IN source starts inside a USB packet: %d\n' "$in_offset" >&2
        return 1
    }
    ((in_offset + in_verify_bytes <= $(wc -c <"$in_capture")))
    cmp -i "0:$in_offset" -n "$in_verify_bytes" -- "$in_source" "$in_capture"
    in_hash=$(dd if="$in_source" bs=1M count="$in_verify_bytes" \
        iflag=count_bytes status=none | sha256sum | awk '{print $1}')

    if ((elapsed_ms < seconds * 700 || elapsed_ms > (seconds + 10) * 1000)); then
        printf 'full-duplex timing outside bound: %d ms for %d verified seconds\n' \
            "$elapsed_ms" "$seconds" >&2
        return 1
    fi
    wait_for 'audio URB retirement after full duplex' host_audio_urbs_absent
    printf 'exact combined transport: OUT=%d bytes sha256=%s, IN=%d bytes sha256=%s, %d HID reports, %d ms\n' \
        "$out_capture_bytes" "$out_hash" "$in_verify_bytes" "$in_hash" \
        "$report_count" "$elapsed_ms"
}

run_cancellation_isolation() {
    local hid_log="$temp_dir/cancel-hid.log"

    arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 30 /dev/null >"$temp_dir/cancel-host-capture.log" 2>&1 &
    host_capture_pid=$!
    aplay -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 30 /dev/zero >"$temp_dir/cancel-host-playback.log" 2>&1 &
    host_playback_pid=$!
    arecord -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 30 /dev/null >"$temp_dir/cancel-gadget-capture.log" 2>&1 &
    gadget_capture_pid=$!
    aplay -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 30 /dev/zero >"$temp_dir/cancel-gadget-playback.log" 2>&1 &
    gadget_playback_pid=$!
    # Only device access needs root; the log remains user-owned.
    # shellcheck disable=SC2024
    sudo "$helper" exercise --gadget "$hidg_node" --host "$hidraw_node" --reports 3000 \
        >"$hid_log" 2>&1 &
    hid_pid=$!

    wait_for 'cancellation full-duplex ISO URBs' host_audio_urbs_present
    sleep 0.3
    stop_process "$host_playback_pid"
    host_playback_pid=
    process_running "$host_capture_pid"
    process_running "$gadget_playback_pid"
    process_running "$hid_pid"
    sleep 0.2
    stop_process "$host_capture_pid"
    host_capture_pid=
    process_running "$hid_pid"
    stop_process "$gadget_capture_pid"
    stop_process "$gadget_playback_pid"
    gadget_capture_pid=
    gadget_playback_pid=
    wait_logged_process "$hid_pid" 'HID during audio cancellation' "$hid_log"
    hid_pid=
    cat "$hid_log"
    wait_for 'audio URB retirement after cancellation' host_audio_urbs_absent
}

run_short_smoke() {
    local tag=$1
    local hid_log="$temp_dir/smoke-${tag}-hid.log"

    arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 1 /dev/null >"$temp_dir/smoke-${tag}-capture.log" 2>&1 &
    host_capture_pid=$!
    aplay -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 1 /dev/zero >"$temp_dir/smoke-${tag}-playback.log" 2>&1 &
    host_playback_pid=$!
    # Only device access needs root; the log remains user-owned.
    # shellcheck disable=SC2024
    sudo "$helper" exercise --gadget "$hidg_node" --host "$hidraw_node" --reports 64 \
        >"$hid_log" 2>&1 &
    hid_pid=$!
    wait_logged_process "$host_capture_pid" 'short host capture' "$temp_dir/smoke-${tag}-capture.log"
    host_capture_pid=
    wait_logged_process "$host_playback_pid" 'short host playback' "$temp_dir/smoke-${tag}-playback.log"
    host_playback_pid=
    wait_logged_process "$hid_pid" 'short HID exercise' "$hid_log"
    hid_pid=
    wait_for 'short-smoke audio URB retirement' host_audio_urbs_absent
}

run_disconnect() {
    local old_host_capture
    local old_host_playback

    arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 30 /dev/null >"$temp_dir/disconnect-host-capture.log" 2>&1 &
    host_capture_pid=$!
    old_host_capture=$host_capture_pid
    aplay -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 30 /dev/zero >"$temp_dir/disconnect-host-playback.log" 2>&1 &
    host_playback_pid=$!
    old_host_playback=$host_playback_pid
    arecord -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 30 /dev/null >"$temp_dir/disconnect-gadget-capture.log" 2>&1 &
    gadget_capture_pid=$!
    aplay -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 30 /dev/zero >"$temp_dir/disconnect-gadget-playback.log" 2>&1 &
    gadget_playback_pid=$!
    wait_for 'disconnect full-duplex ISO URBs' host_audio_urbs_present
    close_host_connection
    wait_for 'host capture exit after disconnect' process_stopped "$old_host_capture"
    wait_for 'host playback exit after disconnect' process_stopped "$old_host_playback"
    wait "$old_host_capture" 2>/dev/null || true
    wait "$old_host_playback" 2>/dev/null || true
    host_capture_pid=
    host_playback_pid=
    stop_process "$gadget_capture_pid"
    stop_process "$gadget_playback_pid"
    gadget_capture_pid=
    gadget_playback_pid=

    reopen_host_connection disconnect
    run_short_smoke reconnect
}

wait_expected_process_exit() {
    local pid=$1
    local label=$2

    wait_for "$label exit" process_stopped "$pid"
    wait "$pid" 2>/dev/null || true
}

kill_process_abruptly() {
    local pid=$1
    local label=$2

    kill -KILL "$pid"
    wait_expected_process_exit "$pid" "$label"
}

run_userspace_death_recovery() {
    local dead_gadget_capture
    local dead_gadget_playback
    local dead_hid

    arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 15 /dev/null \
        >"$temp_dir/death-host-capture.log" 2>&1 &
    host_capture_pid=$!
    aplay -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 15 /dev/zero \
        >"$temp_dir/death-host-playback.log" 2>&1 &
    host_playback_pid=$!
    arecord -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 15 /dev/null \
        >"$temp_dir/death-gadget-capture.log" 2>&1 &
    gadget_capture_pid=$!
    aplay -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 15 /dev/zero \
        >"$temp_dir/death-gadget-playback.log" 2>&1 &
    gadget_playback_pid=$!
    # timeout owns and kills the privileged HID helper process, not just sudo.
    # The caller deliberately owns the log; sudo applies only to the HID node.
    # shellcheck disable=SC2024
    sudo timeout --foreground --signal=KILL 1s \
        "$helper" exercise --gadget "$hidg_node" --host "$hidraw_node" \
        --reports 30000 >"$temp_dir/death-hid.log" 2>&1 &
    hid_pid=$!

    wait_for 'process-death full-duplex ISO URBs' host_audio_urbs_present
    wait_for 'process-death HID helper' process_running "$hid_pid"
    start_urb_monitor
    dead_gadget_capture=$gadget_capture_pid
    dead_gadget_playback=$gadget_playback_pid
    dead_hid=$hid_pid
    kill_process_abruptly "$dead_gadget_capture" 'killed gadget capture'
    kill_process_abruptly "$dead_gadget_playback" 'killed gadget playback'
    gadget_capture_pid=
    gadget_playback_pid=
    wait_expected_process_exit "$dead_hid" 'timed-out HID helper'
    hid_pid=

    process_running "$host_capture_pid"
    process_running "$host_playback_pid"
    udc_is_configured
    path_exists "$usb_device"
    # The caller deliberately owns the log; sudo applies only to the HID node.
    # shellcheck disable=SC2024
    sudo "$helper" drain-output --gadget "$hidg_node" --idle-milliseconds 100 \
        >"$temp_dir/drain-hid.log" 2>&1
    cat "$temp_dir/drain-hid.log"

    timeout --signal=TERM 5s \
        arecord -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 1 /dev/null \
        >"$temp_dir/restart-gadget-capture.log" 2>&1 &
    gadget_capture_pid=$!
    timeout --signal=TERM 5s \
        aplay -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 1 /dev/zero \
        >"$temp_dir/restart-gadget-playback.log" 2>&1 &
    gadget_playback_pid=$!
    # The caller deliberately owns the log; sudo applies only to the HID node.
    # shellcheck disable=SC2024
    sudo "$helper" exercise --gadget "$hidg_node" --host "$hidraw_node" \
        --reports 256 >"$temp_dir/restart-hid.log" 2>&1 &
    hid_pid=$!

    wait_logged_process "$gadget_capture_pid" 'restarted gadget capture' \
        "$temp_dir/restart-gadget-capture.log"
    gadget_capture_pid=
    wait_logged_process "$gadget_playback_pid" 'restarted gadget playback' \
        "$temp_dir/restart-gadget-playback.log"
    gadget_playback_pid=
    wait_logged_process "$hid_pid" 'restarted HID transport' \
        "$temp_dir/restart-hid.log"
    hid_pid=
    process_running "$host_capture_pid"
    process_running "$host_playback_pid"
    stop_urb_monitor
    stop_process "$host_capture_pid"
    stop_process "$host_playback_pid"
    host_capture_pid=
    host_playback_pid=
    wait_for 'audio URB retirement after process recovery' host_audio_urbs_absent
    printf 'gadget PCM and HID processes recovered after forced death\n'
}

run_active_unbind_recovery() {
    local old_gadget_card=$gadget_card
    local old_hidg_class=$hidg_class
    local old_host_card=$host_card
    local old_host_capture
    local old_host_playback
    local old_gadget_capture
    local old_gadget_playback
    local old_hid

    arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 15 /dev/null \
        >"$temp_dir/unbind-host-capture.log" 2>&1 &
    host_capture_pid=$!
    old_host_capture=$host_capture_pid
    aplay -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 15 /dev/zero \
        >"$temp_dir/unbind-host-playback.log" 2>&1 &
    host_playback_pid=$!
    old_host_playback=$host_playback_pid
    arecord -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 4 -r 48000 -d 15 /dev/null \
        >"$temp_dir/unbind-gadget-capture.log" 2>&1 &
    gadget_capture_pid=$!
    old_gadget_capture=$gadget_capture_pid
    aplay -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 15 /dev/zero \
        >"$temp_dir/unbind-gadget-playback.log" 2>&1 &
    gadget_playback_pid=$!
    old_gadget_playback=$gadget_playback_pid
    # The caller deliberately owns the log; sudo applies only to the HID node.
    # shellcheck disable=SC2024
    sudo "$helper" exercise --gadget "$hidg_node" --host "$hidraw_node" \
        --reports 30000 >"$temp_dir/unbind-hid.log" 2>&1 &
    hid_pid=$!
    old_hid=$hid_pid

    wait_for 'active-unbind full-duplex ISO URBs' host_audio_urbs_present
    write_attr "$gadget/UDC" ''
    assert_attr "$connect_ready" 0 'connection gate after active unbind'
    wait_for 'host USB removal after active unbind' path_absent "$usb_device"
    wait_for 'host ALSA removal after active unbind' path_absent "$old_host_card"
    wait_for 'gadget ALSA removal after active unbind' path_absent "$old_gadget_card"
    wait_for 'gadget HID removal after active unbind' path_absent "$old_hidg_class"
    wait_for 'detached UDC after active unbind' udc_is_detached
    wait_expected_process_exit "$old_host_capture" 'host capture after active unbind'
    wait_expected_process_exit "$old_host_playback" 'host playback after active unbind'
    wait_expected_process_exit "$old_gadget_capture" 'gadget capture after active unbind'
    wait_expected_process_exit "$old_gadget_playback" 'gadget playback after active unbind'
    wait_expected_process_exit "$old_hid" 'HID helper after active unbind'
    host_capture_pid=
    host_playback_pid=
    gadget_capture_pid=
    gadget_playback_pid=
    hid_pid=
    gadget_card=
    gadget_card_number=
    host_card=
    host_card_number=
    hid_device=
    hidraw_node=
    hidg_node=
    hidg_class=

    bind_fixture active-unbind
    run_short_smoke active-unbind-recovery
    printf 'active composite unbind completed every blocked process and rebound cleanly\n'
}

run_system_suspend_recovery() {
    ((system_suspend_seconds > 0)) || return 0

    run_short_smoke pre-suspend
    sudo rtcwake -m mem -s "$system_suspend_seconds"
    wait_for 'project root bus after system resume' find_project_root
    wait_for 'project UDC after system resume' path_exists "$udc_class"
    assert_attr "$connect_ready" 1 'connection gate after system resume'
    wait_for 'host USB device after system resume' path_exists "$usb_device"
    wait_for 'configured project UDC after system resume' udc_is_configured
    udevadm settle --timeout=5
    verify_enumerated_device system-resume
    run_short_smoke post-suspend
    printf 'system suspend/resume preserved and resumed the composite device\n'
}

run_controller_rebind_recovery() {
    local old_root="/sys/bus/usb/devices/usb$root_bus"

    write_attr "$udc_driver/unbind" "$udc_name"
    wait_for 'project UDC removal during driver recovery' path_absent "$udc_class"
    wait_for 'UDC control removal during driver recovery' path_absent "$connect_ready"
    [[ -z $(< "$gadget/UDC") ]]
    write_attr "$hcd_driver/unbind" ds5bridge-vhci-hcd.0
    wait_for 'project root removal during driver recovery' path_absent "$old_root"
    path_absent "$hcd_device/driver"

    write_attr "$hcd_driver/bind" ds5bridge-vhci-hcd.0
    wait_for 'project HCD rebind' path_exists "$hcd_device/driver"
    wait_for 'project root recreation' find_project_root
    write_attr "$udc_driver/bind" "$udc_name"
    wait_for 'project UDC rebind' path_exists "$udc_class"
    wait_for 'UDC control recreation' path_exists "$connect_ready"
    wait_for 'detached rebound project UDC' udc_is_detached
    assert_attr "$connect_ready" 0 'rebound connection gate'

    bind_fixture controller-rebind
    run_short_smoke controller-rebind
    unbind_fixture
    printf 'HCD and UDC drivers removed and reprobed without reloading the module\n'
}

bind_fixture 1
run_full_duplex
run_cancellation_isolation
run_disconnect
if [[ $recovery == true ]]; then
    run_userspace_death_recovery
    run_active_unbind_recovery
    run_system_suspend_recovery
    unbind_fixture
    run_controller_rebind_recovery
else
    unbind_fixture
fi

for ((cycle = 2; cycle <= cycles; cycle++)); do
    bind_fixture "$cycle"
    run_short_smoke "$cycle"
    unbind_fixture
done

remove_fixture
sudo rmmod ds5bridge_vhci
module_loaded=false

for resource in \
    /sys/module/ds5bridge_vhci "$hcd_device" "$udc_device" \
    "$hcd_driver" "$udc_driver" "$udc_class" \
    "/sys/bus/usb/devices/usb$root_bus" "$gadget" "$rejection_gadget"; do
    [[ ! -e $resource && ! -L $resource ]] || {
        printf 'owned resource remained after Stage %d teardown: %s\n' \
            "$test_stage" "$resource" >&2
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
if [[ $dummy_hcd_initial == true ]]; then
    [[ -d /sys/module/dummy_hcd ]] || {
        printf 'pre-existing dummy_hcd was unloaded during the test\n' >&2
        exit 1
    }
else
    [[ ! -d /sys/module/dummy_hcd ]] || {
        printf 'dummy_hcd was loaded during the test\n' >&2
        exit 1
    }
fi

if [[ $recovery == true ]]; then
    printf 'Stage 7 recovery passed after Stage 6 exact transport: %d seconds, %d cycles on %s\n' \
        "$seconds" "$cycles" "$running_release"
else
    printf 'Stage 6 full duplex passed: %d seconds exact PCM+HID and %d bind/stream/unbind cycles on %s\n' \
        "$seconds" "$cycles" "$running_release"
fi
