#!/usr/bin/env bash

set -uo pipefail
umask 077

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/.." && pwd)
capture_parent=${1:-"$repo_dir/captures"}
timestamp=$(date +%Y%m%d-%H%M%S)
capture_dir="$capture_parent/dualsense-$timestamp"
mkdir -p -- "$capture_dir/devices" "$capture_dir/system"
chmod 0700 "$capture_dir"

manifest="$capture_dir/commands.tsv"
printf 'name\tstatus\n' > "$manifest"

record() {
    local name=$1
    shift
    local output="$capture_dir/system/$name.txt"
    "$@" > "$output" 2>&1
    local status=$?
    printf '%s\t%d\n' "$name" "$status" >> "$manifest"
    return 0
}

record_shell() {
    local name=$1
    local command=$2
    local output="$capture_dir/system/$name.txt"
    bash -o pipefail -c "$command" > "$output" 2>&1
    local status=$?
    printf '%s\t%d\n' "$name" "$status" >> "$manifest"
    return 0
}

copy_if_readable() {
    local source=$1
    local destination=$2
    if [[ -r $source ]]; then
        mkdir -p -- "$(dirname -- "$destination")"
        dd if="$source" of="$destination" status=none
    fi
}

text_value() {
    local label=$1
    local path=$2
    if [[ -r $path ]]; then
        printf '%s=%s\n' "$label" "$(<"$path")"
    fi
}

sanitize() {
    tr -c 'A-Za-z0-9._-' '_' <<< "$1" | sed 's/_$//'
}

record environment bash -c "date --iso-8601=seconds; uname -a; echo; sed -n '1,240p' /etc/os-release"
record tool-versions bash -c "lsusb --version; wpctl --version; pw-cli --version; aplay --version; perl --version | sed -n '1,3p'"
record git-state git -C "$repo_dir" status --short --branch
record git-head git -C "$repo_dir" log -1 --format=fuller
record lsusb lsusb
record lsusb-tree lsusb -t
record input-devices bash -c "sed -n '1,400p' /proc/bus/input/devices"
record asound-cards bash -c "sed -n '1,240p' /proc/asound/cards"
record asound-devices bash -c "sed -n '1,300p' /proc/asound/devices"
record asound-pcm bash -c "sed -n '1,300p' /proc/asound/pcm"
record aplay-list aplay -l
record arecord-list arecord -l
record aplay-names aplay -L
record arecord-names arecord -L
record ucm-cards alsaucm listcards
record wpctl-status wpctl status -n
record pw-dump pw-dump
record pactl-cards pactl list cards
record pactl-sinks pactl list sinks
record pactl-sources pactl list sources
record bluetooth-service systemctl cat bluetooth.service
record bluetooth-status systemctl status bluetooth.service --no-pager
record bluetooth-devices bluetoothctl devices
record_shell kernel-dualsense "journalctl -k -b --no-pager | rg -i '054c|0ce6|dualsense|playstation|usb [0-9]+-[0-9]+'"
record_shell bluetooth-log "journalctl -u bluetooth.service -b --no-pager | rg -i 'ds5-hook|dualsense|054c|0ce6|error|fail'"

config_dir="$capture_dir/system/config"
for source in \
    /usr/share/alsa/ucm2/USB-Audio/USB-Audio.conf \
    /usr/share/alsa/ucm2/USB-Audio/Sony/DualSense-PS5.conf \
    /usr/share/alsa/ucm2/USB-Audio/Sony/DualSense-PS5-HiFi.conf \
    /usr/share/wireplumber/hardware-profiles/default/wireplumber.conf.d/alsa-ps-controller.conf
do
    if [[ -r $source ]]; then
        destination="$config_dir${source}"
        mkdir -p -- "$(dirname -- "$destination")"
        cp -- "$source" "$destination"
    fi
done

mapfile -t hid_devices < <(
    for device in /sys/bus/hid/devices/0003:054C:0CE6.*; do
        [[ -e $device ]] && printf '%s\n' "$device"
    done
)

