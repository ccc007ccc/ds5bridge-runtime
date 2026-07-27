//! Prove the audio path works with the uhid hook doing everything else.
//!
//! Starts nothing but audio: no virtual device, no claim, no hiding. The
//! controller is already published by the kernel, so this only reads the jack
//! and the microphone and writes the speaker.
//!
//! Usage: `ds5-audio-only [seconds]`, as root. PipeWire needs the desktop
//! user's `XDG_RUNTIME_DIR`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ds5_bridge::{AudioBridge, AudioOptions};
use ds5_telemetry::Metrics;

/// Stop on SIGINT/SIGTERM rather than being killed outright, so the audio
/// threads and the controller handle are released on the way out.
fn ctrlc_stop(stop: Arc<AtomicBool>) -> std::io::Result<()> {
    unsafe {
        static mut FLAG: Option<Arc<AtomicBool>> = None;
        extern "C" fn handler(_: libc::c_int) {
            unsafe {
                #[allow(static_mut_refs)]
                if let Some(flag) = FLAG.as_ref() {
                    flag.store(true, Ordering::Relaxed);
                }
            }
        }
        FLAG = Some(stop);
        libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
    }
    Ok(())
}

fn main() {
    // Zero, or no argument, means run until killed — which is what publishing
    // audio devices requires. A number is a bounded self-test run.
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let forever = seconds == 0;

    let metrics = Arc::new(Metrics::new());
    let options = AudioOptions {
        runtime_dir: std::env::var("XDG_RUNTIME_DIR").ok(),
        speaker: true,
        // Keep microphone traffic out of transport A/B tests when requested.
        mic: std::env::var_os("DS5_TEST_NO_MIC").is_none(),
        buffer_len: 0,
        interval_us: 0,
    };

    let mut bridge = match AudioBridge::start(Arc::clone(&metrics), Some(options)) {
        Ok(bridge) => bridge,
        Err(error) => {
            eprintln!("起不来: {error}");
            std::process::exit(1);
        }
    };
    match bridge.audio().map(|audio| audio.availability().clone()) {
        Some(ds5_audio::Availability::Ready) => println!("  音频就绪"),
        Some(ds5_audio::Availability::Unavailable { reason }) => {
            println!("  音频不可用: {reason}")
        }
        None => println!("  没有音频"),
    }

    // A tone the ear can judge, generated inside the daemon so PipeWire is not
    // part of what is being tested.
    //
    // Halfway through, the `0x32` refresh is switched on. Everything else is
    // held fixed and the tone never stops, so the two halves differ in exactly
    // one thing — which is the only way an ear can decide anything.
    if !forever {
        if let Some(audio) = bridge.audio() {
            audio.play_test_tone(seconds as u32 * 1000);
        }
    }

    let stop = Arc::new(AtomicBool::new(false));
    let pump_stop = Arc::clone(&stop);
    let reporter = {
        let metrics = Arc::clone(&metrics);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut previous = metrics.snapshot(0);
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                let now = metrics.snapshot(0);
                println!(
                    "  输入 {:4}/s   麦克风 {:3}/s   扬声器帧 {:3}/s   解码 {:3}/s   错误 {}",
                    now.reports.saturating_sub(previous.reports),
                    now.mic_frames.saturating_sub(previous.mic_frames),
                    now.speaker_frames.saturating_sub(previous.speaker_frames),
                    now.mic_decoded.saturating_sub(previous.mic_decoded),
                    now.audio_errors.saturating_sub(previous.audio_errors),
                );
                previous = now;
            }
        })
    };

    if forever {
        println!("  设备已发布，按 Ctrl-C 结束");
        // A signal must reach the pump, or the controller is never given back.
        let _ = ctrlc_stop(Arc::clone(&pump_stop));
    } else {
        let deadline = Instant::now() + Duration::from_secs(seconds + 2);
        std::thread::spawn(move || {
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            pump_stop.store(true, Ordering::Relaxed);
        });
    }

    bridge.run(&stop);
    stop.store(true, Ordering::Relaxed);
    let _ = reporter.join();
    println!("  结束");
}
