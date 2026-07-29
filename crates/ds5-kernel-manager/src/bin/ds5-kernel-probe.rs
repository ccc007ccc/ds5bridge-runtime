use std::process::ExitCode;

fn main() -> ExitCode {
    match ds5_kernel_manager::platform::probe_host() {
        Ok(platform) => {
            let document = serde_json::json!({
                "schema": 1,
                "platform": platform,
            });
            match serde_json::to_writer_pretty(std::io::stdout().lock(), &document) {
                Ok(()) => {
                    println!();
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("cannot write platform status: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(error) => {
            eprintln!("cannot probe this Linux host: {error}");
            ExitCode::FAILURE
        }
    }
}
