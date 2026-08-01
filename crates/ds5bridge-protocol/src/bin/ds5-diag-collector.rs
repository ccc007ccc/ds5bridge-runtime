//! Persist the kernel module's debugfs event ring across a sudden reboot.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Options {
    events: PathBuf,
    output: PathBuf,
    interval: Duration,
    seconds: Option<u64>,
    max_bytes: Option<u64>,
    keep_files: u32,
}

fn parse_options() -> Result<Options, String> {
    let mut events = PathBuf::from("/sys/kernel/debug/ds5bridge_vhci/events");
    let mut output = None;
    let mut interval = Duration::from_millis(100);
    let mut seconds = None;
    let mut max_bytes = None;
    let mut keep_files = 4;
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--events" => events = args.next().ok_or("--events needs a path")?.into(),
            "--output" => output = Some(args.next().ok_or("--output needs a path")?.into()),
            "--interval-ms" => {
                let value: u64 = args
                    .next()
                    .ok_or("--interval-ms needs a number")?
                    .parse()
                    .map_err(|_| "--interval-ms needs a number")?;
                if !(20..=5_000).contains(&value) {
                    return Err("--interval-ms must be between 20 and 5000".into());
                }
                interval = Duration::from_millis(value);
            }
            "--seconds" => {
                seconds = Some(
                    args.next()
                        .ok_or("--seconds needs a number")?
                        .parse()
                        .map_err(|_| "--seconds needs a number")?,
                );
            }
            "--max-bytes" => {
                let value: u64 = args
                    .next()
                    .ok_or("--max-bytes needs a number")?
                    .parse()
                    .map_err(|_| "--max-bytes needs a number")?;
                if !(1024 * 1024..=4 * 1024 * 1024 * 1024).contains(&value) {
                    return Err("--max-bytes must be between 1048576 and 4294967296".into());
                }
                max_bytes = Some(value);
            }
            "--keep-files" => {
                keep_files = args
                    .next()
                    .ok_or("--keep-files needs a number")?
                    .parse()
                    .map_err(|_| "--keep-files needs a number")?;
                if !(2..=16).contains(&keep_files) {
                    return Err("--keep-files must be between 2 and 16".into());
                }
            }
            "--help" | "-h" => return Err("help".into()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(Options {
        events,
        output: output.ok_or("--output is required")?,
        interval,
        seconds,
        max_bytes,
        keep_files,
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
                "usage: ds5-diag-collector --output PATH [--events PATH] \
                 [--interval-ms N] [--seconds N] [--max-bytes N] \
                 [--keep-files N]"
            );
            return if message == "help" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        if let Err(error) = signal_hook::flag::register(signal, Arc::clone(&stop)) {
            eprintln!("cannot install signal handlers: {error}");
            return ExitCode::FAILURE;
        }
    }

    match run(options, stop) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("diagnostic collector: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(options: Options, stop: Arc<AtomicBool>) -> io::Result<()> {
    if let Some(parent) = options
        .output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut output = DurableLog::open(
        options.output.clone(),
        options.max_bytes,
        options.keep_files,
    )?;
    output.append(format!(
        "# collector_start wall_ms={} boot_id={} events={} interval_ms={}",
        wall_millis(),
        read_trimmed("/proc/sys/kernel/random/boot_id"),
        options.events.display(),
        options.interval.as_millis()
    ))?;

    let started = Instant::now();
    let deadline = options
        .seconds
        .map(|seconds| started + Duration::from_secs(seconds));
    let mut last_sequence = None;
    let mut missing_reported = false;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break;
        }
        match std::fs::read_to_string(&options.events) {
            Ok(snapshot) => {
                missing_reported = false;
                let next = parse_next_sequence(&snapshot);
                if next.is_some_and(|next| last_sequence.is_some_and(|last| next <= last)) {
                    output.append(format!(
                        "# ring_reset wall_ms={} previous_sequence={} next_sequence={}",
                        wall_millis(),
                        last_sequence.unwrap_or_default(),
                        next.unwrap_or_default()
                    ))?;
                    last_sequence = None;
                }

                let mut batch = String::new();
                for line in snapshot.lines().filter(|line| !line.starts_with('#')) {
                    let Some(sequence) = line
                        .split_ascii_whitespace()
                        .next()
                        .and_then(|value| value.parse::<u64>().ok())
                    else {
                        continue;
                    };
                    if last_sequence.is_some_and(|last| sequence <= last) {
                        continue;
                    }
                    batch.push_str(line);
                    batch.push('\n');
                    last_sequence = Some(sequence);
                }
                if !batch.is_empty() {
                    output.append_raw(&batch)?;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !missing_reported {
                    output.append(format!(
                        "# events_missing wall_ms={} path={}",
                        wall_millis(),
                        options.events.display()
                    ))?;
                    missing_reported = true;
                }
            }
            Err(error) => return Err(error),
        }
        std::thread::sleep(options.interval);
    }

    output.append(format!(
        "# collector_stop wall_ms={} reason={} last_sequence={}",
        wall_millis(),
        if stop.load(Ordering::Relaxed) {
            "signal"
        } else {
            "deadline"
        },
        last_sequence
            .map(|sequence| sequence.to_string())
            .unwrap_or_else(|| "none".into())
    ))
}

struct DurableLog {
    path: PathBuf,
    file: File,
    bytes: u64,
    max_bytes: Option<u64>,
    keep_files: u32,
}

impl DurableLog {
    fn open(path: PathBuf, max_bytes: Option<u64>, keep_files: u32) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes = file.metadata()?.len();
        let mut log = Self {
            path,
            file,
            bytes,
            max_bytes,
            keep_files,
        };
        if max_bytes.is_some_and(|limit| bytes >= limit) {
            log.rotate()?;
        }
        Ok(log)
    }

    fn append(&mut self, mut line: String) -> io::Result<()> {
        line.push('\n');
        self.append_raw(&line)
    }

    fn append_raw(&mut self, text: &str) -> io::Result<()> {
        let incoming = text.len() as u64;
        if self
            .max_bytes
            .is_some_and(|limit| self.bytes > 0 && self.bytes + incoming > limit)
        {
            self.rotate()?;
        }
        self.file.write_all(text.as_bytes())?;
        self.bytes += incoming;
        durable_flush(&mut self.file)
    }

    fn rotate(&mut self) -> io::Result<()> {
        durable_flush(&mut self.file)?;
        let oldest = generation_path(&self.path, self.keep_files);
        match std::fs::remove_file(oldest) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        for generation in (1..self.keep_files).rev() {
            let source = generation_path(&self.path, generation);
            let destination = generation_path(&self.path, generation + 1);
            match std::fs::rename(source, destination) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        std::fs::rename(&self.path, generation_path(&self.path, 1))?;
        self.file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        self.bytes = 0;
        Ok(())
    }
}

fn generation_path(path: &std::path::Path, generation: u32) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(format!(".{generation}"));
    value.into()
}

