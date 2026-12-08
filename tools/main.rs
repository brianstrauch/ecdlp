mod bench;
mod client;
mod drop_run;
mod runner;
mod service;
mod state;
mod submission;
mod worker;

use anyhow::{Context, Result};
use chrono::Utc;
use clap::{Parser, Subcommand};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(about = "Build, benchmark, and run ecdlp.live solvers")]
struct Cli {
    /// Project checkout or installed runtime directory.
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    Build(bench::BuildArgs),
    ValidateGpu,
    Bench {
        #[arg(value_enum)]
        phase: bench::Phase,
    },
    Verify(bench::BuildArgs),
    Run(runner::RunArgs),
    Service(service::ServiceArgs),
    NextDrop(drop_run::DropArgs),
}
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn unix_time() -> i64 {
    Utc::now().timestamp()
}
fn log(message: impl std::fmt::Display) {
    println!("{} {message}", now());
}
fn stop_flag() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [libc::SIGINT, libc::SIGTERM] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    Ok(stop)
}
fn sleep(duration: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + duration;
    while !stop.load(Ordering::Relaxed) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        thread::sleep(left.min(Duration::from_millis(200)));
    }
}
fn run() -> Result<()> {
    // Match the Python runner's private file defaults.
    unsafe {
        libc::umask(0o077);
    }
    let args = Cli::parse();
    let root = args
        .root
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        .canonicalize()
        .context("Resolving --root")?;
    match args.command {
        Action::Build(args) => bench::build(&root, &args),
        Action::ValidateGpu => bench::validate_gpu(&root),
        Action::Bench { phase } => bench::run(&root, phase),
        Action::Verify(args) => bench::verify(&root, args),
        Action::Run(args) => runner::run(&root, args),
        Action::Service(args) => service::run(&root, args),
        Action::NextDrop(args) => drop_run::run(&root, args),
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
