#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/.." && pwd)
kernel_repo=${DS5BRIDGE_KERNEL_REPO:-"$repo_dir/../ds5bridge-kernel"}
target_id=
seconds=10
helper="$repo_dir/target/release/ds5-native-qualify"
host_checker="$repo_dir/target/release/ds5-native-host-check"
host_reports=64
artifact_root=
runtime_dir=${DS5BRIDGE_RUNTIME_DIR:-/run/ds5bridge}
sony_identity_token=
sony_identity_requested=false
readonly ready_timeout=20
readonly host_timeout=30

usage() {
    printf '%s\n' \
        'usage: qualify-native-bluetooth.sh [--seconds N] [--target ID]' \
        '       [--kernel-repo DIR] [--artifact-root DIR] [--helper FILE]' \
        '       [--host-checker FILE] [--host-reports N]' \
        '       [--runtime-dir DIR]' \
        '       [--sony-identity-token TOKEN]' \
        '' \
        'Runs one bounded Bluetooth-to-native-USB qualification cycle.' \
        'The default identity is non-Sony; Sony identity requires an exact token.' \
        'Requires a prior sudo -v; this script never accepts a password.'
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
            shift 2
            ;;
        --kernel-repo)
            require_value "$@"
            kernel_repo=$2
            shift 2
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
        --helper)
            require_value "$@"
            helper=$2
            shift 2
            ;;
        --host-checker)
            require_value "$@"
            host_checker=$2
            shift 2
            ;;
        --host-reports)
            require_value "$@"
            host_reports=$2
            shift 2
            ;;
        --runtime-dir)
            require_value "$@"
            runtime_dir=$2
            shift 2
            ;;
        --sony-identity-token)
            require_value "$@"
            sony_identity_token=$2
            sony_identity_requested=true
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

