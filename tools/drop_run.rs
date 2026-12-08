use crate::{
    client::{self, HANDLE, REPO},
    log,
    runner::Awake,
    sleep,
    state::{atomic, lock, read, Timing},
    stop_flag,
    submission::Publisher,
    unix_time,
    worker::{retry, Worker},
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use clap::Args;
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{atomic::Ordering, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Args)]
pub struct DropArgs {
    #[arg(long, required = true)]
    pub drop: i64,
    #[arg(long, required = true)]
    pub submit: bool,
}
pub fn profile(bits: u32, lab: &Path) -> (&'static str, Vec<String>) {
    match bits {
        36 => (
            "BSGS; prebuilt 256 MiB table",
            vec![
                "--bsgs".into(),
                "--table".into(),
                lab.join("bsgs-36-24.bin").display().to_string(),
            ],
        ),
        64 => (
            "Apple Metal; rho with precomputed endpoints",
            vec![
                "--table".into(),
                lab.join("precompute-64.bin").display().to_string(),
            ],
        ),
        _ => ("Apple Metal; negation rho", Vec::new()),
    }
}
pub fn run(root: &Path, args: DropArgs) -> Result<()> {
    ensure!(args.submit, "Live submissions require --submit");
    let drop = DateTime::<Utc>::from_timestamp(args.drop, 0).context("Invalid drop time")?;
    let date = drop.format("%Y-%m-%d").to_string();
    ensure!(
        client::midnight(&date)? == args.drop,
        "Drop must be at midnight UTC"
    );
    let deadline = args.drop + 86400;
    ensure!(
        unix_time() < deadline,
        "The requested daily round has ended"
    );
    let round = client::anchor(args.drop)?;
    let lab = root.join("state/latency");
    let dir = lab.join("live-drop").join(round.to_string());
    let _lock = lock(&dir)?;
    let stop = stop_flag()?;
    let _awake = Awake::for_pid(std::process::id())?;
    let mut workers = Vec::new();
    let mut initial = json!({});
    for bits in [36, 52, 64, 80] {
        let id = format!("ecdlp-{bits}");
        let output = dir.join(&id);
        std::fs::create_dir_all(&output)?;
        let (method, flags) = profile(bits, &lab);
        let worker = Worker::start(
            &lab.join("bin").join(format!("ecdlp-latency-{bits}")),
            &flags,
            &output.join("worker.log"),
            &id,
            &stop,
        )?;
        let key = bits.to_string();
        initial[&key] = json!({"phase":"ready","startupSeconds":worker.startup});
        if output.join("receipt.json").exists() {
            let receipt = read(&output.join("receipt.json"))?;
            initial[&key]["phase"] = "submitted".into();
            initial[&key]["proof_url"] = receipt["proof_url"].clone();
        }
        workers.push((id, key, method, output, worker));
    }
    let path = dir.join("status.json");
    atomic(&path, &initial)?;
    let status = Mutex::new(initial);
    let update = |key: &str, phase: &str, proof: Value| -> Result<()> {
        let mut status = status.lock().expect("status mutex");
        status[key]["phase"] = phase.into();
        if !proof.is_null() {
            status[key]["proof_url"] = proof;
        }
        atomic(&path, &*status)
    };
    log(format!(
        "Four workers ready for round {round} on {date} UTC"
    ));
    while unix_time() < args.drop && !stop.load(Ordering::Relaxed) {
        sleep(
            Duration::from_secs((args.drop - unix_time()).clamp(0, 60) as u64),
            &stop,
        );
    }
    thread::scope(|scope| -> Result<()> {
        let targets: Vec<_> = workers
            .iter()
            .map(|(id, _, _, _, _)| id.clone())
            .map(|id| {
                let (stop, date) = (&stop, &date);
                scope.spawn(move || retry(stop, deadline, 1, || client::fetch(&id, date, round)))
            })
            .collect();
        let mut uploads = Vec::new();
        for ((id, key, method, output, mut worker), target) in workers.into_iter().zip(targets) {
            let (challenge, target) = target.join().expect("target worker")?;
            let challenge_path = output.join("challenge.json");
            if challenge_path.exists() {
                let saved = client::Target::parse(&read(&challenge_path)?)?;
                saved.expect(&id, round)?;
                ensure!(
                    saved.point == target.point,
                    "Stored target changed in the same round"
                );
            }
            atomic(&challenge_path, &challenge)?;
            let receipt_path = output.join("receipt.json");
            if receipt_path.exists() {
                let receipt = read(&receipt_path)?;
                target.proof(&receipt["proof"], HANDLE, REPO)?;
                continue;
            }
            let result_path = output.join("solution.json");
            let result = if result_path.exists() {
                read(&result_path)?
            } else {
                update(&key, "solving", Value::Null)?;
                let bench = output.join("benchmarks.json");
                let prior = if bench.exists() {
                    read(&bench)?["attempts"]
                        .as_array()
                        .cloned()
                        .context("Invalid benchmark attempts")?
                } else {
                    Vec::new()
                };
                let mut attempts = prior;
                let mut startup = worker.startup;
                loop {
                    ensure!(
                        !stop.load(Ordering::Relaxed) && unix_time() < deadline,
                        "{id} search stopped"
                    );
                    let timing = Timing::begin(&output)?;
                    let started = Instant::now();
                    let (x, y) = target.point;
                    let seed = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u64;
                    let query = json!({"id":id,"xHex":format!("{x:x}"),"yHex":format!("{y:x}"),
                        "seed":seed,"seconds":(deadline-unix_time()).clamp(1,3600)});
                    let response = worker.solve(&query, 3630, &stop);
                    timing.finish(
                        &output,
                        startup + started.elapsed().as_secs_f64(),
                        response.is_ok(),
                    )?;
                    startup = 0.;
                    let mut result = response?;
                    let mut attempt = result.clone();
                    attempt
                        .as_object_mut()
                        .context("Invalid solver reply")?
                        .remove("scalarHex");
                    attempts.push(attempt);
                    atomic(
                        &bench,
                        &json!({"startupSeconds":worker.startup,"attempts":attempts}),
                    )?;
                    if result["solved"] == true {
                        result["curveId"] = id.clone().into();
                        result["round"] = round.into();
                        result["publicKeyX"] = format!("{x:x}").into();
                        result["publicKeyY"] = format!("{y:x}").into();
                        target.solution(&result)?;
                        atomic(&result_path, &result)?;
                        break result;
                    }
                }
            };
            update(&key, "solved", Value::Null)?;
            let (stop, update) = (&stop, &update);
            uploads.push(scope.spawn(move || -> Result<()> {
                let publisher = Publisher {
                    target: &target,
                    directory: &output,
                    handle: HANDLE,
                    repo: REPO,
                    method,
                };
                let receipt = retry(stop, deadline, 5, || {
                    publisher.publish(&result, client::request)
                })?;
                log(format!("Accepted {id} {}", receipt["proof_url"]));
                update(&key, "submitted", receipt["proof_url"].clone())
            }));
        }
        for upload in uploads {
            upload.join().expect("submission thread")?;
        }
        Ok(())
    })
}
