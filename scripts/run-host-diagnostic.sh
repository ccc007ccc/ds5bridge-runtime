#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/.." && pwd)
kernel_repo=${DS5BRIDGE_KERNEL_REPO:-"$repo_dir/../ds5bridge-kernel"}
artifact_root=${DS5BRIDGE_KERNEL_OUTPUT_ROOT:-"$kernel_repo/artifacts/kernel"}
target_id=
seconds=60
persistent=false
microphone=true
daemon="$repo_dir/target/release/ds5bridged"
collector="$repo_dir/target/release/ds5-diag-collector"
output_dir=

usage() {
    printf '%s\n' \
        'usage: run-host-diagnostic.sh [--seconds N | --until-stopped] [--target ID]' \
        '       [--artifact-root DIR] [--output-dir DIR]' \
        '       [--daemon FILE] [--collector FILE] [--no-microphone]' \
        '' \
        'Loads the opt-in diagnostic module, runs ds5bridged with the microphone' \
        'enabled by default, and durably records kernel, daemon and device-state evidence.' \
        'Requires a prior sudo -v; this script never accepts a password.'
}

as_root() {
    if ((EUID == 0)); then
        "$@"
    else
        sudo -n "$@"
    fi
}

# Start one privileged command without backgrounding this shell function.  In
# particular, `as_root command &` makes $! identify a short-lived function
# subshell when this script already runs as root, leaving `command` orphaned.
start_root_background() {
    if ((EUID == 0)); then
        "$@" &
    else
        sudo -n -- "$@" &
    fi
    rooted_wait_pid=$!
}

# pgrep is only a coarse candidate filter.  Resolve /proc/PID/exe so an
# invocation mentioning the binary name in an argument cannot match itself.
find_executable_pids() {
    local expected=$1
    local pid
    local executable

    while IFS= read -r pid; do
        [[ $pid != "$$" ]] || continue
        if ((EUID == 0)); then
            executable=$(realpath -- "/proc/$pid/exe" 2>/dev/null) || continue
        else
            executable=$(sudo -n realpath -- "/proc/$pid/exe" 2>/dev/null) || continue
        fi
        [[ $executable == "$expected" ]] && printf '%s\n' "$pid"
    done < <(pgrep -f -- "${expected##*/}" 2>/dev/null || true)
}

wait_for_executable() {
    local expected=$1
    local wait_pid=$2
    local attempt
    local -a matches

    for ((attempt = 0; attempt < 100; attempt++)); do
        mapfile -t matches < <(find_executable_pids "$expected")
        if [[ ${#matches[@]} -eq 1 ]]; then
            printf '%s\n' "${matches[0]}"
            return 0
        fi
        [[ -e /proc/$wait_pid ]] || return 1
        sleep 0.02
    done
    return 1
}

# shellcheck disable=SC2317  # Invoked from the EXIT/signal cleanup path.
stop_root_process() {
    local pid=${1:-}
    local wait_pid=${2:-}
    local attempt

    if [[ -n $pid && -e /proc/$pid ]]; then
        as_root kill -TERM "$pid" 2>/dev/null || true
        for ((attempt = 0; attempt < 100; attempt++)); do
            [[ -e /proc/$pid ]] || break
            grep -q '^State:[[:space:]]*Z' "/proc/$pid/status" 2>/dev/null && break
            sleep 0.02
        done
        if [[ -e /proc/$pid ]] && \
                ! grep -q '^State:[[:space:]]*Z' "/proc/$pid/status" 2>/dev/null; then
            as_root kill -KILL "$pid" 2>/dev/null || true
        fi
    fi
    [[ -z $wait_pid ]] || wait "$wait_pid" 2>/dev/null || true
}

require_value() {
    if (($# < 2)) || [[ -z $2 ]]; then
        printf '%s requires a value\n' "$1" >&2
        exit 2
    fi
}

while (($#)); do
    case $1 in
        --seconds)
            require_value "$@"
            seconds=$2
            persistent=false
            shift 2
            ;;
        --until-stopped)
            persistent=true
            shift
            ;;
        --target)
            require_value "$@"
            target_id=$2
            shift 2
            ;;
        --artifact-root)
            require_value "$@"
            artifact_root=$2
            shift 2
            ;;
        --output-dir)
            require_value "$@"
            output_dir=$2
            shift 2
            ;;
        --daemon)
            require_value "$@"
            daemon=$2
            shift 2
            ;;
        --collector)
            require_value "$@"
            collector=$2
            shift 2
            ;;
        --no-microphone)
            microphone=false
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

