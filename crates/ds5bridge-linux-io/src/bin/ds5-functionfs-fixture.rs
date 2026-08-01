use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use ds5bridge_linux_io::gadget::functionfs::{
    Error as FunctionFsError, Event, FunctionFsHid, FunctionFsInput, FunctionFsOutput,
};
use ds5bridge_linux_io::hidraw::HidRaw;
use ds5bridge_protocol::usb::HidControlState;

const INPUT_REPORT_LENGTH: usize = 64;
const OUTPUT_REPORT_LENGTH: usize = 48;
const FEATURE_REPORT_ID: u8 = 0x09;
const FEATURE_REPORT_LENGTH: usize = 20;

fn usage() {
    eprintln!(
        "usage:\n  \
ds5-functionfs-fixture serve --root PATH --ready-file PATH\n  \
ds5-functionfs-fixture exercise --root PATH --host PATH [--reports N] [--input-mode fixed|realtime]"
    );
}

fn value_after(args: &[String], name: &str) -> Result<String> {
    let position = args
        .iter()
        .position(|argument| argument == name)
        .with_context(|| format!("missing {name}"))?;
    args.get(position + 1)
        .cloned()
        .with_context(|| format!("missing value after {name}"))
}

fn optional_usize(args: &[String], name: &str, default: usize) -> Result<usize> {
    let Some(position) = args.iter().position(|argument| argument == name) else {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InputMode {
    Fixed,
    Realtime,
}

fn input_mode(args: &[String]) -> Result<InputMode> {
    let Some(position) = args.iter().position(|argument| argument == "--input-mode") else {
        return Ok(InputMode::Fixed);
    };
    match args.get(position + 1).map(String::as_str) {
        Some("fixed") => Ok(InputMode::Fixed),
        Some("realtime") => Ok(InputMode::Realtime),
        Some(value) => bail!("invalid --input-mode: {value}"),
        None => bail!("missing value after --input-mode"),
    }
}

fn fixture_feature(id: u8, length: usize) -> Vec<u8> {
    let mut report = vec![0u8; length];
    report[0] = id;
    for (offset, byte) in report[1..].iter_mut().enumerate() {
        *byte = id.wrapping_mul(17).wrapping_add(offset as u8);
    }
    report
}

fn fixture_report<const LENGTH: usize>(id: u8, sequence: u32) -> [u8; LENGTH] {
    let mut report = [0u8; LENGTH];
    report[0] = id;
    report[1..5].copy_from_slice(&sequence.to_le_bytes());
    for (offset, byte) in report[5..].iter_mut().enumerate() {
        *byte = (sequence as u8).wrapping_mul(29).wrapping_add(offset as u8);
    }
    report
}

struct ReadyFile(PathBuf);

impl ReadyFile {
    fn publish(path: &Path) -> Result<Self> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| format!("cannot create readiness file {}", path.display()))?;
        writeln!(file, "{}", std::process::id())?;
        file.sync_all()?;
        Ok(Self(path.to_owned()))
    }
}

impl Drop for ReadyFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn serve(root: &Path, ready_file: &Path) -> Result<()> {
    let mut functionfs = FunctionFsHid::prime(root)?;
    let (_input, _output) = functionfs.open_endpoints()?;
    let mut state = HidControlState::default();
    for (id, length) in [(0x05, 41), (0x09, 20), (0x20, 64)] {
        state.insert_feature(id, &fixture_feature(id, length))?;
    }

    let _ready = ReadyFile::publish(ready_file)?;
    println!("ready");
    std::io::stdout().flush()?;