[[ $seconds =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--seconds must be a positive integer\n' >&2
    exit 2
}
[[ $host_reports =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--host-reports must be a positive integer\n' >&2
    exit 2
}
if [[ $sony_identity_requested == true && -z $sony_identity_token ]]; then
    printf -- '--sony-identity-token must not be empty\n' >&2
    exit 2
fi
for command in jq realpath uname; do
    command -v "$command" >/dev/null || {
        printf 'required command is missing: %s\n' "$command" >&2
        exit 2
    }
done
kernel_repo=$(cd -- "$kernel_repo" && pwd -P)
[[ $runtime_dir == /* ]] || {
    printf -- '--runtime-dir must be absolute\n' >&2
    exit 2
}
targets_file="$kernel_repo/kernel/targets/targets.json"
[[ -f $targets_file ]] || {
    printf 'kernel target lock is missing: %s\n' "$targets_file" >&2
    exit 2
}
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
if [[ -z $artifact_root ]]; then
    artifact_root="$kernel_repo/artifacts/kernel"
else
    artifact_root=$(cd -- "$artifact_root" && pwd -P)
fi
[[ -e $helper ]] || {
    printf 'qualification helper is missing: %s\n' "$helper" >&2
    exit 2
}
helper=$(realpath -- "$helper")
[[ -e $host_checker ]] || {
    printf 'host qualification helper is missing: %s\n' "$host_checker" >&2
    exit 2
}
host_checker=$(realpath -- "$host_checker")
artifact_dir="$artifact_root/$target_id"
vhci_module="$artifact_dir/ds5bridge_vhci.ko"
gadget_module="$artifact_dir/ds5bridge_gadget.ko"

for command in cmp diff dirname find grep insmod jq kill lsmod mktemp modinfo \
    modprobe mountpoint pactl pgrep realpath rmdir rmmod sed sh sleep sort sudo \
    timeout tr udevadm uname; do
    command -v "$command" >/dev/null || {
        printf 'required command is missing: %s\n' "$command" >&2
        exit 2
    }
done
[[ -x $helper ]] || {
    printf 'qualification helper is not executable: %s\n' "$helper" >&2
    exit 2
}
[[ -x $host_checker ]] || {
    printf 'host qualification helper is not executable: %s\n' \
        "$host_checker" >&2
    exit 2
}
[[ -x $kernel_repo/scripts/kernel/verify-artifact.sh ]] || {
    printf 'kernel verifier is missing below %s\n' "$kernel_repo" >&2
    exit 2
}
sudo -n true 2>/dev/null || {
    printf 'sudo credentials are not cached; run sudo -v in your terminal first\n' >&2
    exit 2
}
pactl info >/dev/null 2>&1 || {
    printf 'the user PipeWire/PulseAudio compatibility server is unavailable\n' >&2
    exit 2
}

"$kernel_repo/scripts/kernel/verify-artifact.sh" \
    --target "$target_id" \
    --output-root "$artifact_root"
expected_kernel=$(jq -er '.target.kernel_release' "$artifact_dir/manifest.json")
[[ $(uname -r) == "$expected_kernel" ]] || {
    printf 'running kernel does not exactly match artifact: %s != %s\n' \
        "$(uname -r)" "$expected_kernel" >&2
    exit 1
}
for module in "$vhci_module" "$gadget_module"; do
    case $(modinfo -F vermagic "$module") in
        "$expected_kernel "*) ;;
        *)
            printf 'module vermagic does not match %s: %s\n' \
                "$expected_kernel" "$module" >&2
            exit 1
            ;;
    esac
done

mapfile -t hooked < <(
    find /sys/devices/virtual/misc/uhid -mindepth 2 -maxdepth 2 \
        -type f -name uevent -print 2>/dev/null |
        while IFS= read -r event; do
            if grep -qx 'HID_ID=0003:0000054C:00000CE6' "$event"; then
                dirname -- "$event"
            fi
        done
)
[[ ${#hooked[@]} -eq 1 ]] || {
    printf 'expected exactly one hooked Bluetooth DualSense, found %d\n' \
        "${#hooked[@]}" >&2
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
if pgrep -f '(^|/)ds5bridge-runtime( |$)' >/dev/null || \
    pgrep -f '(^|/)ds5-native-qualify( |$)' >/dev/null || \
    pgrep -f '(^|/)ds5-native-host-check( |$)' >/dev/null; then
    printf 'another ds5bridge session is running\n' >&2
    exit 1
fi
[[ ! -e /sys/class/udc/ds5bridge-vhci-udc.0 ]] || {
    printf 'project UDC already exists; refusing to reuse an unowned module\n' >&2
    exit 1
}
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

snapshot() {
    local destination=$1
    {
        if [[ -d /sys/class/udc ]]; then
            find /sys/class/udc -mindepth 1 -maxdepth 1 \
                -printf 'udc %f\n'
        fi
        if [[ -d /sys/kernel/config/usb_gadget ]]; then
            find /sys/kernel/config/usb_gadget -mindepth 1 -maxdepth 1 \
                -printf 'gadget %f\n'
        fi
        for card in /sys/class/sound/card[0-9]*; do
            [[ -e $card/id ]] || continue
            printf 'card %s ' "$(basename -- "$card")"
            tr -d '\n' < "$card/id"
            printf '\n'
        done
        while IFS=$'\t' read -r _ name _; do
            [[ -n $name ]] && printf 'pw-card %s\n' "$name"
        done < <(pactl list short cards)
        while IFS=$'\t' read -r _ name _; do
            [[ -n $name ]] && printf 'pw-sink %s\n' "$name"
        done < <(pactl list short sinks)
        while IFS=$'\t' read -r _ name _; do
            [[ -n $name ]] && printf 'pw-source %s\n' "$name"
        done < <(pactl list short sources)
    } | sort > "$destination"
}

work_dir=$(mktemp -d /tmp/ds5bridge-native-qualify.XXXXXX)
baseline="$work_dir/baseline"
restored="$work_dir/restored"
qualifier_log="$work_dir/qualifier.log"
snapshot "$baseline"

loaded_vhci=false
loaded_gadget=false
loaded_dependencies=()
qualifier_launcher_pid=
qualifier_pid=
qualifier_waited=false
qualifier_status=

wait_for_qualifier() {
    if [[ $qualifier_waited == true || -z $qualifier_launcher_pid ]]; then
        return
    fi
    if wait "$qualifier_launcher_pid"; then
        qualifier_status=0
    else
        qualifier_status=$?
    fi
    qualifier_waited=true
}

qualifier_launcher_is_running() {
    [[ -n $qualifier_launcher_pid && -e /proc/$qualifier_launcher_pid ]]
}

qualifier_process_is_ours() {
    local executable

    [[ -n $qualifier_pid && -e /proc/$qualifier_pid ]] || return 1
    executable=$(sudo -n realpath -- "/proc/$qualifier_pid/exe" 2>/dev/null) || \
        return 1
    [[ $executable == "$helper" ]] || return 2
}

terminate_qualifier() {
    local attempt state=1

    if [[ $qualifier_waited == true || -z $qualifier_launcher_pid ]]; then
        return
    fi

    if qualifier_process_is_ours; then
        state=0
    else
        state=$?
    fi
    if ((state == 0)); then
        if ! sudo -n kill -TERM "$qualifier_pid"; then
            printf 'could not stop native qualification helper %s\n' \
                "$qualifier_pid" >&2
            return 1
        fi
        for ((attempt = 0; attempt < 300; attempt++)); do
            if qualifier_process_is_ours; then
                sleep 0.05
                continue
            else
                state=$?
            fi
            break
        done
        if ((state == 0)); then
            printf 'native qualification helper did not stop after SIGTERM; killing it\n' >&2
            sudo -n kill -KILL "$qualifier_pid" || return 1
        elif ((state == 2)); then
            printf 'native qualification PID was reused; refusing to signal it\n' >&2
            return 1
        fi
    elif ((state == 2)); then
        printf 'native qualification PID does not identify the launched helper\n' >&2
        return 1
    fi

    wait_for_qualifier
}

show_qualifier_log() {
    if [[ -s $qualifier_log ]]; then
        sed 's/^/native: /' "$qualifier_log"
    fi
}

cleanup() {
    local status=$1
    local cleanup_failed=false

    trap - EXIT INT TERM HUP
    set +e
    terminate_qualifier || cleanup_failed=true
    if [[ -x $helper ]]; then
        sudo -n "$helper" --runtime-dir "$runtime_dir" --recover-only || cleanup_failed=true
    fi
    if [[ $loaded_gadget == true && -d /sys/module/ds5bridge_gadget ]]; then
        sudo -n rmmod ds5bridge_gadget || cleanup_failed=true
    fi
    if [[ $loaded_vhci == true && -d /sys/module/ds5bridge_vhci ]]; then
        sudo -n rmmod ds5bridge_vhci || cleanup_failed=true
    fi
    for ((index = ${#loaded_dependencies[@]} - 1; index >= 0; index--)); do
        dependency=${loaded_dependencies[$index]}
        if [[ -d /sys/module/$dependency ]]; then
            sudo -n rmmod "$dependency" || true
        fi
    done
    udevadm settle --timeout=5 || cleanup_failed=true

    if [[ -e /sys/kernel/config/usb_gadget/ds5bridge_native ]]; then
        printf 'native gadget remained after qualification\n' >&2
        cleanup_failed=true
    fi
    if mountpoint -q "$runtime_dir/functionfs/ds5hid" 2>/dev/null; then
        printf 'FunctionFS remained mounted after qualification\n' >&2
        cleanup_failed=true
    fi
    if find /sys/class/sound/card[0-9]* -maxdepth 1 -name id -type f \
        -exec grep -lqx DS5BridgeInt {} + 2>/dev/null | grep -q .; then
        printf 'internal ALSA card remained after qualification\n' >&2
        cleanup_failed=true
    fi

    restored_matches=false
    for ((attempt = 0; attempt < 100; attempt++)); do
        snapshot "$restored"
        if cmp --silent "$baseline" "$restored"; then
            restored_matches=true
            break
        fi
        sleep 0.05
    done
    if [[ $restored_matches != true ]]; then
        printf 'host object set did not return to baseline:\n' >&2
        diff -u "$baseline" "$restored" >&2 || true
        cleanup_failed=true
    fi
    rm -f -- "$baseline" "$restored" "$qualifier_log"
    rmdir -- "$work_dir" 2>/dev/null || true

    if [[ $cleanup_failed == true ]]; then
        status=1
    fi
    exit "$status"
}
trap 'cleanup $?' EXIT
trap 'cleanup 130' INT
trap 'cleanup 143' TERM
trap 'cleanup 129' HUP

for dependency in libcomposite u_audio usb_f_fs; do
    if [[ ! -d /sys/module/$dependency ]]; then
        sudo -n modprobe "$dependency"
        loaded_dependencies+=("$dependency")
    fi
done
sudo -n insmod "$vhci_module"
loaded_vhci=true
sudo -n insmod "$gadget_module"
loaded_gadget=true

[[ -e /sys/class/udc/ds5bridge-vhci-udc.0 ]] || {
    printf 'project UDC did not appear after module load\n' >&2
    exit 1
}
identity=non-Sony
helper_arguments=(--runtime-dir "$runtime_dir" --seconds "$seconds")
if [[ -n $sony_identity_token ]]; then
    identity=Sony
    helper_arguments+=(--sony-identity-token "$sony_identity_token")
fi
printf 'running %s-second %s native session for %s\n' \
    "$seconds" "$identity" "${hooked[0]}"
{
    sudo -n sh -c \
        'printf "pid %s\n" "$$"; exec "$@"' \
        sh "$helper" "${helper_arguments[@]}"
} >"$qualifier_log" 2>&1 &
qualifier_launcher_pid=$!

ready_deadline=$((SECONDS + ready_timeout))
while ! grep -q '^pid [1-9][0-9]*$' "$qualifier_log" 2>/dev/null; do
    if ! qualifier_launcher_is_running; then
        wait_for_qualifier
        show_qualifier_log >&2
        printf 'native qualification helper exited before publishing its PID (status %s)\n' \
            "${qualifier_status:-unknown}" >&2
        exit 1
    fi
    if ((SECONDS >= ready_deadline)); then
        printf 'native qualification helper did not publish its PID within %d seconds\n' \
            "$ready_timeout" >&2
        exit 1
    fi
    sleep 0.05
done
pid_line=$(grep -m1 '^pid [1-9][0-9]*$' "$qualifier_log")
qualifier_pid=${pid_line#pid }
[[ $qualifier_pid =~ ^[1-9][0-9]*$ ]] || {
    printf 'native qualification helper published an invalid PID: %s\n' \
        "$qualifier_pid" >&2
    exit 1
}

while ! grep -q '^ready ' "$qualifier_log" 2>/dev/null; do
    if ! qualifier_launcher_is_running; then
        wait_for_qualifier
        show_qualifier_log >&2
        printf 'native qualification helper exited before ready (status %s)\n' \
            "${qualifier_status:-unknown}" >&2
        exit 1
    fi
    if ((SECONDS >= ready_deadline)); then
        printf 'native qualification helper was not ready within %d seconds\n' \
            "$ready_timeout" >&2
        exit 1
    fi
    sleep 0.05
done

grep -m1 '^ready ' "$qualifier_log"
printf 'checking host enumeration, Features, %s input reports and HID output\n' \
    "$host_reports"
if ! sudo -n timeout --signal=TERM --kill-after=2s "${host_timeout}s" \
    "$host_checker" --reports "$host_reports"; then
    printf 'host-side native HID qualification failed\n' >&2
    terminate_qualifier || true
    show_qualifier_log >&2
    exit 1
fi

wait_for_qualifier
show_qualifier_log
if ((qualifier_status != 0)); then
    printf 'native qualification helper failed with status %s\n' \
        "$qualifier_status" >&2
    exit 1
fi

printf 'native Bluetooth qualification cycle passed; verifying cleanup\n'