fn parse_next_sequence(snapshot: &str) -> Option<u64> {
    snapshot
        .lines()
        .next()?
        .split_ascii_whitespace()
        .find_map(|part| {
            part.strip_prefix("next_sequence=")
                .and_then(|value| value.parse().ok())
        })
}

fn durable_flush(file: &mut File) -> io::Result<()> {
    file.flush()?;
    file.sync_data()
}

fn wall_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

fn read_trimmed(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|value| value.trim().to_owned())
        .unwrap_or_else(|error| format!("unavailable:{error}"))
}

#[cfg(test)]
mod tests {
    use super::{generation_path, wall_millis, DurableLog};

    #[test]
    fn rotating_log_keeps_only_the_configured_generations() {
        let path = std::env::temp_dir().join(format!(
            "ds5-diag-collector-rotation-{}-{}",
            std::process::id(),
            wall_millis()
        ));
        let mut log = DurableLog::open(path.clone(), Some(8), 2).unwrap();
        log.append_raw("11111111").unwrap();
        log.append_raw("22222222").unwrap();
        log.append_raw("33333333").unwrap();
        log.append_raw("44444444").unwrap();
        drop(log);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "44444444");
        assert_eq!(
            std::fs::read_to_string(generation_path(&path, 1)).unwrap(),
            "33333333"
        );
        assert_eq!(
            std::fs::read_to_string(generation_path(&path, 2)).unwrap(),
            "22222222"
        );
        assert!(!generation_path(&path, 3).exists());

        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(generation_path(&path, 1)).unwrap();
        std::fs::remove_file(generation_path(&path, 2)).unwrap();
    }
}
