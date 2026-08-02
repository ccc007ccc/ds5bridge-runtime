//! The bridge daemon.
//!
//! Publishes a control socket, keeps the bridge running, and hands the
//! controller back whatever happens.
//!
//! That last part is not a nicety. While the bridge holds a claim the real
//! controller is invisible to every unprivileged program on the machine, so a
//! daemon that dies without releasing leaves the user with a controller that
//! appears broken and no obvious way to fix it. An early build did exactly
//! that — `systemctl stop` sends `SIGTERM`, whose default action terminates a
//! process without running a single destructor — so the signals are handled
//! here rather than left to their defaults.
//!
//! Usage:
//!
//! ```text
//! ds5bridge-runtime --runtime-dir PATH --state-dir PATH [--control-uid UID]
//!                   [--seconds N] [--no-auto] [--mic]
//!                   [--diagnostic-log PATH] [--quiet]
//! ```

use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ds5bridge_core::telemetry::Metrics;
use ds5bridge_runtime::control::{ControlServer, Telemetry};
use ds5bridge_runtime::{State, Supervisor};

/// How often the loop looks up from waiting. Bounds how long a stop request
/// takes to be noticed; the pumps have their own, similar bound.
const TICK: Duration = Duration::from_millis(100);

/// How often a line is printed. Long enough for the percentiles to mean
/// something, short enough that a user moving the sticks sees it respond.
const REPORT_EVERY: Duration = Duration::from_secs(2);

/// How long to leave a controller alone after a failed attach before trying
/// again, so a controller that cannot be bridged does not become a hot loop.
///
/// Short, because it is also the delay before a *reconnected* controller is
/// bridged again, and every millisecond of that is a window in which
/// something else could open it. The standing claim means the controller is
/// already hidden when it reappears, so this is now belt to that braces
/// rather than the only defence.
const RETRY_AFTER: Duration = Duration::from_millis(500);
const IDLE_DISCONNECT_RETRY: Duration = Duration::from_secs(5);
const BLUEZ_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(3);

struct Options {
    seconds: Option<u64>,
    runtime_dir: std::path::PathBuf,
    state_dir: std::path::PathBuf,
    control_uid: Option<u32>,
    auto: bool,
    microphone: Option<bool>,
    diagnostic_log: Option<std::path::PathBuf>,
    quiet: bool,
}

fn parse_options() -> Result<Options, String> {
    let mut seconds = None;
    let mut runtime_dir = None;
    let mut state_dir = None;
    let mut control_uid = None;
    let mut auto = true;
    let mut microphone = None;
    let mut diagnostic_log = None;
    let mut quiet = false;
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--seconds" => {
                let value = args.next().ok_or("--seconds needs a number")?;
                seconds = Some(value.parse().map_err(|_| "--seconds needs a number")?);
            }
            "--runtime-dir" => {
                runtime_dir = Some(std::path::PathBuf::from(
                    args.next().ok_or("--runtime-dir needs a path")?,
                ));
            }
            "--state-dir" => {
                state_dir = Some(std::path::PathBuf::from(
                    args.next().ok_or("--state-dir needs a path")?,
                ));
            }
            "--control-uid" => {
                control_uid = Some(
                    args.next()
                        .ok_or("--control-uid needs a uid")?
                        .parse()
                        .map_err(|_| "--control-uid needs a uid")?,
                );
            }
            "--no-auto" => auto = false,
            "--mic" => microphone = Some(true),
            "--no-mic" => microphone = Some(false),
            "--diagnostic-log" => {
                diagnostic_log = Some(args.next().ok_or("--diagnostic-log needs a path")?.into());
            }
            "--quiet" => quiet = true,
            "--help" | "-h" => return Err("help".into()),
            // A bare number is kept because it is what every hardware test run
            // so far has used, and breaking it would invalidate the comparison.
            other => match other.parse::<u64>() {
                Ok(value) => seconds = Some(value),
                Err(_) => return Err(format!("unknown option {other}")),
            },
        }
    }
    let runtime_dir = runtime_dir.ok_or("--runtime-dir is required")?;
    let state_dir = state_dir.ok_or("--state-dir is required")?;
    if !runtime_dir.is_absolute() || !state_dir.is_absolute() {
        return Err("--runtime-dir and --state-dir must be absolute".into());
    }
    Ok(Options {
        seconds,
        runtime_dir,
        state_dir,
        control_uid,
        auto,
        microphone,
        diagnostic_log,
        quiet,
    })
}

