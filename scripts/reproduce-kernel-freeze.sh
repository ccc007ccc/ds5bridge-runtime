#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$script_dir/.." && pwd)
kernel_repo=${DS5BRIDGE_KERNEL_REPO:-"$repo_dir/../ds5bridge-kernel"}
diagnostic="$script_dir/run-host-diagnostic.sh"
host_checker="$repo_dir/target/release/ds5-native-host-check"
socket=/run/ds5bridge/control.sock
stage=sequence
seconds=15
execute=false
target_id=
output_dir=

usage() {
    printf '%s\n' \
        'usage: reproduce-kernel-freeze.sh [--stage NAME] [--seconds N]' \
        '       [--target ID] [--output-dir DIR] [--run]' \
        '' \
        'Stages: enumerate, hid, microphone, hid-microphone, endpoint-toggle,' \
        '        hid-control, full-duplex, sequence' \
        '' \
        'The default is a dry run: it prints the selected workload and never' \
        'loads a module. --run explicitly starts the persistent diagnostic' \
        'collector and the selected bounded workload.'
}

require_value() {
    if (($# < 2)) || [[ -z $2 ]]; then
        printf '%s requires a value\n' "$1" >&2
        exit 2
    fi
}

while (($#)); do
    case $1 in
        --stage)
            require_value "$@"
            stage=$2
            shift 2
            ;;
        --seconds)
            require_value "$@"
            seconds=$2
            shift 2
            ;;
        --target)
            require_value "$@"
            target_id=$2
            shift 2
            ;;
        --output-dir)
            require_value "$@"
            output_dir=$2
            shift 2
            ;;
        --run)
            execute=true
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

case $stage in
    enumerate|hid|microphone|hid-microphone|endpoint-toggle|hid-control|full-duplex|sequence) ;;
    *)
        printf 'unknown reproduction stage: %s\n' "$stage" >&2
        usage >&2
        exit 2
        ;;
esac
[[ $seconds =~ ^[1-9][0-9]*$ ]] || {
    printf -- '--seconds must be a positive integer\n' >&2
    exit 2
}

describe_stage() {
    case $1 in
        enumerate) printf 'enumeration and normal idle host polling' ;;
        hid) printf 'sustained HID input with one Feature/output verification' ;;
        microphone) printf 'host microphone ISO IN capture' ;;
        hid-microphone) printf 'sustained HID plus microphone capture' ;;
        endpoint-toggle) printf 'repeated playback/capture alternate-setting open and close' ;;
        hid-control) printf 'repeated Feature GET, HID input and HID OUT churn' ;;
        full-duplex) printf 'HID/control churn plus four-channel OUT and two-channel IN' ;;
        sequence) printf 'all stages in escalating order' ;;
    esac
}

printf 'selected stage: %s (%s)\n' "$stage" "$(describe_stage "$stage")"
printf 'duration: %s seconds per stage\n' "$seconds"
if [[ $execute != true ]]; then
    printf '%s\n' \
        'dry run only: no module was loaded and no controller state was changed.' \
        'Pass --run only when a host-freeze reproduction is intended.'
    exit 0
fi

for command in aplay arecord date find jq python3 readlink realpath sed sleep sudo \
    sync timeout touch udevadm uname; do
    command -v "$command" >/dev/null || {
        printf 'required command is missing: %s\n' "$command" >&2
        exit 2
    }
done
[[ -x $diagnostic ]] || {
    printf 'diagnostic launcher is not executable: %s\n' "$diagnostic" >&2
    exit 2
}
[[ -x $host_checker ]] || {
    printf 'host checker is not executable: %s\n' "$host_checker" >&2
    exit 2
}
sudo -n true 2>/dev/null || {
    printf 'sudo credentials are not cached; run sudo -v first\n' >&2
    exit 2
}

kernel_repo=$(realpath -- "$kernel_repo")
if [[ -z $output_dir ]]; then
    stamp=$(date +%Y%m%d-%H%M%S)
    output_dir="$kernel_repo/artifacts/host-reproduction-${stamp}-${stage}"
fi
if [[ -e $output_dir || -L $output_dir ]]; then
    printf 'output path already exists: %s\n' "$output_dir" >&2
    exit 1
fi

diagnostic_pid=
workload_pids=()

