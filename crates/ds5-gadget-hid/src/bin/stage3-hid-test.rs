use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use ds5_gadget_hid::{Error as GadgetError, FeatureMode, GadgetHid, MAX_REPORT_LENGTH};
use ds5_hidraw::HidRaw;

const INPUT_ID: u8 = 0x01;
const OUTPUT_ID: u8 = 0x02;
const FEATURE_ID: u8 = 0x09;
const FEATURE_LENGTH: usize = 20;

struct TimingStats {
    elapsed: Duration,
    gaps: Vec<Duration>,
}

fn usage() {
    eprintln!(
        "usage:\n  \
stage3-hid-test preload --gadget PATH\n  \
stage3-hid-test exercise --gadget PATH --host PATH [--reports N]\n  \
stage3-hid-test drain-output --gadget PATH [--idle-milliseconds N]\n  \
stage3-hid-test wait-disconnect --gadget PATH [--timeout-seconds N]"
    );
}

fn value_after(args: &[String], name: &str) -> Result<String> {
    let position = args
        .iter()
        .position(|arg| arg == name)
        .with_context(|| format!("missing {name}"))?;
    args.get(position + 1)
        .cloned()
        .with_context(|| format!("missing value after {name}"))
}

fn optional_usize(args: &[String], name: &str, default: usize) -> Result<usize> {
    let Some(position) = args.iter().position(|arg| arg == name) else {
        return Ok(default);
    };
    let value = args
        .get(position + 1)
        .with_context(|| format!("missing value after {name}"))?;
    let value = value
        .parse::<usize>()
        .with_context(|| format!("invalid {name}: {value}"))?;
    if value == 0 {
        bail!("{name} must be positive");
    }
    Ok(value)
}

fn report(id: u8, sequence: u64) -> [u8; MAX_REPORT_LENGTH] {
    let mut report = [0u8; MAX_REPORT_LENGTH];
    report[0] = id;
    report[1..9].copy_from_slice(&sequence.to_le_bytes());
    for (offset, byte) in report[9..].iter_mut().enumerate() {
        *byte = (sequence as u8).wrapping_mul(17).wrapping_add(offset as u8);
    }
    report
}

fn validate_report(bytes: &[u8], id: u8, sequence: u64) -> Result<()> {
    let expected = report(id, sequence);
    if bytes != expected {
        bail!(
            "report mismatch for id 0x{id:02x}, sequence {sequence}: got {} bytes",
            bytes.len()
        );
    }
    Ok(())
}

fn feature_report() -> [u8; FEATURE_LENGTH] {
    let mut feature = [0u8; FEATURE_LENGTH];
    feature[0] = FEATURE_ID;
    for (offset, byte) in feature[1..].iter_mut().enumerate() {
        *byte = 0xa0u8.wrapping_add(offset as u8);
    }
    feature
}

fn preload(gadget_path: &Path) -> Result<()> {
    let gadget = GadgetHid::open(gadget_path)?;
    gadget.write_feature(FEATURE_ID, &feature_report(), FeatureMode::Persistent)?;
    println!("feature 0x09 preloaded");
    Ok(())
}

fn join<T>(handle: thread::JoinHandle<Result<T>>, name: &str) -> Result<T> {
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("{name} thread panicked"))?
        .with_context(|| format!("{name} thread failed"))
}

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    let index = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
    sorted[index.min(sorted.len() - 1)]
}