fn main() -> ExitCode {
    let options = match parse_options() {
        Ok(options) => options,
        Err(message) => {
            if message != "help" {
                eprintln!("{message}");
            }
            eprintln!(
                "usage: ds5bridge-runtime --runtime-dir PATH --state-dir PATH \
                 [--control-uid UID] [--seconds N] [--no-auto] [--mic|--no-mic] \
                 [--diagnostic-log PATH] [--quiet]"
            );
            return if message == "help" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
    };

    // Open the file before claiming the controller. Diagnostic mode must fail
    // closed if its destination is not writable; otherwise a risky test could
    // run while silently collecting nothing.
    let diagnostic_guard = match options.diagnostic_log.as_ref() {
        Some(path) => match ds5bridge_core::diagnostic::install(path) {
            Ok(guard) => Some(guard),
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    ds5bridge_core::diagnostic::record(
        "daemon",
        format_args!(
            "start auto={} mic_override={:?} runtime_dir={} state_dir={} kernel={} boot_id={}",
            options.auto,
            options.microphone,
            options.runtime_dir.display(),
            options.state_dir.display(),
            read_trimmed("/proc/sys/kernel/osrelease"),
            read_trimmed("/proc/sys/kernel/random/boot_id")
        ),
    );

    // Registered before anything is claimed, so there is no window in which a
    // signal arriving would skip the release.
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        if let Err(error) = signal_hook::flag::register(signal, Arc::clone(&stop)) {
            eprintln!("cannot install signal handlers, refusing to claim: {error}");
            return ExitCode::FAILURE;
        }
    }

    let socket_path = options.runtime_dir.join("control.sock");
    let server = match ControlServer::bind(&socket_path, options.control_uid) {
        Ok(server) => Arc::new(server),
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match options.control_uid {
        Some(uid) => println!("control socket at {} (uid {uid})", socket_path.display()),
        None => println!("control socket at {} (service only)", socket_path.display()),
    }

    let metrics = Arc::new(Metrics::new());
    // The native USB composite always includes HID and UAC. Failure of either
    // side aborts the whole session; there is no controller-only fallback.
    let supervisor = Arc::new(Supervisor::with_runtime_dir(
        Arc::clone(&metrics),
        options.runtime_dir.clone(),
    ));
    let settings_path = options.state_dir.join("settings.json");
    let mut saved_settings = match ds5bridge_runtime::control::settings::load(&settings_path) {
        Ok(Some(settings)) => match settings.apply(&supervisor) {
            Ok(()) => {
                ds5bridge_core::diagnostic::record(
                    "settings",
                    format_args!("loaded path={}", settings_path.display()),
                );
                Some(ds5bridge_runtime::control::settings::PersistedSettings::capture(&supervisor))
            }
            Err(error) => {
                eprintln!("cannot apply {}: {error}", settings_path.display());
                ds5bridge_core::diagnostic::record(
                    "settings",
                    format_args!("apply_error path={} error={error}", settings_path.display()),
                );
                Some(ds5bridge_runtime::control::settings::PersistedSettings::capture(&supervisor))
            }
        },
        Ok(None) => None,
        Err(error) => {
            eprintln!("cannot load settings: {error}");
            ds5bridge_core::diagnostic::record(
                "settings",
                format_args!("load_error error={error}"),
            );
            Some(ds5bridge_runtime::control::settings::PersistedSettings::capture(&supervisor))
        }
    };
    if let Some(microphone) = options.microphone {
        supervisor.set_audio(None, None, Some(microphone), None);
    }

    let accept = {
        let server = Arc::clone(&server);
        let supervisor = Arc::clone(&supervisor);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || server.serve(supervisor, stop))
    };

    let start = Instant::now();
    let deadline = options
        .seconds
        .map(|value| start + Duration::from_secs(value));
    let first = metrics.snapshot(0);
    let mut previous = first.clone();
    let mut next_line = Instant::now() + REPORT_EVERY;
    let mut next_attach = Instant::now();
    let mut next_idle_disconnect = Instant::now();
    let mut next_settings_retry = Instant::now();
    let mut idle_disconnect_pending: Option<(String, Instant)> = None;
    let mut announced = String::new();

    let ending = loop {
        if stop.load(Ordering::Relaxed) {
            break "signalled";
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break "time limit reached";
        }

        // Tear down a dead virtual session. The address-scoped claim stays in
        // place so a controller the user turns back on is hidden before Steam
        // can open its fresh nodes; explicit stop still releases it.
        let reaped = supervisor.reap();
        if let Some(reason) = supervisor.take_session_failure() {
            eprintln!("controller session failed: {reason}");
        }
        if reaped {
            if !options.quiet {
                match supervisor.state() {
                    State::Blocked { reason } => {
                        eprintln!("controller session cleanup blocked: {reason}")
                    }
                    _ => println!("controller session ended; waiting for active reconnect"),
                }
            }
            announced.clear();
            ds5bridge_core::diagnostic::record(
                "supervisor",
                format_args!("session_reaped state={}", describe(&supervisor.state())),
            );
        }

        if !supervisor.is_bridged()
            || idle_disconnect_pending
                .as_ref()
                .is_some_and(|(_, since)| since.elapsed() >= IDLE_DISCONNECT_RETRY)
        {
            idle_disconnect_pending = None;
        }

        if idle_disconnect_pending.is_none() && Instant::now() >= next_idle_disconnect {
            if let Some(address) = supervisor.idle_disconnect_due() {
                next_idle_disconnect = Instant::now() + IDLE_DISCONNECT_RETRY;
                ds5bridge_core::diagnostic::record(
                    "power",
                    format_args!("idle_disconnect_requested address={address}"),
                );
                match disconnect_bluetooth(&address) {
                    Ok(()) => {
                        idle_disconnect_pending = Some((address.clone(), Instant::now()));
                        ds5bridge_core::diagnostic::record(
                            "power",
                            format_args!("idle_disconnect_sent address={address}"),
                        );
                    }
                    Err(error) => {
                        eprintln!("cannot disconnect idle controller {address}: {error}");
                        ds5bridge_core::diagnostic::record(
                            "power",
                            format_args!("idle_disconnect_error address={address} error={error}"),
                        );
                    }
                }
            }
        }

        if Instant::now() >= next_settings_retry {
            if let Err(error) = persist_settings(&settings_path, &supervisor, &mut saved_settings) {
                next_settings_retry = Instant::now() + IDLE_DISCONNECT_RETRY;
                eprintln!("cannot save settings: {error}");
                ds5bridge_core::diagnostic::record(
                    "settings",
                    format_args!("save_error error={error}"),
                );
            }
        }

        // Attaching here rather than once at startup is what makes reconnecting
        // work: the daemon outlives any single controller session. Suspension
        // is the exception: a user who just switched the bridge off must not
        // have it switched back on by a timer — stopping un-hides the
        // controller, which would otherwise re-arm this very condition.
        if Instant::now() >= next_attach {
            next_attach = Instant::now() + RETRY_AFTER;
            let controller_state = ds5bridge_runtime::probe_state();
            let controller_available = matches!(controller_state, State::Available { .. });
            let attach_candidate = options.auto
                && !supervisor.is_suspended()
                && !supervisor.is_bridged()
                && controller_available;
            if attach_candidate {
                // The kernel modules and system integration are the downstream
                // product's responsibility. The runtime simply tries to bring
                // up the session; if a precondition is missing, start() fails
                // with a stable error and the loop retries.
                match supervisor.start() {
                    Ok(state) => ds5bridge_core::diagnostic::record(
                        "supervisor",
                        format_args!("auto_attach_ok state={}", describe(&state)),
                    ),
                    Err(error) => {
                        ds5bridge_core::diagnostic::record(
                            "supervisor",
                            format_args!("auto_attach_error error={error}"),
                        );
                        eprintln!("cannot bridge: {error}");
                    }
                }
            }
        }

        if !options.quiet && Instant::now() >= next_line {
            next_line += REPORT_EVERY;
            let now = metrics.snapshot(start.elapsed().as_nanos() as u64);
            let state = describe(&supervisor.state());
            if state != announced {
                announced = state.clone();
                println!("{state}");
            }
            if supervisor.is_bridged() {
                let telemetry = Telemetry::between(&now, &previous);
                print_line(&telemetry);
                ds5bridge_core::diagnostic::record(
                    "telemetry",
                    format_args!(
                        "reports={} rate_hz={:.1} stalls_per_second={:.1} mic_frames={} \
                         mic_decoded={} mic_level={:.4} speaker_frames={} output_reports={} \
                         audio_errors={} errors={}",
                        telemetry.reports,
                        telemetry.rate_hz,
                        telemetry.stalls_per_second,
                        telemetry.mic_frames,
                        telemetry.mic_decoded,
                        telemetry.mic_level,
                        telemetry.speaker_frames,
                        telemetry.output_reports,
                        telemetry.audio_errors,
                        telemetry.errors,
                    ),
                );
            }
            previous = now;
        }

        std::thread::sleep(TICK);
    };

    if let Err(error) = persist_settings(&settings_path, &supervisor, &mut saved_settings) {
        eprintln!("cannot save final settings: {error}");
        ds5bridge_core::diagnostic::record(
            "settings",
            format_args!("final_save_error error={error}"),
        );
    }
    stop.store(true, Ordering::Relaxed);
    let _ = accept.join();

    if !options.quiet {
        let total = metrics.snapshot(start.elapsed().as_nanos() as u64);
        println!("\nstopping: {ending}");
        if total.reports > 0 {
            println!("over the whole run:");
            // Differenced against the snapshot taken before the first report,
            // so this is the average of the run rather than of its last window.
            print_line(&Telemetry::between(&total, &first));
        }
    }

    // Stopping releases the claim and destroys the virtual device, so the
    // controller comes back however this program ended.
    let release = supervisor.stop();
    drop(server);
    let exit = match release {
        Ok(_) => {
            ds5bridge_core::diagnostic::record("daemon", "controller_release_ok");
            println!("controller handed back");
            ExitCode::SUCCESS
        }
        Err(error) => {
            ds5bridge_core::diagnostic::record(
                "daemon",
                format_args!("controller_release_error error={error}"),
            );
            eprintln!("controller release failed and will be retried during shutdown: {error}");
            ExitCode::FAILURE
        }
    };
    if let Some(guard) = diagnostic_guard.as_ref() {
        ds5bridge_core::diagnostic::record(
            "diagnostic",
            format_args!("shutdown dropped_records={}", guard.dropped()),
        );
    }
    exit
}

fn disconnect_bluetooth(address: &str) -> Result<(), String> {
    let mut child = Command::new("bluetoothctl")
        .args(["disconnect", address])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("start bluetoothctl: {error}"))?;
    let deadline = Instant::now() + BLUEZ_DISCONNECT_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("bluetoothctl exited with {status}")),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "bluetoothctl did not finish within {} seconds",
                    BLUEZ_DISCONNECT_TIMEOUT.as_secs()
                ));
            }
            Err(error) => return Err(format!("wait for bluetoothctl: {error}")),
        }
    }
}

