//! Local known-target experiments. No HTTP or submission functionality.
#![allow(dead_code)]
mod bsgs;
#[path = "../../src/gpu.rs"]
mod gpu;
#[path = "../../src/math.rs"]
mod math;
mod precompute;
#[path = "../../src/prepared.rs"]
mod prepared;
#[path = "../../src/search.rs"]
mod search;
mod setup;
#[path = "../../src/validation.rs"]
mod validation;
use clap::{Parser, Subcommand};
use gpu::Gpu;
use math::*;
use prepared::Window;
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
    sync::atomic::AtomicBool,
    time::Instant,
};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Validate {
        #[arg(long,default_value_t=GROUP)]
        group: u64,
    },
    Setup {
        #[arg(long,default_value_t=WALKERS)]
        walkers: usize,
    },
    BsgsBuild {
        #[arg(long)]
        table: PathBuf,
        #[arg(long)]
        table_bits: u32,
    },
    BsgsBench {
        #[arg(long)]
        table: PathBuf,
        #[arg(long, default_value_t = 5)]
        samples: usize,
        #[arg(long, default_value_t = 30.)]
        seconds: f64,
    },
    Precompute {
        #[arg(long)]
        table: PathBuf,
        #[arg(long, default_value_t = 262144)]
        entries: usize,
        #[arg(long, default_value_t = 16)]
        dp: u32,
        #[arg(long, default_value_t = 120.)]
        seconds: f64,
        #[arg(long,default_value_t=WALKERS)]
        walkers: usize,
    },
    RhoBench {
        #[arg(long)]
        table: Option<PathBuf>,
        #[arg(long)]
        empty_table: bool,
        #[arg(long, default_value_t = 5)]
        samples: usize,
        #[arg(long, default_value_t = 60.)]
        seconds: f64,
        #[arg(long,default_value_t=WALKERS)]
        walkers: usize,
        #[arg(long,default_value_t=GROUP)]
        group: u64,
    },
    Sweep {
        #[arg(long, default_value = "128,256,512,1024")]
        groups: String,
        #[arg(long, default_value = "8192,32768,131072,524288")]
        walkers: String,
        #[arg(long, default_value_t = 10.)]
        seconds: f64,
        #[arg(long, default_value_t = 1)]
        repetitions: usize,
    },
    Serve {
        #[arg(long)]
        table: Option<PathBuf>,
        #[arg(long)]
        bsgs: bool,
        #[arg(long,default_value_t=WALKERS)]
        walkers: usize,
        #[arg(long,default_value_t=GROUP)]
        group: u64,
    },
}
fn emit(value: Value) {
    println!("{value}");
    io::stdout().flush().unwrap();
}
fn bounded(seconds: f64) -> Result<(), String> {
    if !seconds.is_finite() || seconds <= 0. || seconds > 3600. {
        Err("Seconds must be in (0,3600]".into())
    } else {
        Ok(())
    }
}
fn population(count: usize) -> Result<(), String> {
    if !(32..=1048576).contains(&count) || count % 8 != 0 {
        Err("Walkers must be a multiple of eight in 32..1048576".into())
    } else {
        Ok(())
    }
}
fn run_rho(
    gpu: &Gpu,
    g: &Window,
    pre: Option<&precompute::Precomputed>,
    target: Point,
    count: usize,
    seed: u64,
    seconds: f64,
) -> Result<Value, String> {
    bounded(seconds)?;
    population(count)?;
    let start = Instant::now();
    let mut s = setup::search(target, count, DP_BITS, seed, g);
    if let Some(table) = pre {
        table.attach(&mut s)?;
    }
    let setup_seconds = start.elapsed().as_secs_f64();
    let scalar = s.run(gpu, seconds, 256, None, 4_000_000, &AtomicBool::new(false))?;
    if let Some(d) = scalar {
        if G.times(d) != target {
            return Err("Independent scalar verification failed".into());
        }
    }
    Ok(
        json!({"curveId":ID,"method":if pre.is_some(){"precomputed-rho"}else{"rho"},"scalarHex":scalar.map(|d|format!("{d:x}")),"solved":scalar.is_some(),"setupSeconds":setup_seconds,"searchSeconds":s.elapsed,"wallSeconds":start.elapsed().as_secs_f64(),"operations":s.operations,"msteps":s.operations as f64/s.elapsed.max(1e-9)/1e6}),
    )
}
fn run() -> Result<(), String> {
    match Cli::parse().command {
        Command::Validate { group } => validation::run(&Gpu::with_group(group)?)?,
        Command::Setup { walkers } => {
            population(walkers)?;
            let target = G.times(N / 3);
            let start = Instant::now();
            let g = Window::new(G);
            let prepare = start.elapsed().as_secs_f64();
            let start = Instant::now();
            let slow = search::Search::new(
                "latency experiment".into(),
                target,
                G,
                N,
                CURVE_B,
                walkers,
                DP_BITS,
                17,
            );
            let reference = start.elapsed().as_secs_f64();
            let start = Instant::now();
            let fast = setup::search(target, walkers, DP_BITS, 17, &g);
            let optimized = start.elapsed().as_secs_f64();
            let start = Instant::now();
            let production = search::Search::new_prepared(
                "latency experiment".into(),
                target,
                G,
                N,
                CURVE_B,
                walkers,
                DP_BITS,
                17,
            );
            let production_seconds = start.elapsed().as_secs_f64();
            if bincode::serialize(&slow).unwrap() != bincode::serialize(&fast).unwrap() {
                return Err("Seeded setup mismatch".into());
            }
            if bincode::serialize(&slow).unwrap() != bincode::serialize(&production).unwrap() {
                return Err("Production seeded setup mismatch".into());
            }
            emit(
                json!({"curveId":ID,"walkers":walkers,"fixedPreparationSeconds":prepare,"referenceSeconds":reference,"preparedSeconds":optimized,"productionSeconds":production_seconds,"speedup":reference/production_seconds,"identical":true}),
            );
        }
        Command::BsgsBuild { table, table_bits } => {
            let start = Instant::now();
            let t = bsgs::Bsgs::build(table_bits)?;
            let build = start.elapsed().as_secs_f64();
            t.save(&table)?;
            emit(
                json!({"curveId":ID,"tableBits":table_bits,"bytes":t.bytes(),"buildSeconds":build,"buildAndSaveSeconds":start.elapsed().as_secs_f64()}),
            );
        }
        Command::BsgsBench {
            table,
            samples,
            seconds,
        } => {
            bounded(seconds)?;
            let start = Instant::now();
            let t = bsgs::Bsgs::load(&table)?;
            emit(
                json!({"event":"loaded","seconds":start.elapsed().as_secs_f64(),"bytes":t.bytes()}),
            );
            let mut rng = Rng(0x544152474554);
            for sample in 0..samples {
                let secret = rng.scalar(N).max(1);
                let q = G.times(secret);
                let start = Instant::now();
                let (got, steps) = t.solve(q, seconds)?;
                if got.is_some() && got != Some(secret) {
                    return Err("BSGS recovered wrong scalar".into());
                }
                emit(
                    json!({"curveId":ID,"method":"bsgs","sample":sample,"solved":got.is_some(),"seconds":start.elapsed().as_secs_f64(),"giantSteps":steps}),
                );
            }
        }
        Command::Precompute {
            table,
            entries,
            dp,
            seconds,
            walkers,
        } => {
            bounded(seconds)?;
            population(walkers)?;
            let gpu = Gpu::new()?;
            let g = Window::new(G);
            let t = precompute::Precomputed::build(&gpu, &g, walkers, dp, entries, seconds)?;
            t.verify()?;
            t.save(&table)?;
            emit(
                json!({"curveId":ID,"entries":t.points.len(),"goal":entries,"dpBits":dp,"operations":t.operations,"buildSeconds":t.build_seconds,"fileBytes":std::fs::metadata(table).map_err(|e|e.to_string())?.len()}),
            );
        }
        Command::RhoBench {
            table,
            empty_table,
            samples,
            seconds,
            walkers,
            group,
        } => {
            bounded(seconds)?;
            population(walkers)?;
            let start = Instant::now();
            let gpu = Gpu::with_group(group)?;
            let g = Window::new(G);
            let mut pre = table
                .map(|p| precompute::Precomputed::load(&p))
                .transpose()?;
            if empty_table {
                pre.as_mut()
                    .ok_or("--empty-table requires --table")?
                    .points
                    .clear();
            }
            emit(
                json!({"event":"ready","startupSeconds":start.elapsed().as_secs_f64(),"curveId":ID,"precomputedPoints":pre.as_ref().map(|t|t.points.len())}),
            );
            let mut rng = Rng(0x544152474554);
            for sample in 0..samples {
                let secret = rng.scalar(N).max(1);
                let mut row = run_rho(
                    &gpu,
                    &g,
                    pre.as_ref(),
                    G.times(secret),
                    walkers,
                    17 + sample as u64,
                    seconds,
                )?;
                if row["solved"] == true && row["scalarHex"] != format!("{secret:x}") {
                    return Err("Wrong known scalar".into());
                }
                row["sample"] = json!(sample);
                emit(row);
            }
        }
        Command::Sweep {
            groups,
            walkers,
            seconds,
            repetitions,
        } => {
            bounded(seconds)?;
            let groups: Vec<u64> = groups
                .split(',')
                .map(|s| s.parse().map_err(|_| "Invalid groups"))
                .collect::<Result<_, _>>()?;
            let counts: Vec<usize> = walkers
                .split(',')
                .map(|s| s.parse().map_err(|_| "Invalid walkers"))
                .collect::<Result<_, _>>()?;
            for &n in &counts {
                population(n)?;
            }
            let g = Window::new(G);
            let target = G.times(N / 3);
            for repetition in 0..repetitions {
                let mut order = groups.clone();
                if repetition % 2 == 1 {
                    order.reverse();
                }
                for group in order {
                    let gpu = Gpu::with_group(group)?;
                    let mut populations = counts.clone();
                    if repetition % 2 == 1 {
                        populations.reverse();
                    }
                    for count in populations {
                        let mut row = run_rho(&gpu, &g, None, target, count, 17, seconds)?;
                        row["group"] = json!(group);
                        row["walkers"] = json!(count);
                        row["repetition"] = json!(repetition);
                        emit(row);
                    }
                }
            }
        }
        Command::Serve {
            table,
            bsgs,
            walkers,
            group,
        } => {
            population(walkers)?;
            let start = Instant::now();
            let bt = if bsgs {
                Some(bsgs::Bsgs::load(
                    table.as_ref().ok_or("BSGS needs --table")?,
                )?)
            } else {
                None
            };
            let pre = if !bsgs {
                table
                    .map(|p| precompute::Precomputed::load(&p))
                    .transpose()?
            } else {
                None
            };
            let gpu = if bsgs {
                None
            } else {
                Some(Gpu::with_group(group)?)
            };
            let g = Window::new(G);
            emit(
                json!({"event":"ready","curveId":ID,"startupSeconds":start.elapsed().as_secs_f64()}),
            );
            for line in io::stdin().lock().lines() {
                let line = line.map_err(|e| e.to_string())?;
                let req: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
                let x = u128::from_str_radix(req["xHex"].as_str().ok_or("Missing xHex")?, 16)
                    .map_err(|e| e.to_string())?;
                let y = u128::from_str_radix(req["yHex"].as_str().ok_or("Missing yHex")?, 16)
                    .map_err(|e| e.to_string())?;
                let q = Point {
                    x,
                    y,
                    infinity: false,
                };
                if !q.valid(CURVE_B) || !q.times(N).infinity {
                    return Err("Invalid worker target".into());
                }
                let seconds = req["seconds"].as_f64().unwrap_or(30.);
                bounded(seconds)?;
                let mut row = if let Some(t) = &bt {
                    let start = Instant::now();
                    let (got, steps) = t.solve(q, seconds)?;
                    json!({"scalarHex":got.map(|d|format!("{d:x}")),"solved":got.is_some(),"wallSeconds":start.elapsed().as_secs_f64(),"giantSteps":steps})
                } else {
                    run_rho(
                        gpu.as_ref().unwrap(),
                        &g,
                        pre.as_ref(),
                        q,
                        walkers,
                        req["seed"].as_u64().unwrap_or(17),
                        seconds,
                    )?
                };
                row["id"] = req["id"].clone();
                emit(row);
            }
        }
    }
    Ok(())
}
fn main() {
    if let Err(e) = objc::rc::autoreleasepool(run) {
        eprintln!("Error: {e}");
        std::process::exit(1)
    }
}
