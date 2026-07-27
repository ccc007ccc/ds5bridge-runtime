#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/../.." && pwd)
targets_file="$repo_dir/kernel/targets/targets.json"
output_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$repo_dir/artifacts/kernel"}
target_id=
seconds=60
cycles=10
fixture_name=ds5bridge_stage5_test
gadget_root=/sys/kernel/config/usb_gadget
gadget="$gadget_root/$fixture_name"
config="$gadget/configs/c.1"
function="$gadget/functions/uac2.usb0"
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
gadget_pcm=
host_card=
host_card_number=
host_pcm=
capture_pid=
playback_pid=
fixture_created=false
module_loaded=false
loaded_udc_core=false
loaded_libcomposite=false
loaded_u_audio=false
loaded_usb_f_uac2=false
loaded_snd_usb_audio=false
audio_services_quiesced=false
temp_dir=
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

usage() {
    printf '%s\n' \
        'usage: test-iso-in.sh --target ID [--output-root DIR] [--seconds N] [--cycles N]' \
        '' \
        'Runs the fixed Stage 5 two-channel ISO IN contract on the exact kernel.'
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

udc_is_configured() {
    [[ -r $udc_class/state && $(< "$udc_class/state") == configured ]]
}

udc_is_detached() {
    [[ -r $udc_class/state && $(< "$udc_class/state") == 'not attached' ]]
}

host_urbs_empty() {
    [[ -r $hcd_device/urbs && -z $(< "$hcd_device/urbs") ]]
}

host_urbs_present() {
    [[ -r $hcd_device/urbs && -n $(< "$hcd_device/urbs") ]]
}

stop_process() {
    local pid=$1
    local attempt

    [[ -n $pid ]] || return 0
    if kill -0 "$pid" 2>/dev/null; then
        kill -TERM "$pid" 2>/dev/null || true
        for ((attempt = 0; attempt < 50; attempt++)); do
            kill -0 "$pid" 2>/dev/null || break
            sleep 0.02
        done
        if kill -0 "$pid" 2>/dev/null; then
            kill -KILL "$pid" 2>/dev/null || true
        fi
    fi
    wait "$pid" 2>/dev/null || true
}

stop_audio_processes() {
    stop_process "$capture_pid"
    stop_process "$playback_pid"
    capture_pid=
    playback_pid=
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

remove_fixture() {
    local failed=false

    [[ $fixture_created == true ]] || return 0
    stop_audio_processes

    if [[ -e $gadget/UDC && -n $(< "$gadget/UDC") ]]; then
        write_attr "$gadget/UDC" '' || failed=true
        if [[ -n $usb_device ]]; then
            wait_for 'host device removal during cleanup' path_absent "$usb_device" || failed=true
        fi
    fi
    [[ ! -L $config/uac2.usb0 ]] || sudo unlink "$config/uac2.usb0" || failed=true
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
    if [[ $loaded_snd_usb_audio == true && -d /sys/module/snd_usb_audio ]]; then
        sudo modprobe --remove snd_usb_audio || cleanup_failed=true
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
            printf 'Stage 5 test data retained at %s\n' "$temp_dir" >&2
        fi
    fi
    if [[ $status -eq 0 && $cleanup_failed == true ]]; then
        printf 'Stage 5 cleanup did not restore the initial module state\n' >&2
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
        --seconds)
            seconds=${2:-}
            shift 2
            ;;
        --cycles)
            cycles=${2:-}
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
[[ $seconds =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--seconds must be a positive integer\n' >&2
    exit 2
}
[[ $cycles =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--cycles must be a positive integer\n' >&2
    exit 2
}

for command in aplay arecord awk cmp date dd jq lsusb modinfo mountpoint \
    od openssl perl readlink rg sha256sum sudo systemctl timeout tr udevadm wc; do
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
    printf 'ISO IN test requires module ABI 1\n' >&2
    exit 1
}
module_stage=$(modinfo -F ds5bridge_stage "$module")
if [[ ! $module_stage =~ ^[0-9]+$ ]] || ((module_stage < 5)); then
    printf 'ISO IN test requires implementation Stage 5 or later\n' >&2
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

temp_dir=$(mktemp -d -p "${TMPDIR:-/tmp}" ds5bridge-stage5.XXXXXX)

sudo insmod "$module"
module_loaded=true
wait_for 'project UDC registration' path_exists "$udc_class"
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

sudo mkdir "$gadget"
fixture_created=true
sudo mkdir "$gadget/strings/0x409"
sudo mkdir "$config"
sudo mkdir "$config/strings/0x409"
write_attr "$gadget/idVendor" 0x1d6b
write_attr "$gadget/idProduct" 0x0107
write_attr "$gadget/bcdUSB" 0x0200
write_attr "$gadget/bcdDevice" 0x0500
write_attr "$gadget/bDeviceClass" 0
write_attr "$gadget/bDeviceSubClass" 0
write_attr "$gadget/bDeviceProtocol" 0
write_attr "$gadget/bMaxPacketSize0" 64
write_attr "$gadget/max_speed" high-speed
write_attr "$gadget/strings/0x409/manufacturer" 'ds5bridge project'
write_attr "$gadget/strings/0x409/product" 'Stage 5 ISO IN fixture'
write_attr "$gadget/strings/0x409/serialnumber" stage5-fixture
write_attr "$config/MaxPower" 2
write_attr "$config/bmAttributes" 0x80
write_attr "$config/strings/0x409/configuration" 'Stage 5 ISO IN'
sudo mkdir "$function"
write_attr "$function/p_chmask" 0x3
write_attr "$function/p_srate" 48000
write_attr "$function/p_ssize" 2
write_attr "$function/p_hs_bint" 4
write_attr "$function/p_mute_present" 0
write_attr "$function/p_volume_present" 0
write_attr "$function/c_chmask" 0
write_attr "$function/c_srate" 48000
write_attr "$function/c_ssize" 2
write_attr "$function/c_mute_present" 0
write_attr "$function/c_volume_present" 0
write_attr "$function/req_number" 8
sudo ln -s "$function" "$config/uac2.usb0"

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
            gadget_pcm="/dev/snd/pcmC${gadget_card_number}D0p"
            shopt -u nullglob
            [[ -c $gadget_pcm ]]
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
            host_pcm="/dev/snd/pcmC${host_card_number}D0c"
            shopt -u nullglob
            [[ -c $host_pcm ]]
            return
        fi
    done
    shopt -u nullglob
    return 1
}

verify_enumerated_device() {
    local descriptor_log="$temp_dir/lsusb-cycle-${1}.txt"
    local devnum
    local out_count
    local in_count

    assert_attr "$usb_device/idVendor" 1d6b 'host idVendor'
    assert_attr "$usb_device/idProduct" 0107 'host idProduct'
    assert_attr "$usb_device/bcdDevice" 0500 'host bcdDevice'
    assert_attr "$usb_device/product" 'Stage 5 ISO IN fixture' 'host product'
    assert_attr "$usb_device/speed" 480 'host speed'
    devnum=$(< "$usb_device/devnum")
    lsusb -v -s "$root_bus:$devnum" >"$descriptor_log" 2>&1
    rg -q 'bNrChannels[[:space:]]+2$' "$descriptor_log"
    rg -q 'bEndpointAddress[[:space:]]+0x81[[:space:]]+EP 1 IN$' "$descriptor_log"
    rg -q 'Transfer Type[[:space:]]+Isochronous$' "$descriptor_log"
    rg -q 'Synch Type[[:space:]]+Asynchronous$' "$descriptor_log"
    rg -q 'wMaxPacketSize[[:space:]]+0x00c4[[:space:]]+1x 196 bytes$' "$descriptor_log"
    rg -q 'bInterval[[:space:]]+4$' "$descriptor_log"
    out_count=$(rg -c 'bEndpointAddress.* EP [0-9]+ OUT$' "$descriptor_log" || true)
    in_count=$(rg -c 'bEndpointAddress.* EP [0-9]+ IN$' "$descriptor_log")
    out_count=${out_count:-0}
    in_count=${in_count:-0}
    [[ $out_count == 0 && $in_count == 1 ]] || {
        printf 'fixture endpoint topology mismatch: OUT=%s IN=%s\n' \
            "$out_count" "$in_count" >&2
        return 1
    }
}

bind_fixture() {
    local cycle=$1

    assert_attr "$connect_ready" 0 'closed connection gate'
    write_attr "$gadget/UDC" "$udc_name"
    wait_for 'gadget UAC2 ALSA card' find_gadget_card
    wait_for 'gated project UDC' udc_is_detached
    [[ ! -e $usb_device && ! -L $usb_device ]] || {
        printf 'host USB device appeared before the connection gate opened\n' >&2
        return 1
    }
    write_attr "$connect_ready" 1
    assert_attr "$connect_ready" 1 'open connection gate'
    wait_for 'host USB device' path_exists "$usb_device"
    wait_for 'configured project UDC' udc_is_configured
    udevadm settle --timeout=5
    wait_for 'host USB ALSA card' find_host_card
    verify_enumerated_device "$cycle"
}

unbind_fixture() {
    local stop_processes=${1:-true}
    local old_gadget_card=$gadget_card
    local old_host_card=$host_card

    if [[ $stop_processes == true ]]; then
        stop_audio_processes
    fi
    write_attr "$gadget/UDC" ''
    assert_attr "$connect_ready" 0 'reset connection gate'
    wait_for 'host USB device removal' path_absent "$usb_device"
    [[ -z $old_host_card ]] || wait_for 'host ALSA card removal' path_absent "$old_host_card"
    [[ -z $old_gadget_card ]] || wait_for 'gadget ALSA card removal' path_absent "$old_gadget_card"
    wait_for 'detached project UDC' udc_is_detached
    udevadm settle --timeout=5
    gadget_card=
    gadget_card_number=
    gadget_pcm=
    host_card=
    host_card_number=
    host_pcm=
}

close_host_connection() {
    local old_host_card=$host_card

    write_attr "$connect_ready" 0
    assert_attr "$connect_ready" 0 'closed connection gate'
    wait_for 'host USB removal after gate close' path_absent "$usb_device"
    wait_for 'host ALSA removal after gate close' path_absent "$old_host_card"
    wait_for 'detached project UDC after gate close' udc_is_detached
    path_exists "$gadget_card" || {
        printf 'gadget ALSA card disappeared while the function remained bound\n' >&2
        return 1
    }
    host_card=
    host_card_number=
    host_pcm=
}

reopen_host_connection() {
    local cycle=$1

    write_attr "$connect_ready" 1
    wait_for 'host USB device after gate reopen' path_exists "$usb_device"
    wait_for 'configured project UDC after gate reopen' udc_is_configured
    udevadm settle --timeout=5
    wait_for 'host USB ALSA card after gate reopen' find_host_card
    verify_enumerated_device "$cycle-reopen"
}

make_pattern() {
    local output=$1
    local frame_count=$2
    local byte_count=$((frame_count * 4))
    local packet_count=$((byte_count / 192))

    ((byte_count % 192 == 0)) || {
        printf 'pattern length is not an integral audio packet: %d\n' "$byte_count" >&2
        return 1
    }
    dd if=/dev/zero bs=192 count="$packet_count" status=none |
        openssl enc -aes-256-ctr -nosalt \
        -K 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f \
        -iv 303132333435363738393a3b3c3d3e3f >"$output"
}

find_source_offset() {
    local source=$1
    local capture=$2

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
        die "source prefix is not unique in capture\n"
            if index($capture, $prefix, $offset + 1) >= 0;
        print $offset;
    ' "$source" "$capture"
}

run_exact_roundtrip() {
    local verify_frames=$((seconds * 48000))
    local verify_bytes=$((verify_frames * 4))
    local playback_frames=$(((seconds + 2) * 48000))
    local capture_frames=$(((seconds + 4) * 48000))
    local source="$temp_dir/source.raw"
    local capture="$temp_dir/capture.raw"
    local expected="$temp_dir/expected.raw"
    local capture_log="$temp_dir/arecord.log"
    local playback_log="$temp_dir/aplay.log"
    local source_offset
    local source_hash
    local expected_hash
    local captured_bytes
    local started_ns
    local elapsed_ms
    local timeout_seconds=$((seconds + 20))

    make_pattern "$source" "$playback_frames"
    timeout --signal=TERM "${timeout_seconds}s" \
        arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -s "$capture_frames" "$capture" \
        >"$capture_log" 2>&1 &
    capture_pid=$!
    wait_for 'host capture process startup' process_running "$capture_pid"
    wait_for 'host ISO URB submission' host_urbs_present

    started_ns=$(date +%s%N)
    if ! timeout --signal=TERM "${timeout_seconds}s" \
        aplay -q --fatal-errors -D "hw:${gadget_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 "$source" >"$playback_log" 2>&1; then
        stop_process "$capture_pid"
        capture_pid=
        printf 'gadget playback failed:\n' >&2
        cat "$playback_log" >&2
        return 1
    fi
    elapsed_ms=$((( $(date +%s%N) - started_ns ) / 1000000))
    if ! wait "$capture_pid"; then
        capture_pid=
        printf 'host capture failed:\n' >&2
        cat "$capture_log" >&2
        return 1
    fi
    capture_pid=

    captured_bytes=$(wc -c <"$capture")
    ((captured_bytes >= verify_bytes)) || {
        printf 'capture is shorter than verified region: verify %d, capture %d\n' \
            "$verify_bytes" "$captured_bytes" >&2
        return 1
    }
    source_offset=$(find_source_offset "$source" "$capture")
    ((source_offset % 192 == 0)) || {
        printf 'source PCM starts inside a USB packet: offset %d\n' \
            "$source_offset" >&2
        return 1
    }
    ((source_offset + verify_bytes <= captured_bytes)) || {
        printf 'capture ends inside verified PCM: offset %d, verify %d, capture %d\n' \
            "$source_offset" "$verify_bytes" "$captured_bytes" >&2
        return 1
    }
    cmp -i "0:$source_offset" -n "$verify_bytes" -- "$source" "$capture" || {
        printf 'host capture is not an exact continuous copy of gadget PCM\n' >&2
        return 1
    }
    dd if="$capture" of="$expected" bs=1M skip="$source_offset" \
        count="$verify_bytes" iflag=skip_bytes,count_bytes status=none
    source_hash=$(dd if="$source" bs=1M count="$verify_bytes" \
        iflag=count_bytes status=none | sha256sum | awk '{print $1}')
    expected_hash=$(sha256sum "$expected" | awk '{print $1}')
    [[ $source_hash == "$expected_hash" ]]
    if ((elapsed_ms < (seconds + 2) * 700 || elapsed_ms > (seconds + 7) * 1000)); then
        printf 'exact playback timing outside bound: %d ms for %d seconds\n' \
            "$elapsed_ms" "$((seconds + 2))" >&2
        return 1
    fi
    wait_for 'empty host URB queue after exact capture' host_urbs_empty
    printf 'exact ISO IN round-trip: %d bytes at capture offset %d in %d ms, sha256=%s\n' \
        "$verify_bytes" "$source_offset" "$elapsed_ms" "$source_hash"
}

run_without_gadget_writer() {
    local duration=2
    local frame_count=$((duration * 48000))
    local byte_count=$((frame_count * 4))
    local capture="$temp_dir/no-writer-${RANDOM}.raw"
    local capture_log="$temp_dir/no-writer-arecord-${RANDOM}.log"
    local started_ns
    local elapsed_ms

    started_ns=$(date +%s%N)
    if ! timeout --signal=TERM 10s \
        arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -s "$frame_count" "$capture" \
        >"$capture_log" 2>&1; then
        printf 'host capture without gadget writer failed:\n' >&2
        cat "$capture_log" >&2
        return 1
    fi
    elapsed_ms=$((( $(date +%s%N) - started_ns ) / 1000000))
    [[ $(wc -c <"$capture") == "$byte_count" ]]
    if ((elapsed_ms < duration * 500 || elapsed_ms > 7000)); then
        printf 'no-writer capture timing outside bound: %d ms\n' "$elapsed_ms" >&2
        return 1
    fi
    wait_for 'empty host URB queue after no-writer capture' host_urbs_empty
}

run_cancel_test() {
    local capture_log="$temp_dir/cancel-arecord.log"

    arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 30 /dev/null >"$capture_log" 2>&1 &
    capture_pid=$!
    wait_for 'cancellation capture startup' process_running "$capture_pid"
    wait_for 'cancellation ISO URB submission' host_urbs_present
    sleep 0.3
    kill -TERM "$capture_pid"
    wait "$capture_pid" 2>/dev/null || true
    capture_pid=
    wait_for 'empty host URB queue after capture cancellation' host_urbs_empty
}

run_disconnect_test() {
    local capture_log="$temp_dir/disconnect-arecord.log"
    local old_pid

    arecord -q --fatal-errors -D "hw:${host_card_number},0" -t raw \
        -f S16_LE -c 2 -r 48000 -d 30 /dev/null >"$capture_log" 2>&1 &
    capture_pid=$!
    old_pid=$capture_pid
    wait_for 'disconnect capture startup' process_running "$old_pid"
    wait_for 'disconnect ISO URB submission' host_urbs_present
    sleep 0.3
    close_host_connection
    wait_for 'capture exit after host disconnect' path_absent "/proc/$old_pid"
    wait "$old_pid" 2>/dev/null || true
    capture_pid=
    wait_for 'empty host URB queue after host disconnect' host_urbs_empty
    reopen_host_connection disconnect
    run_without_gadget_writer
    unbind_fixture false
}

bind_fixture 1
run_exact_roundtrip
run_without_gadget_writer
run_cancel_test
close_host_connection
reopen_host_connection 1
run_without_gadget_writer
run_disconnect_test

for ((cycle = 2; cycle <= cycles; cycle++)); do
    bind_fixture "$cycle"
    run_without_gadget_writer
    unbind_fixture
done

remove_fixture
sudo rmmod ds5bridge_vhci
module_loaded=false

for resource in \
    /sys/module/ds5bridge_vhci "$hcd_device" "$udc_device" \
    "$hcd_driver" "$udc_driver" "$udc_class" \
    "/sys/bus/usb/devices/usb$root_bus" "$gadget"; do
    [[ ! -e $resource && ! -L $resource ]] || {
        printf 'owned resource remained after Stage 5 teardown: %s\n' "$resource" >&2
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

printf 'Stage 5 ISO IN passed: %d seconds exact PCM and %d bind/stream/unbind cycles on %s\n' \
    "$seconds" "$cycles" "$running_release"