    loop {
        match functionfs.service_next(&mut state) {
            Ok(result) => {
                if let Some(report) = result.received_report {
                    println!(
                        "control report type={:?} id=0x{:02x} length={}",
                        report.report_type,
                        report.report_id,
                        report.data.len()
                    );
                }
                if result.event == Event::Unbind {
                    return Ok(());
                }
            }
            Err(FunctionFsError::Ep0(error))
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ESHUTDOWN | libc::ENODEV | libc::ENOTCONN)
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn read_host_report(host: &mut HidRaw, expected: &[u8]) -> Result<()> {
    let mut buffer = [0u8; INPUT_REPORT_LENGTH];
    for _ in 0..20 {
        if let Some(length) = host.read_report_within(&mut buffer, Duration::from_millis(100))? {
            if length != expected.len() || buffer[0] != expected[0] {
                bail!(
                    "host input report is malformed: expected id 0x{:02x}/{} bytes, got id 0x{:02x}/{length} bytes",
                    expected[0],
                    expected.len(),
                    buffer[0]
                );
            }
            if &buffer[..length] == expected {
                return Ok(());
            }
            // The native HID IN endpoint retains its preceding complete state
            // until the FunctionFS producer publishes a replacement. A host
            // poll racing that replacement may therefore return one final
            // well-formed older fixture report before the requested sequence.
        }
    }
    bail!("host did not receive an interrupt-IN report within two seconds")
}

fn require_no_host_report(host: &mut HidRaw) -> Result<()> {
    let mut buffer = [0u8; INPUT_REPORT_LENGTH];
    if let Some(length) = host.read_report_within(&mut buffer, Duration::from_millis(20))? {
        bail!(
            "realtime HID input repeated a report without a fresh FunctionFS write: id 0x{:02x}/{length} bytes",
            buffer[0]
        );
    }
    Ok(())
}

fn read_gadget_report(output: &mut FunctionFsOutput, expected: &[u8]) -> Result<()> {
    let mut buffer = [0u8; INPUT_REPORT_LENGTH];
    for _ in 0..20 {
        if let Some(length) = output.read_report_within(&mut buffer, Duration::from_millis(100))? {
            if &buffer[..length] != expected {
                bail!(
                    "gadget output report differs: expected {} bytes, got {length}",
                    expected.len()
                );
            }
            return Ok(());
        }
    }
    bail!("gadget did not receive an interrupt-OUT report within two seconds")
}

fn exercise(root: &Path, host_path: &Path, reports: usize, input_mode: InputMode) -> Result<()> {
    let mut input = FunctionFsInput::open(&root.join("ep84"))?;
    let mut output = FunctionFsOutput::open(&root.join("ep03"))?;
    let mut host = HidRaw::open(host_path)?;
    let mut host_output = host
        .try_clone()
        .context("cannot clone the host hidraw handle for interrupt OUT")?;

    let feature = host
        .feature_report(FEATURE_REPORT_ID, FEATURE_REPORT_LENGTH)
        .context("host GET_REPORT for fixture feature 0x09 failed")?;
    if feature != fixture_feature(FEATURE_REPORT_ID, FEATURE_REPORT_LENGTH) {
        bail!("fixture feature report 0x{FEATURE_REPORT_ID:02x} differs");
    }

    if input_mode == InputMode::Realtime {
        let first = fixture_report::<INPUT_REPORT_LENGTH>(0x01, u32::MAX - 1);
        let second = fixture_report::<INPUT_REPORT_LENGTH>(0x01, u32::MAX);
        input
            .write_report(&first)
            .context("gadget realtime burst first report failed")?;
        input
            .write_report(&second)
            .context("gadget realtime burst second report failed")?;
        read_host_report(&mut host, &first)
            .context("realtime burst lost or reordered first report")?;
        read_host_report(&mut host, &second)
            .context("realtime burst lost or reordered second report")?;
        require_no_host_report(&mut host).context("realtime burst produced a duplicate")?;
    }

    for sequence in 0..reports as u32 {
        let report = fixture_report::<INPUT_REPORT_LENGTH>(0x01, sequence);
        input
            .write_report(&report)
            .with_context(|| format!("gadget interrupt IN sequence {sequence} failed"))?;
        read_host_report(&mut host, &report)
            .with_context(|| format!("host interrupt IN sequence {sequence} failed"))?;
        match input_mode {
            InputMode::Fixed => read_host_report(&mut host, &report)
                .with_context(|| format!("host did not retain interrupt IN sequence {sequence}"))?,
            InputMode::Realtime => require_no_host_report(&mut host)
                .with_context(|| format!("host repeated realtime sequence {sequence}"))?,
        }

        let report = fixture_report::<OUTPUT_REPORT_LENGTH>(0x02, sequence);
        std::thread::scope(|scope| -> Result<()> {
            // FunctionFS queues an OUT request only while userspace is inside
            // read(2).  hidraw write(2) waits synchronously for that request,
            // so the two sides must rendezvous concurrently.
            let writer = scope.spawn(|| host_output.write_report(&report));
            read_gadget_report(&mut output, &report)
                .with_context(|| format!("gadget interrupt OUT sequence {sequence} failed"))?;
            writer
                .join()
                .map_err(|_| anyhow::anyhow!("host interrupt OUT writer panicked"))?
                .with_context(|| format!("host interrupt OUT sequence {sequence} failed"))?;
            Ok(())
        })?;
    }

    println!(
        "feature 0x{FEATURE_REPORT_ID:02x} and {reports} native HID report pairs passed in {input_mode:?} mode"
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        usage();
        bail!("missing command");
    };

    match command {
        "serve" => serve(
            Path::new(&value_after(&args, "--root")?),
            Path::new(&value_after(&args, "--ready-file")?),
        ),
        "exercise" => exercise(
            Path::new(&value_after(&args, "--root")?),
            Path::new(&value_after(&args, "--host")?),
            optional_usize(&args, "--reports", 64)?,
            input_mode(&args)?,
        ),
        _ => {
            usage();
            bail!("unknown command: {command}")
        }
    }
}