fn persist_settings(
    path: &std::path::Path,
    supervisor: &Supervisor,
    saved: &mut Option<ds5bridge_runtime::control::settings::PersistedSettings>,
) -> Result<bool, String> {
    let current = ds5bridge_runtime::control::settings::PersistedSettings::capture(supervisor);
    if saved.as_ref() == Some(&current) {
        return Ok(false);
    }
    ds5bridge_runtime::control::settings::save(path, &current)?;
    ds5bridge_core::diagnostic::record("settings", format_args!("saved path={}", path.display()));
    *saved = Some(current);
    Ok(true)
}

fn read_trimmed(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|value| value.trim().to_owned())
        .unwrap_or_else(|error| format!("unavailable:{error}"))
}

fn describe(state: &State) -> String {
    match state {
        State::NoController => "no Bluetooth DualSense is connected".into(),
        State::Available { hidraw } => format!("controller at {}, not bridged", hidraw.display()),
        State::Bridged {
            real_mac,
            virtual_mac,
        } => format!("bridging {real_mac} as {virtual_mac}"),
        State::Blocked { reason } => format!("blocked: {reason}"),
    }
}

fn print_line(telemetry: &Telemetry) {
    println!(
        "  {:6.1} Hz  {:<7}  gap p50 {:>7} p99 {:>7}  bridge p50 {:>7} p99 {:>7}  \
         stalls/s {:>4.1}  reports {:<8} mic {:<5} out {:<4} bad {}",
        telemetry.rate_hz,
        telemetry.link,
        fmt(telemetry.gap_p50_ns),
        fmt(telemetry.gap_p99_ns),
        fmt(telemetry.bridge_p50_ns),
        fmt(telemetry.bridge_p99_ns),
        telemetry.stalls_per_second,
        telemetry.reports,
        telemetry.mic_frames,
        telemetry.output_reports,
        telemetry.errors,
    );
}

fn fmt(value: Option<u64>) -> String {
    match value {
        Some(nanos) if nanos >= 1_000_000 => format!("{:.2}ms", nanos as f64 / 1e6),
        Some(nanos) if nanos >= 1_000 => format!("{:.0}us", nanos as f64 / 1e3),
        Some(nanos) => format!("{nanos}ns"),
        None => "over".into(),
    }
}