if ((${#hid_devices[@]} == 0)); then
    printf 'no DualSense HID devices found\n' >&2
    exit 1
fi

for hid_device in "${hid_devices[@]}"; do
    hid_path=$(readlink -f -- "$hid_device")
    uniq=$(sed -n 's/^HID_UNIQ=//p' "$hid_device/uevent")
    kind=uhid
    [[ $hid_path == */usb* ]] && kind=usb
    label=$(sanitize "$kind-${uniq:-$(basename -- "$hid_device")}")
    device_dir="$capture_dir/devices/$label"
    mkdir -p -- "$device_dir/hid" "$device_dir/input" "$device_dir/leds"

    {
        printf 'kind=%s\n' "$kind"
        printf 'hid_node=%s\n' "$(basename -- "$hid_device")"
        printf 'sysfs_path=%s\n' "$hid_path"
        text_value hardware_version "$hid_device/hardware_version"
        text_value firmware_version "$hid_device/firmware_version"
        sed -n '1,120p' "$hid_device/uevent"
    } > "$device_dir/identity.txt"

    copy_if_readable "$hid_device/report_descriptor" "$device_dir/hid/report-descriptor.bin"
    if [[ -r $device_dir/hid/report-descriptor.bin ]]; then
        od -An -tx1 -v "$device_dir/hid/report-descriptor.bin" > "$device_dir/hid/report-descriptor.hex"
        sha256sum "$device_dir/hid/report-descriptor.bin" > "$device_dir/hid/report-descriptor.sha256"
    fi
    copy_if_readable "$hid_device/uevent" "$device_dir/hid/uevent.txt"

    hidraw=
    for candidate in /sys/class/hidraw/hidraw*; do
        [[ -e $candidate ]] || continue
        candidate_path=$(readlink -f -- "$candidate/device")
        if [[ $candidate_path == "$hid_path" ]]; then
            hidraw="/dev/$(basename -- "$candidate")"
            break
        fi
    done

    if [[ -n $hidraw ]]; then
        printf '%s\n' "$hidraw" > "$device_dir/hid/hidraw-node.txt"
        udevadm info --query=property --name="$hidraw" > "$device_dir/hid/udev-properties.txt" 2>&1 || true
        udevadm info --attribute-walk --name="$hidraw" > "$device_dir/hid/udev-attributes.txt" 2>&1 || true
        "$script_dir/dump-hid-features.pl" \
            "$device_dir/hid/report-descriptor.bin" "$hidraw" "$device_dir/hid/features" \
            > "$device_dir/hid/features.log" 2>&1 || true
    fi

    for event in /sys/class/input/event*; do
        [[ -e $event ]] || continue
        input_path=$(readlink -f -- "$event/device")
        [[ $input_path == "$hid_path"/input/* ]] || continue
        event_name=$(basename -- "$event")
        input_name=$(<"$event/device/name")
        input_dir="$device_dir/input/$(sanitize "$event_name-$input_name")"
        mkdir -p -- "$input_dir/capabilities"

        {
            printf 'event=%s\n' "/dev/input/$event_name"
            printf 'sysfs_path=%s\n' "$input_path"
            for field in name phys uniq properties modalias; do
                text_value "$field" "$event/device/$field"
            done
            for field in bustype vendor product version; do
                text_value "id_$field" "$event/device/id/$field"
            done
        } > "$input_dir/identity.txt"
        for capability in ev key rel abs msc led snd ff sw; do
            copy_if_readable "$event/device/capabilities/$capability" \
                "$input_dir/capabilities/$capability.txt"
        done
        udevadm info --query=property --name="/dev/input/$event_name" \
            > "$input_dir/udev-properties.txt" 2>&1 || true
    done

    for led in /sys/class/leds/*; do
        [[ -e $led ]] || continue
        led_path=$(readlink -f -- "$led")
        led_device_path=$(readlink -f -- "$led/device" 2>/dev/null || true)
        case "$led_device_path" in
            "$hid_path"|"$hid_path"/input/*) ;;
            *) continue ;;
        esac
        led_dir="$device_dir/leds/$(sanitize "$(basename -- "$led")")"
        mkdir -p -- "$led_dir"
        {
            printf 'sysfs_path=%s\n' "$led_path"
            printf 'device_sysfs_path=%s\n' "$led_device_path"
        } > "$led_dir/identity.txt"
        for field in brightness max_brightness color function multi_index multi_intensity; do
            copy_if_readable "$led/$field" "$led_dir/$field.txt"
        done
    done

    battery="/sys/class/power_supply/ps-controller-battery-$uniq"
    if [[ -d $battery ]]; then
        mkdir -p -- "$device_dir/battery"
        for field in capacity status scope model_name serial_number technology type uevent; do
            copy_if_readable "$battery/$field" "$device_dir/battery/$field.txt"
        done
    fi

    if [[ $kind == usb ]]; then
        usb_node=$hid_path
        while [[ $usb_node != / && ! -r $usb_node/idVendor ]]; do
            usb_node=$(dirname -- "$usb_node")
        done
        if [[ -r $usb_node/idVendor && $(<"$usb_node/idVendor") == 054c && $(<"$usb_node/idProduct") == 0ce6 ]]; then
            mkdir -p -- "$device_dir/usb/interfaces" "$device_dir/alsa"
            usb_name=$(basename -- "$usb_node")
            busnum=$(<"$usb_node/busnum")
            devnum=$(<"$usb_node/devnum")
            {
                printf 'usb_node=%s\n' "$usb_name"
                printf 'sysfs_path=%s\n' "$usb_node"
                for field in idVendor idProduct manufacturer product serial bcdDevice version speed busnum devnum configuration bNumInterfaces; do
                    text_value "$field" "$usb_node/$field"
                done
            } > "$device_dir/usb/identity.txt"
            copy_if_readable "$usb_node/descriptors" "$device_dir/usb/descriptors.bin"
            od -An -tx1 -v "$device_dir/usb/descriptors.bin" > "$device_dir/usb/descriptors.hex"
            sha256sum "$device_dir/usb/descriptors.bin" > "$device_dir/usb/descriptors.sha256"
            copy_if_readable "$usb_node/uevent" "$device_dir/usb/uevent.txt"
            lsusb -v -s "$busnum:$devnum" > "$device_dir/usb/lsusb-v.txt" 2>&1 || true
            usbhid-dump -s "$busnum:$devnum" -i 3 -e descriptor \
                > "$device_dir/usb/usbhid-dump.txt" 2>&1 || true

            for interface in "$usb_node":*; do
                [[ -d $interface ]] || continue
                interface_dir="$device_dir/usb/interfaces/$(basename -- "$interface")"
                mkdir -p -- "$interface_dir"
                for field in bInterfaceClass bInterfaceSubClass bInterfaceProtocol bInterfaceNumber bAlternateSetting bNumEndpoints modalias uevent; do
                    copy_if_readable "$interface/$field" "$interface_dir/$field.txt"
                done
            done

            for card in /sys/class/sound/card*; do
                [[ -e $card ]] || continue
                card_path=$(readlink -f -- "$card/device")
                [[ $card_path == "$usb_node"/* ]] || continue
                card_name=$(basename -- "$card")
                card_index=${card_name#card}
                card_dir="$device_dir/alsa/$card_name"
                mkdir -p -- "$card_dir/proc"
                copy_if_readable "/proc/asound/$card_name/id" "$card_dir/id.txt"
                for proc_file in /proc/asound/"$card_name"/*; do
                    [[ -f $proc_file ]] || continue
                    copy_if_readable "$proc_file" "$card_dir/proc/$(basename -- "$proc_file").txt"
                done
                amixer -c "$card_index" controls > "$card_dir/amixer-controls.txt" 2>&1 || true
                amixer -c "$card_index" contents > "$card_dir/amixer-contents.txt" 2>&1 || true
                amixer -c "$card_index" scontents > "$card_dir/amixer-scontents.txt" 2>&1 || true
                card_id=$(<"/proc/asound/$card_name/id")
                alsaucm -c "hw:$card_id" dump text > "$card_dir/ucm.txt" 2>&1 || true
                alsaucm -c "hw:$card_id" dump json > "$card_dir/ucm.json" 2>&1 || true
                udevadm info --query=property --path="$(readlink -f -- "$card")" \
                    > "$card_dir/udev-properties.txt" 2>&1 || true
            done
        fi
    fi
done

(
    cd -- "$capture_dir" || exit 1
    manifest_tmp=$(mktemp) || exit 1
    trap 'rm -f -- "$manifest_tmp"' EXIT
    if ! find . -type f ! -name SHA256SUMS -print0 \
        | sort -z \
        | xargs -0 sha256sum > "$manifest_tmp"; then
        exit 1
    fi
    mv -- "$manifest_tmp" SHA256SUMS || exit 1
    trap - EXIT
) || exit 1

printf 'capture_dir=%s\n' "$capture_dir"
printf 'devices=%d\n' "${#hid_devices[@]}"
printf 'sha256_manifest=%s\n' "$capture_dir/SHA256SUMS"
