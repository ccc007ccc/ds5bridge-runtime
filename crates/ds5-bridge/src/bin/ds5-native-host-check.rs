//! Exercise the host side of a native USB qualification device.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ds5bridge_linux_io::hidraw::HidRaw;

const PROJECT_HOST_ROOT: &str = "/sys/devices/platform/ds5bridge-vhci-hcd.0";
const START_TIMEOUT: Duration = Duration::from_secs(5);
const INPUT_TIMEOUT: Duration = Duration::from_secs(2);
const INPUT_REPORT_ID: u8 = 0x01;
const INPUT_REPORT_LENGTH: usize = 64;
const OUTPUT_REPORT_ID: u8 = 0x02;
const OUTPUT_REPORT_LENGTH: usize = 48;
const REQUIRED_FEATURES: [u8; 3] = [0x05, 0x09, 0x20];

fn usage() {
    eprintln!("usage: ds5-native-host-check [--reports N] [--sysfs-root PATH]");
}

#[derive(Debug, Eq, PartialEq)]
struct Arguments {
    reports: usize,
    root: PathBuf,
}

fn parse_arguments() -> Result<Arguments, String> {
    parse_arguments_from(std::env::args().skip(1))
}

fn parse_arguments_from(arguments: impl IntoIterator<Item = String>) -> Result<Arguments, String> {
    let mut result = Arguments {
        reports: 64,
        root: PathBuf::from(PROJECT_HOST_ROOT),
    };
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--reports" => {
                let value = arguments.next().ok_or("--reports needs a number")?;
                result.reports = value
                    .parse()
                    .map_err(|_| "--reports needs a positive number")?;
                if result.reports == 0 {
                    return Err("--reports needs a positive number".into());
                }
            }
            "--sysfs-root" => {
                let value = arguments.next().ok_or("--sysfs-root needs a path")?;
                if value.is_empty() {
                    return Err("--sysfs-root needs a path".into());
                }
                result.root = value.into();
            }
            "--help" | "-h" => return Err("help".into()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(result)
}

fn collect_hidraw(root: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !file_type.is_dir() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|parent| parent == "hidraw")
            && name.strip_prefix("hidraw").is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            })
        {
            found.push(Path::new("/dev").join(name.as_ref()));
            continue;
        }
        collect_hidraw(&path, found)?;
    }
    Ok(())
}

fn wait_for_hidraw(root: &Path) -> Result<PathBuf, String> {
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        let mut found = Vec::new();
        match collect_hidraw(root, &mut found) {
            Ok(()) if found.len() == 1 => return Ok(found.remove(0)),
            Ok(()) if found.len() > 1 => {
                return Err(format!(
                    "project host tree contains {} hidraw nodes",
                    found.len()
                ));
            }
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot inspect {}: {error}", root.display())),
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(format!(
        "project host hidraw did not appear below {}",
        root.display()
    ))
}

fn run(reports: usize, root: &Path) -> Result<(), String> {
    let path = wait_for_hidraw(root)?;
    let mut device = HidRaw::open(&path).map_err(|error| error.to_string())?;

    let mut features = Vec::new();
    for id in REQUIRED_FEATURES {
        let length = ds5bridge_protocol::usb::native_feature_length(id)
            .ok_or_else(|| format!("feature 0x{id:02x} has no native length"))?;
        let report = device
            .feature_report(id, length)
            .map_err(|error| error.to_string())?;
        if report.first() != Some(&id) {
            return Err(format!("feature 0x{id:02x} returned the wrong report id"));
        }
        features.push(format!("0x{id:02x}/{length}"));
    }

    let mut input = [0u8; ds5bridge_linux_io::hidraw::MAX_REPORT];
    let mut received = 0usize;
    while received < reports {
        let Some(length) = device
            .read_report_within(&mut input, INPUT_TIMEOUT)
            .map_err(|error| error.to_string())?
        else {
            return Err(format!("timed out after {received} input reports"));
        };
        if length != INPUT_REPORT_LENGTH || input[0] != INPUT_REPORT_ID {
            return Err(format!(
                "input report {received} was {length} bytes with id 0x{:02x}",
                input[0]
            ));
        }
        received += 1;
    }

    let mut output = [0u8; OUTPUT_REPORT_LENGTH];
    output[0] = OUTPUT_REPORT_ID;
    device
        .write_report(&output)
        .map_err(|error| error.to_string())?;

    println!(
        "host HID passed at {}: features={}, input={received}, output=0x02/{OUTPUT_REPORT_LENGTH}",
        path.display(),
        features.join(",")
    );
    Ok(())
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

    match run(arguments.reports, &arguments.root) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("host HID check failed: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "ds5-native-host-check-{}-{sequence}",
                std::process::id()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn arguments(values: &[&str]) -> Result<Arguments, String> {
        parse_arguments_from(values.iter().map(|value| (*value).to_owned()))
    }

    #[test]
    fn defaults_are_bounded_and_scoped_to_the_project_host() {
        assert_eq!(
            arguments(&[]).unwrap(),
            Arguments {
                reports: 64,
                root: PROJECT_HOST_ROOT.into(),
            }
        );
    }

    #[test]
    fn explicit_report_count_and_root_are_preserved() {
        assert_eq!(
            arguments(&["--reports", "8", "--sysfs-root", "/sys/test"]).unwrap(),
            Arguments {
                reports: 8,
                root: "/sys/test".into(),
            }
        );
    }

    #[test]
    fn invalid_arguments_fail_closed() {
        assert!(arguments(&["--reports", "0"]).is_err());
        assert!(arguments(&["--reports", "many"]).is_err());
        assert!(arguments(&["--sysfs-root", ""]).is_err());
        assert!(arguments(&["--unknown"]).is_err());
    }

    #[test]
    fn discovery_accepts_only_numeric_hidraw_children() {
        let root = TestDirectory::new();
        std::fs::create_dir_all(root.0.join("usb/device/hidraw/hidraw7")).unwrap();
        std::fs::create_dir_all(root.0.join("usb/other/hidraw/hidraw-seven")).unwrap();
        std::fs::create_dir_all(root.0.join("usb/not-hidraw/hidraw8")).unwrap();

        let mut found = Vec::new();
        collect_hidraw(&root.0, &mut found).unwrap();

        assert_eq!(found, vec![PathBuf::from("/dev/hidraw7")]);
    }
}
