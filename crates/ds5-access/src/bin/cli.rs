//! Inspect, claim and release the Bluetooth DualSense nodes.
//!
//! `status` needs no privileges.  `claim` and `release` need root, which the
//! Decky plugin backend already has and a systemd unit can be given.

use std::path::Path;
use std::process::ExitCode;

use ds5_access::{AccessModel, Claim, NodeKind};

fn print_status() {
    let survey = ds5_access::survey();
    if survey.nodes.is_empty() {
        println!("no Bluetooth DualSense is connected");
        return;
    }
    println!("nodes:");
    for node in &survey.nodes {
        let kind = match node.kind {
            NodeKind::Hidraw => "hidraw (protocol channel)",
            NodeKind::Input => "input  (what games read)",
        };
        let model = survey
            .models
            .iter()
            .find(|(path, _)| path == &node.path)
            .map(|(_, model)| model.clone())
            .unwrap_or(AccessModel::RootOnly);
        let how = match model {
            AccessModel::LoginAcl => "granted by login ACL",
            AccessModel::DeviceGroup { .. } => "granted by group membership",
            AccessModel::WorldReadable => "world readable",
            AccessModel::RootOnly => "root only",
        };
        println!("  {:<20} {:<26} {}", node.path.display(), kind, how);
    }

    println!();
    println!("the bridge can take every node above for this controller alone;");
    println!("original permissions are restored when it releases");
    let groups = survey.affected_groups();
    if !groups.is_empty() {
        println!();
        println!(
            "while bridged, members of {} lose access to this controller",
            groups.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
}

fn verify_claim() -> bool {
    let nodes = ds5_access::discover();
    if nodes.is_empty() {
        println!("  no nodes present to verify");
        return true;
    }
    let mut all_hidden = true;
    for node in nodes {
        // uid 1000 stands in for the desktop user; the ACL check below is what
        // actually matters and is uid independent.
        let open = ds5_access::readable_by(Path::new(&node.path), 1000);
        println!(
            "  {:<20} {}",
            node.path.display(),
            if open { "STILL REACHABLE" } else { "hidden" }
        );
        all_hidden &= !open;
    }
    all_hidden
}

fn main() -> ExitCode {
    let command = std::env::args().nth(1).unwrap_or_else(|| "status".into());
    match command.as_str() {
        "status" => {
            print_status();
            ExitCode::SUCCESS
        }
        "claim" => {
            match ds5_access::clear_stale() {
                Ok(true) => println!("cleared a rule left by an earlier run"),
                Ok(false) => {}
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::FAILURE;
                }
            }
            let survey = ds5_access::survey();
            if !survey.is_supported() {
                eprintln!("refusing to claim on this system:");
                print_status();
                return ExitCode::FAILURE;
            }
            match Claim::engage() {
                Ok(claim) => {
                    println!("claimed; rule at {}", claim.rule_path().display());
                    let ok = verify_claim();
                    // Keep the claim past the verification print.
                    std::mem::forget(claim);
                    if ok {
                        println!("\nthe controller is now invisible to unprivileged programs");
                        ExitCode::SUCCESS
                    } else {
                        eprintln!(
                            "\nsome nodes are still reachable; run `release` and report this"
                        );
                        ExitCode::FAILURE
                    }
                }
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        "release" => match ds5_access::clear_stale() {
            Ok(removed) => {
                println!(
                    "{}",
                    if removed {
                        "released; access handed back"
                    } else {
                        "nothing was claimed"
                    }
                );
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        other => {
            eprintln!("unknown command: {other}");
            eprintln!("usage: ds5-access-cli [status|claim|release]");
            ExitCode::FAILURE
        }
    }
}
