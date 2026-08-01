//! Run one controller through the native USB qualification backend.
//!
//! This is a qualification entry point, not the production daemon. It defaults
//! to the project identity; Sony identity requires an exact descriptor-bound
//! token. Both modes exercise one bounded, signal-safe session.

use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ds5bridge_core::telemetry::Metrics;
use ds5bridge_runtime::native::session::{NativeSession, Options};
use ds5bridge_runtime::native::SonyIdentityAuthorization;

const TICK: Duration = Duration::from_millis(100);

#[derive(Debug)]
struct Arguments {
    runtime_dir: std::path::PathBuf,
    seconds: Option<u64>,
    options: Options,
    sony_authorization: Option<SonyIdentityAuthorization>,
    recover_only: bool,
}

fn parse_arguments() -> Result<Arguments, String> {
    parse_arguments_from(std::env::args().skip(1))
}

fn parse_arguments_from(arguments: impl IntoIterator<Item = String>) -> Result<Arguments, String> {
    let mut result = Arguments {
        runtime_dir: std::path::PathBuf::from("/run/ds5bridge"),
        seconds: None,
        options: Options::default(),
        sony_authorization: None,
        recover_only: false,
    };
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--seconds" => {
                let value = arguments.next().ok_or("--seconds needs a number")?;
                result.seconds = Some(value.parse().map_err(|_| "--seconds needs a number")?);
            }
            "--runtime-dir" => {
                result.runtime_dir = arguments.next().ok_or("--runtime-dir needs a path")?.into();
            }
            "--no-speaker" => {
                result.options.output_route = ds5bridge_runtime::AudioOutputRoute::Off
            }
            "--no-microphone" => result.options.microphone = false,
            "--buffer" => {
                let value = arguments.next().ok_or("--buffer needs a number")?;
                result.options.buffer_len = value
                    .parse()
                    .map_err(|_| "--buffer must be between 0 and 255")?;
            }
            "--interval-us" => {
                let value = arguments.next().ok_or("--interval-us needs a number")?;
                result.options.interval_us =
                    value.parse().map_err(|_| "--interval-us needs a number")?;
            }
            "--sony-identity-token" => {
                let value = arguments
                    .next()
                    .ok_or("--sony-identity-token needs a token")?;
                result.sony_authorization = Some(
                    SonyIdentityAuthorization::parse(&value).map_err(|error| error.to_string())?,
                );
            }
            "--recover-only" => result.recover_only = true,
            "--help" | "-h" => return Err("help".into()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    if result.recover_only
        && (result.seconds.is_some()
            || result.options != Options::default()
            || result.sony_authorization.is_some())
    {
        return Err("--recover-only cannot be combined with session options".into());
    }
    Ok(result)
}

fn usage() {
    eprintln!(
        "usage: ds5-native-qualify [--runtime-dir PATH] [--seconds N] [--no-speaker] \
         [--no-microphone] [--buffer N] [--interval-us N] \
         [--sony-identity-token TOKEN] [--recover-only]"
    );
}

fn main() -> ExitCode {
    let arguments = match parse_arguments() {
        Ok(arguments) => arguments,
        Err(message) => {
            if message != "help" {
                eprintln!("{message}");
            }
            usage();
            return if message == "help" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
    };

    if arguments.recover_only {
        return match NativeSession::recover_stale(&arguments.runtime_dir) {
            Ok(()) => {
                println!("stale native session cleanup completed");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("stale native session cleanup failed: {error}");
                ExitCode::FAILURE
            }
        };
    }

    // Signals are registered before the controller is claimed, so every
    // normal process termination reaches the ordered teardown path.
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

    let metrics = Arc::new(Metrics::new());
    let sony_identity = arguments.sony_authorization.is_some();
    let started = match arguments.sony_authorization {
        Some(authorization) => NativeSession::start_sony(
            Arc::clone(&metrics),
            arguments.options,
            authorization,
            &arguments.runtime_dir,
        ),
        None => NativeSession::start_non_sony(
            Arc::clone(&metrics),
            arguments.options,
            &arguments.runtime_dir,
        ),
    };
    let session = match started {
        Ok(session) => session,
        Err(error) => {
            eprintln!("native session did not start: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "ready identity={} real_mac={} virtual_mac={} unavailable_features={:02x?}",
        if sony_identity { "sony" } else { "non-sony" },
        session.real_mac(),
        session.virtual_mac(),
        session.unavailable_features()
    );
    let _ = std::io::stdout().flush();

    let started = Instant::now();
    let deadline = arguments
        .seconds
        .map(|seconds| started + Duration::from_secs(seconds));
    let mut failure = None;
    while !stop.load(Ordering::Acquire) && deadline.is_none_or(|deadline| Instant::now() < deadline)
    {
        if !session.is_healthy() {
            failure = Some(
                session
                    .failure_reason()
                    .unwrap_or_else(|| "a native worker stopped without a reason".into()),
            );
            break;
        }
        std::thread::sleep(TICK);
    }

    let snapshot = metrics.snapshot(started.elapsed().as_nanos() as u64);
    if let Err(error) = session.shutdown() {
        failure = Some(match failure {
            Some(existing) => format!("{existing}; teardown: {error}"),
            None => format!("teardown: {error}"),
        });
    }
    let rate_hz = if snapshot.at_ns == 0 {
        0.0
    } else {
        snapshot.reports as f64 * 1e9 / snapshot.at_ns as f64
    };
    println!(
        "stopped reports={} rate_hz={rate_hz:.1} malformed={} output_reports={} write_errors={} speaker_frames={} mic_frames={} audio_errors={} interval_p50_ns={:?} interval_p99_ns={:?} bridge_p50_ns={:?} bridge_p99_ns={:?} bridge_max_ns={}",
        snapshot.reports,
        snapshot.malformed,
        snapshot.output_reports,
        snapshot.write_errors,
        snapshot.speaker_frames,
        snapshot.mic_frames,
        snapshot.audio_errors,
        snapshot.interval.quantile_ns(0.50),
        snapshot.interval.quantile_ns(0.99),
        snapshot.latency.quantile_ns(0.50),
        snapshot.latency.quantile_ns(0.99),
        snapshot.latency.max_ns,
    );

    match failure {
        Some(reason) => {
            eprintln!("native session failed: {reason}");
            ExitCode::FAILURE
        }
        None => ExitCode::SUCCESS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ds5bridge_runtime::native::sony_identity_token;

    fn arguments(values: &[&str]) -> Result<Arguments, String> {
        parse_arguments_from(values.iter().map(|value| (*value).to_owned()))
    }

    #[test]
    fn omitted_token_keeps_the_default_identity_non_sony() {
        let parsed = arguments(&[]).unwrap();
        assert!(parsed.sony_authorization.is_none());
    }

    #[test]
    fn exact_token_enables_sony_identity() {
        let token = sony_identity_token();
        let parsed = arguments(&["--sony-identity-token", &token]).unwrap();
        assert!(parsed.sony_authorization.is_some());
    }

    #[test]
    fn wrong_token_is_rejected_before_session_start() {
        let error = arguments(&["--sony-identity-token", "obsolete-native-v1"]).unwrap_err();
        assert!(error.contains("does not match"));
    }

    #[test]
    fn recovery_mode_rejects_session_options() {
        let parsed = arguments(&["--recover-only"]).unwrap();
        assert!(parsed.recover_only);
        assert!(arguments(&["--recover-only", "--seconds", "1"]).is_err());
    }
}