# shellcheck disable=SC2317  # Invoked from the EXIT/signal cleanup path.
stop_workloads() {
    local pid

    for pid in "${workload_pids[@]}"; do
        if [[ -n $pid && -e /proc/$pid ]]; then
            kill -TERM "$pid" 2>/dev/null || true
        fi
    done
    for pid in "${workload_pids[@]}"; do
        [[ -z $pid ]] || wait "$pid" 2>/dev/null || true
    done
    workload_pids=()
}

# shellcheck disable=SC2317  # Registered below as the EXIT trap.
cleanup() {
    local status=$?

    trap - EXIT INT TERM HUP
    set +e
    stop_workloads
    if [[ -n ${diagnostic_pid:-} && -e /proc/$diagnostic_pid ]]; then
        kill -TERM "$diagnostic_pid" 2>/dev/null || true
    fi
    [[ -z ${diagnostic_pid:-} ]] || wait "$diagnostic_pid" 2>/dev/null || true
    if [[ -d $output_dir ]]; then
        sync "$output_dir"
        printf 'reproduction evidence: %s\n' "$output_dir"
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

diagnostic_args=(--until-stopped --no-microphone --output-dir "$output_dir")
if [[ -n $target_id ]]; then
    diagnostic_args+=(--target "$target_id")
fi
"$diagnostic" "${diagnostic_args[@]}" &
diagnostic_pid=$!

wait_for_path() {
    local label=$1
    local path=$2
    local attempt

    for ((attempt = 0; attempt < 400; attempt++)); do
        [[ -e /proc/$diagnostic_pid ]] || {
            printf 'diagnostic launcher exited while waiting for %s\n' "$label" >&2
            return 1
        }
        [[ -e $path || -S $path ]] && return 0
        sleep 0.05
    done
    printf 'timed out waiting for %s at %s\n' "$label" "$path" >&2
    return 1
}

control_request() {
    local method=$1
    local params=$2
    local payload

    payload=$(jq -cn --arg method "$method" --argjson params "$params" \
        '{id:1, method:$method, params:$params}')
    python3 - "$socket" "$payload" <<'PY'
import json
import socket
import sys

path, payload = sys.argv[1:]
client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
client.settimeout(3.0)
client.connect(path)
client.sendall(payload.encode() + b"\n")
buffer = b""
while True:
    chunk = client.recv(65536)
    if not chunk:
        raise SystemExit("control socket closed before response id 1")
    buffer += chunk
    while b"\n" in buffer:
        line, buffer = buffer.split(b"\n", 1)
        message = json.loads(line)
        if message.get("id") == 1:
            print(json.dumps(message, separators=(",", ":")))
            raise SystemExit(0)
PY
}

wait_for_bridge() {
    local attempt
    local response

    for ((attempt = 0; attempt < 400; attempt++)); do
        [[ -e /proc/$diagnostic_pid ]] || {
            printf 'diagnostic launcher exited before the bridge became ready\n' >&2
            return 1
        }
        response=$(control_request status '{}') || true
        if [[ -n $response && $(jq -r '.result.state // empty' <<< "$response") == bridged ]]; then
            return 0
        fi
        sleep 0.05
    done
    printf 'native bridge did not become ready\n' >&2
    return 1
}

wait_for_path 'control socket' "$socket"
wait_for_bridge
output_dir=$(realpath -- "$output_dir")
workload_log="$output_dir/workload.log"
touch "$workload_log"

mark() {
    printf '%s boot_id=%s %s\n' \
        "$(date --iso-8601=ns)" \
        "$(< /proc/sys/kernel/random/boot_id)" "$*" >> "$workload_log"
    sync "$workload_log"
}

set_audio() {
    local mic=$1
    local response

    response=$(control_request audio.set \
        "$(jq -cn --argjson mic "$mic" '{speaker:false, mic:$mic}')")
    printf '%s\n' "$response" >> "$workload_log"
    [[ $(jq -r '.result.audio.speaker' <<< "$response") == false ]]
    [[ $(jq -r '.result.audio.mic' <<< "$response") == "$mic" ]]
    sync "$workload_log"
}

find_project_usb() {
    local product_file
    local device
    local real
    local -a found=()

    shopt -s nullglob
    for product_file in /sys/bus/usb/devices/*/idProduct; do
        device=${product_file%/idProduct}
        [[ -r $device/idVendor ]] || continue
        [[ $(< "$device/idVendor") == 054c && $(< "$product_file") == 0ce6 ]] || continue
        real=$(readlink -f "$device")
        [[ $real == /sys/devices/platform/ds5bridge-vhci-hcd.0/* ]] || continue
        found+=("$real")
    done
    shopt -u nullglob
    [[ ${#found[@]} -eq 1 ]] || {
        printf 'expected one project DualSense USB device, found %d\n' \
            "${#found[@]}" >&2
        return 1
    }
    printf '%s\n' "${found[0]}"
}

find_host_card() {
    local usb_real=$1
    local card
    local card_real
    local -a found=()

    shopt -s nullglob
    for card in /sys/class/sound/card[0-9]*; do
        card_real=$(readlink -f "$card")
        if [[ $card_real == "$usb_real/"* ]]; then
            found+=("${card##*/card}")
        fi
    done
    shopt -u nullglob
    [[ ${#found[@]} -eq 1 ]] || {
        printf 'expected one project host ALSA card, found %d\n' \
            "${#found[@]}" >&2
        return 1
    }
    [[ -c /dev/snd/pcmC${found[0]}D0p && -c /dev/snd/pcmC${found[0]}D0c ]] || {
        printf 'project host PCM nodes are incomplete for card %s\n' "${found[0]}" >&2
        return 1
    }
    printf '%s\n' "${found[0]}"
}

wait_for_project_usb() {
    local attempt
    local value

    for ((attempt = 0; attempt < 200; attempt++)); do
        value=$(find_project_usb 2>/dev/null) && {
            printf '%s\n' "$value"
            return 0
        }
        [[ -e /proc/$diagnostic_pid ]] || return 1
        sleep 0.05
    done
    printf 'project DualSense USB device did not settle\n' >&2
    return 1
}

wait_for_host_card() {
    local usb_real=$1
    local attempt
    local value

    for ((attempt = 0; attempt < 200; attempt++)); do
        value=$(find_host_card "$usb_real" 2>/dev/null) && {
            printf '%s\n' "$value"
            return 0
        }
        [[ -e /proc/$diagnostic_pid ]] || return 1
        sleep 0.05
    done
    printf 'project host ALSA card did not settle\n' >&2
    return 1
}

usb_device=$(wait_for_project_usb)
host_card=$(wait_for_host_card "$usb_device")
udevadm info --query=all --path="$usb_device" > "$output_dir/project-usb-udev.txt"
{
    printf 'usb_device=%s\n' "$usb_device"
    printf 'host_card=%s\n' "$host_card"
    printf 'kernel=%s\n' "$(uname -r)"
    for name in panic panic_on_oops softlockup_panic hardlockup_panic watchdog_thresh; do
        printf '%s=%s\n' "$name" "$(< "/proc/sys/kernel/$name")"
    done
} >> "$workload_log"
sync "$output_dir"

run_host_checker() {
    local reports=$1
    local log=$2

    # Only device access needs root; keep the workload log user-owned.
    # shellcheck disable=SC2024
    sudo -n timeout --signal=TERM --kill-after=2s "$((seconds + 15))s" \
        "$host_checker" --reports "$reports" >> "$log" 2>&1
}

run_hid_churn() {
    local duration=$1
    local log=$2
    local deadline=$((SECONDS + duration))
    local iterations=0

    while ((SECONDS < deadline)); do
        # Only device access needs root; keep the workload log user-owned.
        # shellcheck disable=SC2024
        sudo -n timeout --signal=TERM --kill-after=1s 5s \
            "$host_checker" --reports 1 >> "$log" 2>&1
        ((++iterations))
    done
    printf 'hid_control_iterations=%d\n' "$iterations" >> "$log"
}

wait_workload() {
    local pid=$1
    local label=$2
    local log=$3

    if ! wait "$pid"; then
        printf '%s failed; log follows:\n' "$label" >&2
        sed -n '1,160p' "$log" >&2
        return 1
    fi
}

run_stage() {
    local name=$1
    local duration=$2
    local log="$output_dir/workload-${name}.log"
    local reports
    local started
    local elapsed
    local remaining
    local capture_pid
    local playback_pid
    local hid_pid
    local deadline
    local cycles=0

    : > "$log"
    mark "stage_begin=$name duration=$duration description=$(describe_stage "$name")"
    case $name in
        enumerate)
            set_audio false
            sleep "$duration"
            ;;
        hid)
            set_audio false
            reports=$((duration * 300))
            ((reports >= 64)) || reports=64
            started=$SECONDS
            run_host_checker "$reports" "$log"
            elapsed=$((SECONDS - started))
            remaining=$((duration - elapsed))
            ((remaining <= 0)) || sleep "$remaining"
            ;;
        microphone)
            set_audio true
            timeout --signal=TERM --kill-after=2s "$((duration + 10))s" \
                arecord -q --fatal-errors -D "hw:${host_card},0" -t raw \
                    -f S16_LE -c 2 -r 48000 -d "$duration" /dev/null \
                >> "$log" 2>&1
            ;;
        hid-microphone)
            set_audio true
            timeout --signal=TERM --kill-after=2s "$((duration + 10))s" \
                arecord -q --fatal-errors -D "hw:${host_card},0" -t raw \
                    -f S16_LE -c 2 -r 48000 -d "$duration" /dev/null \
                >> "$log" 2>&1 &
            capture_pid=$!
            workload_pids+=("$capture_pid")
            reports=$((duration * 300))
            ((reports >= 64)) || reports=64
            run_host_checker "$reports" "$log"
            wait_workload "$capture_pid" 'microphone capture' "$log"
            workload_pids=()
            ;;
        endpoint-toggle)
            set_audio true
            deadline=$((SECONDS + duration))
            while ((SECONDS < deadline && cycles < duration * 100)); do
                timeout --signal=TERM --kill-after=1s 3s \
                    arecord -q --fatal-errors -D "hw:${host_card},0" -t raw \
                        -f S16_LE -c 2 -r 48000 -s 480 /dev/null \
                    >> "$log" 2>&1 &
                capture_pid=$!
                timeout --signal=TERM --kill-after=1s 3s \
                    aplay -q --fatal-errors -D "hw:${host_card},0" -t raw \
                        -f S16_LE -c 4 -r 48000 -s 480 /dev/zero \
                    >> "$log" 2>&1 &
                playback_pid=$!
                workload_pids+=("$capture_pid" "$playback_pid")
                wait_workload "$capture_pid" 'capture endpoint toggle' "$log"
                wait_workload "$playback_pid" 'playback endpoint toggle' "$log"
                workload_pids=()
                ((++cycles))
            done
            printf 'endpoint_toggle_cycles=%d\n' "$cycles" >> "$log"
            ;;
        hid-control)
            set_audio false
            run_hid_churn "$duration" "$log"
            ;;
        full-duplex)
            set_audio true
            timeout --signal=TERM --kill-after=2s "$((duration + 10))s" \
                arecord -q --fatal-errors -D "hw:${host_card},0" -t raw \
                    -f S16_LE -c 2 -r 48000 -d "$duration" /dev/null \
                >> "$log" 2>&1 &
            capture_pid=$!
            timeout --signal=TERM --kill-after=2s "$((duration + 10))s" \
                aplay -q --fatal-errors -D "hw:${host_card},0" -t raw \
                    -f S16_LE -c 4 -r 48000 -d "$duration" /dev/zero \
                >> "$log" 2>&1 &
            playback_pid=$!
            run_hid_churn "$duration" "$log" &
            hid_pid=$!
            workload_pids+=("$capture_pid" "$playback_pid" "$hid_pid")
            wait_workload "$capture_pid" 'full-duplex capture' "$log"
            wait_workload "$playback_pid" 'full-duplex playback' "$log"
            wait_workload "$hid_pid" 'full-duplex HID/control churn' "$log"
            workload_pids=()
            ;;
    esac
    [[ -e /proc/$diagnostic_pid ]] || {
        printf 'diagnostic launcher exited during stage %s\n' "$name" >&2
        return 1
    }
    sync "$log"
    mark "stage_end=$name"
}

if [[ $stage == sequence ]]; then
    for current in enumerate hid microphone hid-microphone endpoint-toggle hid-control full-duplex; do
        run_stage "$current" "$seconds"
    done
else
    run_stage "$stage" "$seconds"
fi

mark 'reproduction_complete=true'
kill -TERM "$diagnostic_pid"
if wait "$diagnostic_pid"; then
    diagnostic_status=0
else
    diagnostic_status=$?
fi
diagnostic_pid=
if ((diagnostic_status == 143)); then
    diagnostic_status=0
fi
exit "$diagnostic_status"