fn validate_and_print_timing(direction: &str, timing: &TimingStats, reports: usize) -> Result<()> {
    if timing.gaps.len() != reports - 1 {
        bail!(
            "interrupt {direction} recorded {} gaps for {reports} reports",
            timing.gaps.len()
        );
    }

    let mut sorted = timing.gaps.clone();
    sorted.sort_unstable();
    let p50 = percentile(&sorted, 50);
    let p95 = percentile(&sorted, 95);
    let p99 = percentile(&sorted, 99);
    let maximum = *sorted.last().expect("reports >= 64 has timing gaps");
    if p99 > Duration::from_millis(20) {
        bail!("interrupt {direction} p99 gap {p99:?} exceeds 20ms");
    }
    if maximum > Duration::from_millis(250) {
        bail!("interrupt {direction} maximum gap {maximum:?} exceeds 250ms");
    }

    let boundaries = [
        Duration::from_micros(500),
        Duration::from_micros(750),
        Duration::from_micros(1_250),
        Duration::from_millis(2),
        Duration::from_millis(5),
        Duration::from_millis(10),
    ];
    let mut buckets = [0usize; 7];
    for gap in &timing.gaps {
        let bucket = boundaries
            .iter()
            .position(|boundary| gap <= boundary)
            .unwrap_or(boundaries.len());
        buckets[bucket] += 1;
    }

    println!(
        "interrupt {direction} timing: elapsed={:?}, p50={p50:?}, p95={p95:?}, \
         p99={p99:?}, max={maximum:?}",
        timing.elapsed
    );
    println!(
        "interrupt {direction} gap histogram: <=0.5ms={}, <=0.75ms={}, \
         <=1.25ms={}, <=2ms={}, <=5ms={}, <=10ms={}, >10ms={}",
        buckets[0], buckets[1], buckets[2], buckets[3], buckets[4], buckets[5], buckets[6]
    );
    Ok(())
}

fn exercise(gadget_path: &Path, host_path: &Path, reports: usize) -> Result<()> {
    if reports < 64 {
        bail!("--reports must be at least 64 so interval timing is meaningful");
    }

    let gadget = GadgetHid::open(gadget_path)?;
    let mut host = HidRaw::open(host_path)?;

    let feature = feature_report();
    let returned = host.feature_report(FEATURE_ID, FEATURE_LENGTH)?;
    if returned != feature {
        bail!("feature report 0x{FEATURE_ID:02x} did not round-trip");
    }

    let mut gadget_in = gadget.try_clone()?;
    let mut gadget_out = gadget;
    let mut host_in = host.try_clone()?;
    let mut host_out = host;
    let barrier = Arc::new(Barrier::new(4));

    let in_writer_barrier = barrier.clone();
    let input_writer = thread::spawn(move || -> Result<()> {
        in_writer_barrier.wait();
        for sequence in 0..reports as u64 {
            gadget_in.write_input(&report(INPUT_ID, sequence))?;
        }
        Ok(())
    });

    let in_reader_barrier = barrier.clone();
    let input_reader = thread::spawn(move || -> Result<TimingStats> {
        let mut buffer = [0u8; MAX_REPORT_LENGTH];
        let mut gaps = Vec::with_capacity(reports - 1);
        let mut previous = None;
        in_reader_barrier.wait();
        let started = Instant::now();
        for sequence in 0..reports as u64 {
            loop {
                if let Some(length) =
                    host_in.read_report_within(&mut buffer, Duration::from_secs(2))?
                {
                    if length != MAX_REPORT_LENGTH {
                        bail!("input report was {length} bytes, expected {MAX_REPORT_LENGTH}");
                    }
                    validate_report(&buffer[..length], INPUT_ID, sequence)?;
                    let received = Instant::now();
                    if let Some(previous) = previous {
                        gaps.push(received.duration_since(previous));
                    }
                    previous = Some(received);
                    break;
                }
            }
        }
        Ok(TimingStats {
            elapsed: started.elapsed(),
            gaps,
        })
    });

    let out_writer_barrier = barrier.clone();
    let output_writer = thread::spawn(move || -> Result<()> {
        out_writer_barrier.wait();
        for sequence in 0..reports as u64 {
            host_out.write_report(&report(OUTPUT_ID, sequence))?;
        }
        Ok(())
    });

    let output_reader = thread::spawn(move || -> Result<TimingStats> {
        let mut buffer = [0u8; MAX_REPORT_LENGTH];
        let mut gaps = Vec::with_capacity(reports - 1);
        let mut previous = None;
        barrier.wait();
        let started = Instant::now();
        for sequence in 0..reports as u64 {
            loop {
                if let Some(length) =
                    gadget_out.read_output_within(&mut buffer, Duration::from_secs(2))?
                {
                    if length != MAX_REPORT_LENGTH {
                        bail!("output report was {length} bytes, expected {MAX_REPORT_LENGTH}");
                    }
                    validate_report(&buffer[..length], OUTPUT_ID, sequence)?;
                    let received = Instant::now();
                    if let Some(previous) = previous {
                        gaps.push(received.duration_since(previous));
                    }
                    previous = Some(received);
                    break;
                }
            }
        }
        Ok(TimingStats {
            elapsed: started.elapsed(),
            gaps,
        })
    });

    join(input_writer, "interrupt IN writer")?;
    join(output_writer, "interrupt OUT writer")?;
    let input_timing = join(input_reader, "interrupt IN reader")?;
    let output_timing = join(output_reader, "interrupt OUT reader")?;

    let minimum = Duration::from_micros((reports as u64 - 1) * 600);
    let maximum = Duration::from_secs(2) + Duration::from_millis(reports as u64 * 5);
    for (direction, timing) in [("IN", &input_timing), ("OUT", &output_timing)] {
        if timing.elapsed < minimum {
            bail!(
                "interrupt {direction} completed {reports} reports in {:?}; \
                 bInterval=4 must not run like a 125 us polling loop",
                timing.elapsed
            );
        }
        if timing.elapsed > maximum {
            bail!(
                "interrupt {direction} took {:?}, above {maximum:?}",
                timing.elapsed
            );
        }
        validate_and_print_timing(direction, timing, reports)?;
    }

    println!(
        "feature 0x09 and {reports} full-duplex 64-byte reports passed; \
         IN={:?}, OUT={:?}",
        input_timing.elapsed, output_timing.elapsed
    );
    Ok(())
}

