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
//! ds5bridged [--seconds N] [--socket PATH] [--no-auto] [--mic]
//!             [--diagnostic-log PATH] [--quiet]
//! ```

use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ds5_bridge::{State, Supervisor};
use ds5_control::{ControlServer, Telemetry};
use ds5_kernel_manager::transaction::CandidateSource;
use ds5_telemetry::Metrics;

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
const BUILD_USER_RETRY: Duration = Duration::from_secs(5);
const BLUEZ_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug)]
struct KernelAutoLoader {
    policy: ds5_control::lifecycle::LoadPolicy,
    startup_pending: bool,
    controller_candidate_attempted: Option<String>,
}

impl KernelAutoLoader {
    fn new(policy: ds5_control::lifecycle::LoadPolicy) -> Self {
        Self {
            policy,
            startup_pending: policy == ds5_control::lifecycle::LoadPolicy::Startup,
            controller_candidate_attempted: None,
        }
    }

    fn observe_policy(&mut self, policy: ds5_control::lifecycle::LoadPolicy) {
        if policy == self.policy {
            return;
        }
        self.policy = policy;
        self.startup_pending = policy == ds5_control::lifecycle::LoadPolicy::Startup;
        self.controller_candidate_attempted = None;
    }

    fn startup_decision(
        &mut self,
        operation_running: bool,
        runtime_missing: bool,
        candidate: Option<&str>,
    ) -> Option<CandidateSource> {
        if self.policy != ds5_control::lifecycle::LoadPolicy::Startup
            || !self.startup_pending
            || operation_running
        {
            return None;
        }

        // Startup means once per service start or transition into this policy.
        // A candidate installed later remains an explicit user action.
        self.startup_pending = false;
        (runtime_missing && candidate.is_some()).then_some(CandidateSource::LastKnownGood)
    }

    fn controller_decision(
        &mut self,
        controller_available: bool,
        operation_running: bool,
        runtime_missing: bool,
        candidate: Option<&str>,
    ) -> Option<CandidateSource> {
        if !controller_available {
            self.controller_candidate_attempted = None;
            return None;
        }
        if self.policy != ds5_control::lifecycle::LoadPolicy::Controller
            || operation_running
            || !runtime_missing
        {
            return None;
        }

        let candidate = candidate?;
        if self.controller_candidate_attempted.as_deref() == Some(candidate) {
            return None;
        }

        // Record before executing so a failing module load cannot become a
        // 2 Hz retry loop. Reconnect, policy change, candidate change, or an
        // explicit UI request is required before another attempt.
        self.controller_candidate_attempted = Some(candidate.to_owned());
        Some(CandidateSource::Selected)
    }
}

struct Options {
    seconds: Option<u64>,
    socket: std::path::PathBuf,
    auto: bool,
    microphone: Option<bool>,
    diagnostic_log: Option<std::path::PathBuf>,
    quiet: bool,
}

fn parse_options() -> Result<Options, String> {
    let mut options = Options {
        seconds: None,
        socket: ds5_control::SOCKET_PATH.into(),
        auto: true,
        microphone: None,
        diagnostic_log: None,
        quiet: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--seconds" => {
                let value = args.next().ok_or("--seconds needs a number")?;
                options.seconds = Some(value.parse().map_err(|_| "--seconds needs a number")?);
            }
            "--socket" => {
                options.socket = args.next().ok_or("--socket needs a path")?.into();
            }
            "--no-auto" => options.auto = false,
            "--mic" => options.microphone = Some(true),
            "--no-mic" => options.microphone = Some(false),
            "--diagnostic-log" => {
                options.diagnostic_log =
                    Some(args.next().ok_or("--diagnostic-log needs a path")?.into());
            }
            "--quiet" => options.quiet = true,
            "--help" | "-h" => return Err("help".into()),
            // A bare number is kept because it is what every hardware test run
            // so far has used, and breaking it would invalidate the comparison.
            other => match other.parse::<u64>() {
                Ok(value) => options.seconds = Some(value),
                Err(_) => return Err(format!("unknown option {other}")),
            },
        }
    }
    Ok(options)
}