[[ $seconds =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--seconds must be a positive integer\n' >&2
    exit 2
}

for command in cut date find grep insmod jq journalctl lsmod modinfo modprobe \
    mountpoint pactl pgrep realpath rmmod sha256sum sudo sync test udevadm uname; do
    command -v "$command" >/dev/null || {
        printf 'required command is missing: %s\n' "$command" >&2
        exit 2
    }
done

kernel_repo=$(realpath -- "$kernel_repo")
artifact_root=$(realpath -- "$artifact_root")
daemon=$(realpath -- "$daemon")
collector=$(realpath -- "$collector")
[[ -x $daemon && -x $collector ]] || {
    printf 'release daemon or diagnostic collector is not executable\n' >&2
    exit 2
}
if ((EUID != 0)); then
    sudo -n true 2>/dev/null || {
        printf 'sudo credentials are not cached; run sudo -v first\n' >&2
        exit 2
    }
fi
mapfile -t existing_collectors < <(find_executable_pids "$collector")
[[ ${#existing_collectors[@]} -eq 0 ]] || {
    printf 'another ds5-diag-collector is running (PIDs: %s)\n' \
        "${existing_collectors[*]}" >&2
    exit 1
}

targets_file="$kernel_repo/kernel/targets/targets.json"
if [[ -z $target_id ]]; then
    mapfile -t matching_targets < <(
        jq -r --arg release "$(uname -r)" \
            '.targets[] | select(.kernel.release == $release) | .id' \
            "$targets_file"
    )
    [[ ${#matching_targets[@]} -eq 1 ]] || {
        printf 'expected one exact target for %s, found %d\n' \
            "$(uname -r)" "${#matching_targets[@]}" >&2
        exit 1
    }
    target_id=${matching_targets[0]}
fi

artifact_dir="$artifact_root/$target_id"
vhci_module="$artifact_dir/ds5bridge_vhci.ko"
gadget_module="$artifact_dir/ds5bridge_gadget.ko"
"$kernel_repo/scripts/kernel/verify-artifact.sh" \
    --target "$target_id" --output-root "$artifact_root"
for module in "$vhci_module" "$gadget_module"; do
    [[ -r $module ]] || {
        printf 'module is missing: %s\n' "$module" >&2
        exit 1
    }
    case $(modinfo -F vermagic "$module") in
        "$(uname -r) "*) ;;
        *)
            printf 'module vermagic does not match running kernel: %s\n' "$module" >&2
            exit 1
            ;;
    esac
done

for module in ds5bridge_gadget ds5bridge_vhci; do
    [[ ! -d /sys/module/$module ]] || {
        printf 'project module is already loaded: %s\n' "$module" >&2
        exit 1
    }
done
mountpoint -q /sys/kernel/config || {
    printf 'ConfigFS is not mounted at /sys/kernel/config\n' >&2
    exit 1
}
mountpoint -q /sys/kernel/debug || {
    printf 'debugfs is not mounted at /sys/kernel/debug\n' >&2
    exit 1
}
[[ ! -e /sys/class/udc/ds5bridge-vhci-udc.0 ]] || {
    printf 'project UDC already exists; refusing to reuse an unowned module\n' >&2
    exit 1
}
[[ ! -e /sys/kernel/config/usb_gadget/ds5bridge_native ]] || {
    printf 'project native gadget already exists; refusing to adopt it\n' >&2
    exit 1
}
if find /run/udev/rules.d /etc/udev/rules.d -maxdepth 1 -type f \
    -name '72-ds5bridge-claim*.rules' -print -quit 2>/dev/null | grep -q .; then
    printf 'an existing ds5bridge controller claim is active; refusing to replace it\n' >&2
    exit 1
fi
if [[ -d /sys/kernel/config/usb_gadget ]]; then
    while IFS= read -r udc_file; do
        if [[ -r $udc_file ]] && grep -q '[^[:space:]]' "$udc_file"; then
            printf 'a USB gadget is already bound: %s (%s)\n' \
                "$(dirname -- "$udc_file")" "$(< "$udc_file")" >&2
            exit 1
        fi
    done < <(find /sys/kernel/config/usb_gadget -mindepth 2 -maxdepth 2 \
        -type f -name UDC -print 2>/dev/null)
fi
if pgrep -x ds5bridged >/dev/null; then
    printf 'another ds5bridged process is running\n' >&2
    exit 1
fi
mapfile -t hooked < <(
    find /sys/devices/virtual/misc/uhid -mindepth 2 -maxdepth 2 \
        -type f -name uevent -print 2>/dev/null |
        while IFS= read -r event; do
            grep -qx 'HID_ID=0003:0000054C:00000CE6' "$event" && dirname -- "$event"
        done
)
[[ ${#hooked[@]} -eq 1 ]] || {
    printf 'expected exactly one hooked Bluetooth DualSense, found %d\n' \
        "${#hooked[@]}" >&2
    exit 1
}

if [[ -z $output_dir ]]; then
    stamp=$(date +%Y%m%d-%H%M%S)
    short_boot=$(cut -c1-8 /proc/sys/kernel/random/boot_id)
    output_dir="$kernel_repo/artifacts/host-diagnostic-$stamp-$short_boot"
fi
mkdir -p -- "$output_dir"
output_dir=$(realpath -- "$output_dir")
chmod 700 "$output_dir"

metadata="$output_dir/metadata.txt"
kernel_live="$output_dir/kernel-live.log"
udev_live="$output_dir/udev-live.log"
events_live="$output_dir/kernel-events.log"
daemon_log="$output_dir/daemon.log"
daemon_console="$output_dir/daemon-console.log"
audio_state="$output_dir/audio-state.log"
touch "$kernel_live" "$udev_live" "$events_live" "$daemon_log" \
    "$daemon_console" "$audio_state"

{
    printf 'started_at=%s\n' "$(date --iso-8601=seconds)"
    printf 'boot_id=%s\n' "$(< /proc/sys/kernel/random/boot_id)"
    printf 'kernel=%s\n' "$(uname -r)"
    printf 'main_commit=%s\n' "$(git -C "$repo_dir" rev-parse HEAD)"
    printf 'kernel_commit=%s\n' "$(git -C "$kernel_repo" rev-parse HEAD)"
    printf 'target=%s\n' "$target_id"
    if [[ $persistent == true ]]; then
        printf 'seconds=unbounded\n'
    else
        printf 'seconds=%s\n' "$seconds"
    fi
    printf 'persistent=%s\n' "$persistent"
    printf 'microphone=%s\n' "$microphone"
    printf 'controller=%s\n' "${hooked[0]}"
    sha256sum "$vhci_module" "$gadget_module" "$daemon" "$collector"
    printf 'panic=%s\n' "$(< /proc/sys/kernel/panic)"
    printf 'panic_on_oops=%s\n' "$(< /proc/sys/kernel/panic_on_oops)"
    printf 'softlockup_panic=%s\n' "$(< /proc/sys/kernel/softlockup_panic)"
    printf 'hardlockup_panic=%s\n' "$(< /proc/sys/kernel/hardlockup_panic)"
} > "$metadata"
sync "$metadata"

journalctl -kf --no-pager -o short-precise > "$kernel_live" 2>&1 &
journal_pid=$!
udevadm monitor --kernel --udev --property > "$udev_live" 2>&1 &
udev_pid=$!

loaded_dependencies=()
loaded_vhci=false
loaded_gadget=false
collector_pid=
collector_wait_pid=
daemon_pid=
daemon_wait_pid=
audio_pid=

# shellcheck disable=SC2317  # Registered below as the EXIT trap.
cleanup() {
    local status=$?
    trap - EXIT INT TERM HUP
    set +e

    stop_root_process "${daemon_pid:-}" "${daemon_wait_pid:-}"
    stop_root_process "${collector_pid:-}" "${collector_wait_pid:-}"
    if [[ -n ${audio_pid:-} && -e /proc/$audio_pid ]]; then
        kill "$audio_pid"
    fi
    [[ -z ${audio_pid:-} ]] || wait "$audio_pid" 2>/dev/null
    if [[ -n ${udev_pid:-} ]]; then
        kill "$udev_pid" 2>/dev/null
    fi
    if [[ -n ${journal_pid:-} ]]; then
        kill "$journal_pid" 2>/dev/null
    fi
    if [[ -n ${udev_pid:-} ]]; then
        wait "$udev_pid" 2>/dev/null
    fi
    if [[ -n ${journal_pid:-} ]]; then
        wait "$journal_pid" 2>/dev/null
    fi

    if [[ $loaded_gadget == true && -d /sys/module/ds5bridge_gadget ]]; then
        as_root rmmod ds5bridge_gadget
    fi
    if [[ $loaded_vhci == true && -d /sys/module/ds5bridge_vhci ]]; then
        as_root rmmod ds5bridge_vhci
    fi
    for ((index = ${#loaded_dependencies[@]} - 1; index >= 0; index--)); do
        dependency=${loaded_dependencies[$index]}
        [[ ! -d /sys/module/$dependency ]] || as_root rmmod "$dependency" 2>/dev/null
    done
    # The live journal is root-owned on SteamOS; sync it before handing the
    # evidence directory back even when the daemon exited with an error.
    as_root journalctl --sync 2>/dev/null || true
    sync "$output_dir"
    mapfile -t collector_leftovers < <(find_executable_pids "$collector")
    mapfile -t daemon_leftovers < <(find_executable_pids "$daemon")
    if [[ ${#collector_leftovers[@]} -ne 0 || ${#daemon_leftovers[@]} -ne 0 ]]; then
        printf 'diagnostic cleanup left processes running: collector=(%s) daemon=(%s)\n' \
            "${collector_leftovers[*]:-}" "${daemon_leftovers[*]:-}" >&2
        status=1
    fi
    printf 'diagnostic evidence: %s\n' "$output_dir"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

for dependency in libcomposite u_audio usb_f_fs; do
    if [[ ! -d /sys/module/$dependency ]]; then
        as_root modprobe "$dependency"
        loaded_dependencies+=("$dependency")
    fi
done

as_root insmod "$vhci_module" diagnostic=1
loaded_vhci=true
as_root insmod "$gadget_module"
loaded_gadget=true

events_path=/sys/kernel/debug/ds5bridge_vhci/events
as_root test -r "$events_path" || {
    printf 'diagnostic event ring did not appear or is not readable: %s\n' "$events_path" >&2
    exit 1
}

collector_args=(
    --events "$events_path"
    --output "$events_live"
    --interval-ms 100
    --max-bytes 67108864
    --keep-files 4
)
if [[ $persistent != true ]]; then
    collector_args+=(--seconds "$((seconds + 20))")
fi
start_root_background "$collector" "${collector_args[@]}"
collector_wait_pid=$rooted_wait_pid
collector_pid=$(wait_for_executable "$collector" "$collector_wait_pid") || {
    printf 'diagnostic collector did not remain running\n' >&2
    exit 1
}

(
    while :; do
        {
            printf 'wall=%s boot_id=%s\n' \
                "$(date +%s.%N)" "$(< /proc/sys/kernel/random/boot_id)"
            pactl list short cards || true
            pactl list short sinks || true
            pactl list short sources || true
            printf '%s\n' '-- alsa --'
            cat /proc/asound/cards || true
        } >> "$audio_state" 2>&1
        sync "$audio_state"
        sleep 1
    done
) &
audio_pid=$!

if [[ $persistent == true ]]; then
    printf 'persistent diagnostic run started; microphone=%s\n' "$microphone"
else
    printf 'diagnostic run started for %s seconds; microphone=%s\n' \
        "$seconds" "$microphone"
fi
printf 'evidence directory: %s\n' "$output_dir"
daemon_args=(--diagnostic-log "$daemon_log")
if [[ $microphone == true ]]; then
    daemon_args=(--mic "${daemon_args[@]}")
fi
if [[ $persistent != true ]]; then
    daemon_args=(--seconds "$seconds" "${daemon_args[@]}")
fi
start_root_background "$daemon" "${daemon_args[@]}" \
    > "$daemon_console" 2>&1
daemon_wait_pid=$rooted_wait_pid
daemon_pid=$(wait_for_executable "$daemon" "$daemon_wait_pid") || {
    printf 'ds5bridged did not remain running\n' >&2
    exit 1
}
{
    printf 'collector_pid=%s\n' "$collector_pid"
    printf 'collector_wait_pid=%s\n' "$collector_wait_pid"
    printf 'daemon_pid=%s\n' "$daemon_pid"
    printf 'daemon_wait_pid=%s\n' "$daemon_wait_pid"
} >> "$metadata"
sync "$metadata"

if wait "$daemon_wait_pid"; then
    daemon_status=0
else
    daemon_status=$?
fi
exit "$daemon_status"