fn wait_disconnect(gadget_path: &Path, timeout: Duration) -> Result<()> {
    let mut gadget = GadgetHid::open(gadget_path)?;
    println!("ready");
    let started = Instant::now();
    let mut buffer = [0u8; MAX_REPORT_LENGTH];

    while started.elapsed() < timeout {
        match gadget.read_output_within(&mut buffer, Duration::from_secs(1)) {
            Err(GadgetError::Disconnected) => {
                println!("disconnected");
                return Ok(());
            }
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
    }
    bail!("gadget read did not exit within {timeout:?}");
}

fn drain_output(gadget_path: &Path, idle: Duration) -> Result<()> {
    const MAX_DRAINED_REPORTS: usize = 4096;

    let mut gadget = GadgetHid::open(gadget_path)?;
    let mut buffer = [0u8; MAX_REPORT_LENGTH];
    let mut drained = 0usize;

    loop {
        match gadget.read_output_within(&mut buffer, idle)? {
            Some(_) if drained == MAX_DRAINED_REPORTS => {
                bail!("HID output queue did not become idle after {MAX_DRAINED_REPORTS} reports")
            }
            Some(_) => drained += 1,
            None => break,
        }
    }
    println!("drained {drained} stale HID output reports");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        usage();
        bail!("missing command");
    };

    match command {
        "preload" => {
            let gadget = PathBuf::from(value_after(&args, "--gadget")?);
            preload(&gadget)
        }
        "exercise" => {
            let gadget = PathBuf::from(value_after(&args, "--gadget")?);
            let host = PathBuf::from(value_after(&args, "--host")?);
            let reports = optional_usize(&args, "--reports", 512)?;
            exercise(&gadget, &host, reports)
        }
        "drain-output" => {
            let gadget = PathBuf::from(value_after(&args, "--gadget")?);
            let milliseconds = optional_usize(&args, "--idle-milliseconds", 100)?;
            drain_output(&gadget, Duration::from_millis(milliseconds as u64))
        }
        "wait-disconnect" => {
            let gadget = PathBuf::from(value_after(&args, "--gadget")?);
            let seconds = optional_usize(&args, "--timeout-seconds", 10)?;
            wait_disconnect(&gadget, Duration::from_secs(seconds as u64))
        }
        _ => {
            usage();
            bail!("unknown command: {command}")
        }
    }
}