fn main() -> ExitCode {
    let options = match parse_options() {
        Ok(options) => options,
        Err(message) => {
            if message != "help" {
                eprintln!("{message}");
            }
            eprintln!(
                "usage: ds5bridged [--seconds N] [--socket PATH] [--no-auto] [--mic|--no-mic] \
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
        Some(path) => match ds5_diagnostic::install(path) {
            Ok(guard) => Some(guard),
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    ds5_diagnostic::record(
        "daemon",
        format_args!(
            "start auto={} mic_override={:?} socket={} kernel={} boot_id={}",
            options.auto,
            options.microphone,
            options.socket.display(),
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

    let owner = ds5_control::desktop_user();
    let server = match ControlServer::bind(&options.socket, owner) {
        Ok(server) => Arc::new(server),
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match owner {
        Some(uid) => println!("control socket at {} (uid {uid})", options.socket.display()),
        None => println!(
            "control socket at {} (root only: no desktop session found)",
            options.socket.display()
        ),
    }

    let lifecycle_path = std::env::var_os("DS5BRIDGE_LIFECYCLE_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| ds5_control::lifecycle::SETTINGS_PATH.into());
    let lifecycle = match ds5_control::lifecycle::Lifecycle::open_for_user(&lifecycle_path, owner) {
        Ok(lifecycle) => Arc::new(lifecycle),
        Err(error) => {
            eprintln!("cannot initialize kernel lifecycle state: {error}");
            return ExitCode::FAILURE;
        }
    };

    let metrics = Arc::new(Metrics::new());
    // The native USB composite always includes HID and UAC. Failure of either
    // side aborts the whole session; there is no controller-only fallback.
    let supervisor = Arc::new(Supervisor::new(Arc::clone(&metrics)));
    let settings_path = std::env::var_os("DS5BRIDGE_SETTINGS_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| ds5_control::settings::SETTINGS_PATH.into());
    let mut saved_settings = match ds5_control::settings::load(&settings_path) {
        Ok(Some(settings)) => match settings.apply(&supervisor) {
            Ok(()) => {
                ds5_diagnostic::record(
                    "settings",
                    format_args!("loaded path={}", settings_path.display()),
                );
                Some(ds5_control::settings::PersistedSettings::capture(
                    &supervisor,
                ))
            }
            Err(error) => {
                eprintln!("cannot apply {}: {error}", settings_path.display());
                ds5_diagnostic::record(
                    "settings",
                    format_args!("apply_error path={} error={error}", settings_path.display()),
                );
                Some(ds5_control::settings::PersistedSettings::capture(
                    &supervisor,
                ))
            }
        },
        Ok(None) => None,
        Err(error) => {
            eprintln!("cannot load settings: {error}");
            ds5_diagnostic::record("settings", format_args!("load_error error={error}"));
            Some(ds5_control::settings::PersistedSettings::capture(
                &supervisor,
            ))
        }
    };
    if let Some(microphone) = options.microphone {
        supervisor.set_audio(None, None, Some(microphone), None);
    }

    let accept = {
        let server = Arc::clone(&server);
        let supervisor = Arc::clone(&supervisor);
        let lifecycle = Arc::clone(&lifecycle);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || server.serve(supervisor, lifecycle, stop))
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
    let mut next_build_user_probe = Instant::now();
    let mut build_user_ready = lifecycle.build_user_available();
    let mut idle_disconnect_pending: Option<(String, Instant)> = None;
    let mut announced = String::new();
    let mut announced_integration_error: Option<String> = None;
    let mut kernel_auto_loader = KernelAutoLoader::new(lifecycle.load_policy());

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
        if supervisor.reap() && !options.quiet {
            match supervisor.state() {
                State::Blocked { reason } => {
                    eprintln!("controller session cleanup blocked: {reason}")
                }
                _ => println!("controller session ended; waiting for active reconnect"),
            }
            announced.clear();
            ds5_diagnostic::record(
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
                ds5_diagnostic::record(
                    "power",
                    format_args!("idle_disconnect_requested address={address}"),
                );
                match disconnect_bluetooth(&address) {
                    Ok(()) => {
                        idle_disconnect_pending = Some((address.clone(), Instant::now()));
                        ds5_diagnostic::record(
                            "power",
                            format_args!("idle_disconnect_sent address={address}"),
                        );
                    }
                    Err(error) => {
                        eprintln!("cannot disconnect idle controller {address}: {error}");
                        ds5_diagnostic::record(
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
                ds5_diagnostic::record("settings", format_args!("save_error error={error}"));
            }
        }

        if !build_user_ready && Instant::now() >= next_build_user_probe {
            next_build_user_probe = Instant::now() + BUILD_USER_RETRY;
            build_user_ready = lifecycle.set_build_user_if_missing(ds5_control::desktop_user());
            if build_user_ready {
                ds5_diagnostic::record(
                    "kernel",
                    "rootless local-build user became available after daemon startup",
                );
            }
        }

        let load_policy = lifecycle.load_policy();
        kernel_auto_loader.observe_policy(load_policy);
        let startup_candidate = lifecycle.candidate_manifest(CandidateSource::LastKnownGood);
        if let Some(source) = kernel_auto_loader.startup_decision(
            lifecycle.operation_running(),
            lifecycle.runtime_bundle().empty_for_load(),
            startup_candidate.as_deref(),
        ) {
            debug_assert_eq!(source, CandidateSource::LastKnownGood);
            match lifecycle.load_kernel(source) {
                Ok(attempt) => ds5_diagnostic::record(
                    "kernel",
                    format_args!("startup_load_ok manifest={}", attempt.manifest_sha256),
                ),
                Err(error) => {
                    eprintln!("cannot load known-good kernel bundle: {error}");
                    ds5_diagnostic::record(
                        "kernel",
                        format_args!("startup_load_error error={error}"),
                    );
                }
            }
        }

        // Attaching here rather than once at startup is what makes reconnecting
        // work: the daemon outlives any single controller session. Suspension
        // is the exception: a user who just switched the bridge off must not
        // have it switched back on by a timer — stopping un-hides the
        // controller, which would otherwise re-arm this very condition.
        if Instant::now() >= next_attach {
            next_attach = Instant::now() + RETRY_AFTER;
            let controller_state = ds5_bridge::probe_state();
            let controller_available = matches!(controller_state, State::Available { .. });
            let selected_candidate = lifecycle.candidate_manifest(CandidateSource::Selected);
            if let Some(source) = kernel_auto_loader.controller_decision(
                controller_available,
                lifecycle.operation_running(),
                lifecycle.runtime_bundle().empty_for_load(),
                selected_candidate.as_deref(),
            ) {
                debug_assert_eq!(source, CandidateSource::Selected);
                match lifecycle.load_kernel(source) {
                    Ok(attempt) => ds5_diagnostic::record(
                        "kernel",
                        format_args!("controller_load_ok manifest={}", attempt.manifest_sha256),
                    ),
                    Err(error) => {
                        eprintln!("cannot load selected kernel bundle: {error}");
                        ds5_diagnostic::record(
                            "kernel",
                            format_args!("controller_load_error error={error}"),
                        );
                    }
                }
            }
            let attach_candidate = options.auto
                && lifecycle.runtime_bundle().can_attach()
                && !supervisor.is_suspended()
                && !supervisor.is_bridged()
                && controller_available;
            if attach_candidate {
                match lifecycle.integration_ready_for_bridge() {
                    Ok(true) => {
                        announced_integration_error = None;
                        match lifecycle.start_bridge(&supervisor) {
                            Ok(state) => ds5_diagnostic::record(
                                "supervisor",
                                format_args!("auto_attach_ok state={}", describe(&state)),
                            ),
                            Err(error) => {
                                ds5_diagnostic::record(
                                    "supervisor",
                                    format_args!("auto_attach_error error={error}"),
                                );
                                eprintln!("cannot bridge: {error}");
                            }
                        }
                    }
                    Ok(false) => {
                        // A fresh install or userspace update deliberately
                        // waits here until the separately confirmed service
                        // refresh completes. Do not contend on the bootstrap
                        // lock or fill the journal with an expected state.
                        announced_integration_error = None;
                    }
                    Err(error) => {
                        if announced_integration_error.as_deref() != Some(error.as_str()) {
                            ds5_diagnostic::record(
                                "supervisor",
                                format_args!("integration_gate_error error={error}"),
                            );
                            eprintln!("cannot verify bridge integration: {error}");
                            announced_integration_error = Some(error);
                        }
                    }
                }
            } else {
                announced_integration_error = None;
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
                ds5_diagnostic::record(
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
        ds5_diagnostic::record("settings", format_args!("final_save_error error={error}"));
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
            ds5_diagnostic::record("daemon", "controller_release_ok");
            println!("controller handed back");
            ExitCode::SUCCESS
        }
        Err(error) => {
            ds5_diagnostic::record(
                "daemon",
                format_args!("controller_release_error error={error}"),
            );
            eprintln!("controller release failed and will be retried during shutdown: {error}");
            ExitCode::FAILURE
        }
    };
    if let Some(guard) = diagnostic_guard.as_ref() {
        ds5_diagnostic::record(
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
    saved: &mut Option<ds5_control::settings::PersistedSettings>,
) -> Result<bool, String> {
    let current = ds5_control::settings::PersistedSettings::capture(supervisor);
    if saved.as_ref() == Some(&current) {
        return Ok(false);
    }
    ds5_control::settings::save(path, &current)?;
    ds5_diagnostic::record("settings", format_args!("saved path={}", path.display()));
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

#[cfg(test)]
mod tests {
    use super::*;
    use ds5_control::lifecycle::LoadPolicy;

    #[test]
    fn startup_waits_for_an_active_job_then_uses_only_known_good_once() {
        let mut loader = KernelAutoLoader::new(LoadPolicy::Startup);

        assert_eq!(
            loader.startup_decision(true, true, Some("known-good")),
            None
        );
        assert_eq!(
            loader.startup_decision(false, true, Some("known-good")),
            Some(CandidateSource::LastKnownGood)
        );
        assert_eq!(
            loader.startup_decision(false, true, Some("known-good")),
            None
        );
    }

    #[test]
    fn startup_without_a_ready_candidate_does_not_load_one_installed_later() {
        let mut loader = KernelAutoLoader::new(LoadPolicy::Startup);

        assert_eq!(loader.startup_decision(false, true, None), None);
        assert_eq!(
            loader.startup_decision(false, true, Some("installed-later")),
            None
        );
    }

    #[test]
    fn controller_policy_attempts_each_candidate_once_per_connection() {
        let mut loader = KernelAutoLoader::new(LoadPolicy::Controller);

        assert_eq!(
            loader.controller_decision(true, false, true, Some("first")),
            Some(CandidateSource::Selected)
        );
        assert_eq!(
            loader.controller_decision(true, false, true, Some("first")),
            None
        );
        assert_eq!(
            loader.controller_decision(true, false, true, Some("second")),
            Some(CandidateSource::Selected)
        );
        assert_eq!(
            loader.controller_decision(false, false, true, Some("second")),
            None
        );
        assert_eq!(
            loader.controller_decision(true, false, true, Some("second")),
            Some(CandidateSource::Selected)
        );
    }

    #[test]
    fn controller_policy_does_not_consume_an_attempt_while_busy() {
        let mut loader = KernelAutoLoader::new(LoadPolicy::Controller);

        assert_eq!(
            loader.controller_decision(true, true, true, Some("selected")),
            None
        );
        assert_eq!(
            loader.controller_decision(true, false, true, Some("selected")),
            Some(CandidateSource::Selected)
        );
    }

    #[test]
    fn changing_policy_rearms_only_the_new_policy() {
        let mut loader = KernelAutoLoader::new(LoadPolicy::Manual);

        assert_eq!(
            loader.controller_decision(true, false, true, Some("selected")),
            None
        );
        loader.observe_policy(LoadPolicy::Controller);
        assert_eq!(
            loader.controller_decision(true, false, true, Some("selected")),
            Some(CandidateSource::Selected)
        );
        loader.observe_policy(LoadPolicy::Startup);
        assert_eq!(
            loader.startup_decision(false, true, Some("known-good")),
            Some(CandidateSource::LastKnownGood)
        );
    }
}
