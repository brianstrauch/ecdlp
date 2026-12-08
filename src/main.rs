mod gpu;
mod math;
mod prepared;
mod search;
mod validation;
use clap::{Parser, Subcommand};
use gpu::Gpu;
use math::*;
use search::Search;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Parser)]
#[command(about = "Checkpointed negation rho using native fields and in-place Metal inversion")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Show the compile-time curve and production configuration without a GPU.
    Info,
    /// Verify independent arithmetic, walks, collision recovery and checkpoints.
    SelfTest,
    /// Bounded known-target search measurement (not a challenge solution).
    Benchmark {
        #[arg(long, default_value_t = 20.0)]
        seconds: f64,
    },
    /// Solve the supplied challenge, optionally continuing its exact scalar state.
    Solve {
        #[arg(long)]
        challenge: PathBuf,
        #[arg(long)]
        resume: Option<PathBuf>,
        #[arg(long)]
        checkpoint: PathBuf,
        #[arg(long)]
        output: PathBuf,
        /// Zero searches until recovery or Ctrl-C; timed exits always checkpoint.
        #[arg(long, default_value_t = 0.0)]
        seconds: f64,
        #[arg(long, default_value_t = 4_000_000)]
        max_points: usize,
    },
}
fn hex(s: &str) -> Result<u128, String> {
    u128::from_str_radix(s.strip_prefix("0x").unwrap_or(s), 16).map_err(|e| e.to_string())
}
fn duration(seconds: f64) -> Result<(), String> {
    if !seconds.is_finite() || seconds < 0.0 {
        Err("Duration must be finite and nonnegative".into())
    } else {
        Ok(())
    }
}
fn atomic_json(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    let temporary = path.with_extension("json.tmp");
    let mut file = fs::File::create(&temporary).map_err(|e| e.to_string())?;
    file.write_all(&serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    file.write_all(b"\n").map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    fs::rename(&temporary, path).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn run() -> Result<(), String> {
    let started = Instant::now();
    let args = Cli::parse();
    if matches!(args.command, Command::Info) {
        println!(
            "{}",
            serde_json::json!({"curveId":ID,"bits":BITS,"fieldPrime":format!("{P:x}"),"order":format!("{N:x}"),"curveB":format!("{CURVE_B:x}"),"generatorX":format!("{:x}",G.x),"generatorY":format!("{:x}",G.y),"walkers":WALKERS,"dpBits":DP_BITS,"group":GROUP,"batch":1,"checkpointVersion":2})
        );
        return Ok(());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, std::sync::atomic::Ordering::Relaxed))
        .map_err(|e| e.to_string())?;
    let gpu = Gpu::new()?;
    match args.command {
        Command::Info => unreachable!(),
        Command::SelfTest => validation::run(&gpu),
        Command::Benchmark { seconds } => {
            duration(seconds)?;
            if seconds == 0.0 {
                return Err("Benchmark needs a positive duration".into());
            }
            let init = Instant::now();
            let mut search = Search::new_prepared(
                "benchmark".into(),
                G.times(0x71dd3a91efc15b326b % N),
                G,
                N,
                CURVE_B,
                WALKERS,
                DP_BITS,
                17,
            );
            let initialization = init.elapsed().as_secs_f64();
            search.run(&gpu, seconds, 256, None, 4_000_000, &stop)?;
            println!(
                "{}",
                serde_json::json!({"curveId":ID,"operations":search.operations,"searchSeconds":search.elapsed,"millionStepsPerSecond":search.operations as f64/search.elapsed/1e6,"initializationSeconds":initialization,"invocationWallSeconds":started.elapsed().as_secs_f64(),"scope":"Bounded known-target benchmark, not an actual challenge solve"})
            );
            Ok(())
        }
        Command::Solve {
            challenge,
            resume,
            checkpoint,
            output,
            seconds,
            max_points,
        } => {
            duration(seconds)?;
            if max_points == 0 {
                return Err("max-points must be positive".into());
            }
            let data: serde_json::Value =
                serde_json::from_slice(&fs::read(&challenge).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            if data["curve"]["id"] != ID || data["curve"]["bits"].as_u64() != Some(BITS as u64) {
                return Err(format!("This binary only handles {ID}"));
            }
            let key = &data["curve"]["publicKey"];
            let target = Point {
                x: hex(key["xHex"].as_str().ok_or("Missing xHex")?)?,
                y: hex(key["yHex"].as_str().ok_or("Missing yHex")?)?,
                infinity: false,
            };
            if !target.valid(CURVE_B) || !target.times(N).infinity {
                return Err("Invalid challenge point or subgroup".into());
            }
            let round = data["beacon"]["round"].as_u64().ok_or("Missing round")?;
            let date = data["beacon"]["utcDate"]
                .as_str()
                .ok_or("Missing UTC date")?;
            if key["round"].as_u64() != Some(round) || key["curveId"] != ID {
                return Err("Challenge identity mismatch".into());
            }
            let label = format!("{ID} {date} round {round}");
            let mut search = if let Some(path) = resume {
                Search::load(&path)?
            } else {
                let seed = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos() as u64;
                eprintln!("Initializing {WALKERS} walks for {label}");
                Search::new_prepared(label.clone(), target, G, N, CURVE_B, WALKERS, DP_BITS, seed)
            };
            if search.order != N
                || search.generator != G
                || search.curve_b != CURVE_B
                || search.target != target
                || search.label != label
            {
                return Err("Checkpoint does not match this curve, round and target".into());
            }
            eprintln!(
                "Searching {label}; Ctrl-C checkpoints to {}",
                checkpoint.display()
            );
            // A collision saved before a crash can recreate its result file.
            let retained = search.walks.iter().filter(|w| w.found == 1).find_map(|w| {
                search
                    .points
                    .get(&(w.x.value(), w.y.value()))
                    .and_then(|old| search.collision(*old, *w))
            });
            let recovered = if retained.is_some() {
                retained
            } else {
                if search.walks.len() < WALKERS {
                    eprintln!("Expanding {} saved walkers to {WALKERS}; existing points and equations are retained", search.walks.len());
                    search.ensure_walkers(WALKERS);
                }
                search.run(&gpu, seconds, 256, Some(&checkpoint), max_points, &stop)?
            };
            if let Some(scalar) = recovered {
                if scalar == 0 || scalar >= N || G.times(scalar) != target {
                    return Err("Recovered scalar failed independent verification".into());
                }
                search.save(&checkpoint)?;
                let width = ((BITS + 7) / 8 * 2) as usize;
                let result = serde_json::json!({"curveId":ID,"round":round,"utcDate":date,"challenge":label,"scalarHex":format!("{scalar:0width$x}"),"publicKeyX":format!("{:0width$x}",target.x),"publicKeyY":format!("{:0width$x}",target.y),"operations":search.operations,"searchSeconds":search.elapsed,"invocationWallSeconds":started.elapsed().as_secs_f64(),"verified":true});
                atomic_json(&output, &result)?;
                eprintln!("Verified solution saved to {}", output.display());
            } else {
                eprintln!("Progress saved after {} total steps", search.operations);
            }
            Ok(())
        }
    }
}
fn main() {
    if let Err(error) = objc::rc::autoreleasepool(run) {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}
