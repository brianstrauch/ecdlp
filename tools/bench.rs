use crate::{
    client::{self, Curve, Target, BITS},
    state::{atomic, read},
    stop_flag,
    worker::Worker,
};
use anyhow::{bail, ensure, Context, Result};
use clap::{Args, ValueEnum};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs,
    io::{Read, Seek},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Args)]
pub struct BuildArgs {
    #[arg(long, default_value = "cargo")]
    cargo: PathBuf,
    #[arg(long)]
    offline: bool,
    #[arg(long,num_args=1..)]
    bits: Vec<u32>,
    /// Build the isolated experiments instead of the production solvers.
    #[arg(long)]
    latency: bool,
}
#[derive(Clone, ValueEnum)]
pub enum Phase {
    Bsgs,
    Bsgs36Large,
    Precompute64,
    Precompute80,
    Sweep,
    Workers,
    Discovery,
}

fn capture(command: &mut Command, timeout: u64) -> Result<Output> {
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = command
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::from(stderr.try_clone()?))
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result?;
                bail!("Timed out running {command:?}");
            }
        }
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    stdout.rewind()?;
    stderr.rewind()?;
    stdout.read_to_end(&mut out)?;
    stderr.read_to_end(&mut err)?;
    Ok(Output {
        status,
        stdout: out,
        stderr: err,
    })
}
fn checked(out: &Output) -> Result<()> {
    ensure!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}
fn cargo(root: &Path, args: &BuildArgs, action: &str, bin: &str, extra: &[&str]) -> Command {
    let mut command = Command::new(&args.cargo);
    command
        .current_dir(root)
        .args([action, "--locked", "--release", "--bin", bin])
        .args(extra);
    if args.offline {
        command.arg("--offline");
    }
    command
}
pub fn build(root: &Path, args: &BuildArgs) -> Result<()> {
    let bits = if args.bits.is_empty() {
        &BITS[..]
    } else {
        &args.bits
    };
    ensure!(
        bits.iter().all(|b| BITS.contains(b)),
        "Unsupported curve size"
    );
    let (bin, dir) = if args.latency {
        ("ecdlp-latency", root.join("state/latency/bin"))
    } else {
        ("ecdlp", root.join("bin"))
    };
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(|path| root.join(path))
        .unwrap_or_else(|| root.join("target"));
    fs::create_dir_all(&dir)?;
    for bits in bits {
        let feature = format!("curve{bits}");
        let flags = ["--no-default-features", "--features", &feature];
        if args.latency {
            ensure!(
                cargo(root, args, "test", bin, &flags).status()?.success(),
                "CPU tests failed for {bits}"
            );
        }
        ensure!(
            cargo(root, args, "build", bin, &flags).status()?.success(),
            "Build failed for {bits}"
        );
        let temp = tempfile::NamedTempFile::new_in(&dir)?;
        fs::copy(target.join("release").join(bin), temp.path())?;
        let binary = dir.join(format!("{bin}-{bits}"));
        temp.persist(&binary)?;
        if !args.latency {
            ensure!(
                Command::new(binary).arg("info").status()?.success(),
                "Cannot read solver info"
            );
        }
    }
    Ok(())
}
pub fn validate_gpu(root: &Path) -> Result<()> {
    let mut rows = Vec::new();
    for bits in BITS {
        let bin = root.join("bin").join(format!("ecdlp-{bits}"));
        println!("Validating {bits}");
        let started = Instant::now();
        let out = capture(Command::new(&bin).arg("self-test"), 300)?;
        rows.push(json!({"bits":bits,"seconds":started.elapsed().as_secs_f64(),"exit_code":out.status.code(),
            "stdout":String::from_utf8_lossy(&out.stdout),"stderr":String::from_utf8_lossy(&out.stderr),
            "binary_sha256":hex::encode(Sha256::digest(fs::read(bin)?))}));
        atomic(&root.join("benchmarks/validation.json"), &rows)?;
        checked(&out)?;
        println!("Passed {bits}");
    }
    Ok(())
}

struct Lab {
    state: PathBuf,
    output: PathBuf,
}
impl Lab {
    fn new(root: &Path) -> Result<Self> {
        let lab = Self {
            state: root.join("state/latency"),
            output: root.join("benchmarks/latency"),
        };
        fs::create_dir_all(&lab.state)?;
        fs::create_dir_all(&lab.output)?;
        Ok(lab)
    }
    fn bin(&self, bits: u32) -> PathBuf {
        self.state.join("bin").join(format!("ecdlp-latency-{bits}"))
    }
    fn trial(&self, tag: &str, bits: u32, args: &[&str], timeout: u64) -> Result<()> {
        let binary = self.bin(bits);
        let started = Instant::now();
        let out = capture(Command::new(&binary).args(args), timeout)?;
        fs::write(self.output.join(format!("{tag}.stderr.log")), &out.stderr)?;
        let rows = String::from_utf8(out.stdout.clone())?
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(serde_json::from_str::<Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let command = std::iter::once(binary.to_string_lossy().as_ref())
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let record = json!({"command":command,"processWallSeconds":started.elapsed().as_secs_f64(),"exitCode":out.status.code(),"rows":rows});
        atomic(&self.output.join(format!("{tag}.json")), &record)?;
        checked(&out)?;
        println!("{tag} {record}");
        Ok(())
    }
    fn bsgs(&self, bits: u32, table_bits: u32, tag: &str) -> Result<PathBuf> {
        let table = self.state.join(format!("{tag}.bin"));
        let path = table.to_str().context("Table path is not UTF-8")?;
        self.trial(
            &format!("{tag}-build"),
            bits,
            &[
                "bsgs-build",
                "--table",
                path,
                "--table-bits",
                &table_bits.to_string(),
            ],
            600,
        )?;
        self.trial(
            &format!("{tag}-queries"),
            bits,
            &[
                "bsgs-bench",
                "--table",
                path,
                "--samples",
                "7",
                "--seconds",
                "20",
            ],
            180,
        )?;
        Ok(table)
    }
    fn precompute(&self, bits: u32) -> Result<()> {
        let table = self.state.join(format!("precompute-{bits}.bin"));
        let path = table.to_str().context("Table path is not UTF-8")?;
        let (entries, dp, samples, seconds) = if bits == 64 {
            ("262144", "16", "7", "45")
        } else {
            ("65536", "18", "3", "10")
        };
        self.trial(
            &format!("precompute-{bits}-build"),
            bits,
            &[
                "precompute",
                "--table",
                path,
                "--entries",
                entries,
                "--dp",
                dp,
                "--seconds",
                "120",
            ],
            150,
        )?;
        for (label, extra) in [
            ("plain", vec![]),
            ("base-g", vec!["--table", path, "--empty-table"]),
            ("prepared", vec!["--table", path]),
        ] {
            let mut args = vec!["rho-bench", "--samples", samples, "--seconds", seconds];
            args.extend(extra);
            self.trial(&format!("precompute-{bits}-{label}"), bits, &args, 400)?;
        }
        Ok(())
    }
    fn workers(&self, bits: u32, table: Option<&Path>) -> Result<()> {
        let stop = stop_flag()?;
        let curve = Curve::load(&format!("ecdlp-{bits}"))?;
        let targets = worker_secrets(bits)?
            .into_iter()
            .map(|secret| (secret, curve.times(secret, curve.g).unwrap()))
            .collect::<Vec<_>>();
        let tag = format!(
            "workers-{bits}{}",
            if table.is_some() { "-bsgs" } else { "" }
        );
        let path = self.output.join(format!("{tag}.stderr.log"));
        fs::write(&path, [])?;
        let args = table
            .map(|table| {
                vec![
                    "--bsgs".into(),
                    "--table".into(),
                    table.display().to_string(),
                ]
            })
            .unwrap_or_default();
        let mut rows = Vec::new();
        for warm in [false, true] {
            let mut worker = None;
            for (i, (secret, (x, y))) in targets.iter().enumerate() {
                let started = Instant::now();
                let startup = if worker.is_none() {
                    worker = Some(Worker::start(
                        &self.bin(bits),
                        &args,
                        &path,
                        &curve.id,
                        &stop,
                    )?);
                    worker.as_ref().unwrap().startup
                } else {
                    0.
                };
                let reply=worker.as_mut().unwrap().solve(&json!({"id":i,"xHex":format!("{x:x}"),"yHex":format!("{y:x}"),"seconds":30,"seed":17+i}),90,&stop)?;
                ensure!(
                    reply["solved"] == true && client::hex(&reply["scalarHex"])? == *secret,
                    "Worker did not recover known scalar"
                );
                let mut row = json!({"bits":bits,"warm":warm,"sample":i,"startupWallSeconds":startup,"requestWallSeconds":started.elapsed().as_secs_f64()});
                for key in ["setupSeconds", "searchSeconds", "wallSeconds"] {
                    if let Some(value) = reply.get(key) {
                        row[key] = value.clone();
                    }
                }
                rows.push(row);
                if !warm {
                    worker = None;
                }
            }
        }
        atomic(&self.output.join(format!("{tag}.json")), &rows)
    }
}
// Fixed scalar fixtures from the original benchmark, so previous runs remain comparable.
fn worker_secrets(bits: u32) -> Result<[u128; 7]> {
    Ok(match bits {
        36 => [
            0x282d309a0,
            0xac50294a,
            0xd8923acda,
            0x5acde99ce,
            0x151001ade,
            0x79df68e6a,
            0x93be2e87d,
        ],
        52 => [
            0x2acae82d309a0,
            0x80f7ac50294a,
            0xd64278923acda,
            0x5d605acde99ce,
            0x1e00f51001ade,
            0x72b4b9df68e6a,
            0x99d523be2e87d,
        ],
        _ => bail!("No worker benchmark fixtures for {bits}"),
    })
}

pub fn run(root: &Path, phase: Phase) -> Result<()> {
    let lab = Lab::new(root)?;
    match phase {
        Phase::Bsgs => {
            lab.bsgs(36, 18, "bsgs-36")?;
            lab.bsgs(52, 26, "bsgs-52")?;
        }
        Phase::Bsgs36Large => {
            lab.bsgs(36, 22, "bsgs-36-22")?;
            let table = lab.bsgs(36, 24, "bsgs-36-24")?;
            lab.workers(36, Some(&table))?;
        }
        Phase::Precompute64 => lab.precompute(64)?,
        Phase::Precompute80 => lab.precompute(80)?,
        Phase::Sweep => lab.trial(
            "metal-sweep",
            80,
            &["sweep", "--seconds", "5", "--repetitions", "2"],
            600,
        )?,
        Phase::Workers => {
            for bits in [36, 52] {
                lab.workers(bits, None)?;
            }
        }
        Phase::Discovery => {
            let overview = client::request("/api/overview", None)?;
            let date = client::string(&overview["beacon"]["utcDate"])?;
            let round = client::integer(&overview["beacon"]["round"])?;
            let fetch = |bits| -> Result<String> {
                let id = format!("ecdlp-{bits}");
                client::fetch(&id, date, round)?;
                Ok(id)
            };
            let mut rows = Vec::new();
            for mode in ["serial", "parallel", "parallel", "serial"] {
                let started = Instant::now();
                let curves = if mode == "serial" {
                    BITS.into_iter().map(fetch).collect::<Result<Vec<_>>>()?
                } else {
                    thread::scope(|scope| {
                        let jobs = BITS.map(|bits| scope.spawn(move || fetch(bits)));
                        jobs.into_iter()
                            .map(|job| job.join().expect("discovery thread"))
                            .collect::<Result<Vec<_>>>()
                    })?
                };
                rows.push(
                    json!({"mode":mode,"seconds":started.elapsed().as_secs_f64(),"curves":curves}),
                );
            }
            atomic(&lab.output.join("discovery.json"), &rows)?;
        }
    }
    Ok(())
}

fn record(
    lab: &Lab,
    records: &mut Vec<Value>,
    name: &str,
    command: &mut Command,
    timeout: u64,
) -> Result<Output> {
    let args = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(OsStr::to_string_lossy)
        .map(|s| s.into_owned())
        .collect::<Vec<_>>();
    let start = Instant::now();
    let output = capture(command, timeout)?;
    records.push(json!({"name":name,"command":args,"seconds":start.elapsed().as_secs_f64(),"exitCode":output.status.code(),
        "stdout":String::from_utf8_lossy(&output.stdout),"stderr":String::from_utf8_lossy(&output.stderr)}));
    atomic(&lab.output.join("verification.json"), records)?;
    checked(&output)?;
    println!("{name} passed");
    Ok(output)
}
pub fn verify(root: &Path, mut args: BuildArgs) -> Result<()> {
    ensure!(
        args.bits.is_empty() || BITS.iter().all(|b| args.bits.contains(b)),
        "Verification requires all five curves"
    );
    let lab = Lab::new(root)?;
    let mut rows = Vec::new();
    args.latency = true;
    build(root, &args)?;
    let mut setup = Vec::new();
    for bits in BITS {
        let output = record(
            &lab,
            &mut rows,
            &format!("Isolated setup {bits}"),
            Command::new(lab.bin(bits)).arg("setup"),
            90,
        )?;
        setup.push(serde_json::from_slice::<Value>(&output.stdout)?);
    }
    atomic(&lab.output.join("setup-confirmation.json"), &setup)?;
    args.latency = false;
    build(root, &args)?;
    record(
        &lab,
        &mut rows,
        "Rust protocol and runner tests",
        &mut cargo(root, &args, "test", "ecdlpctl", &["--features", "tooling"]),
        600,
    )?;
    for bits in BITS {
        let binary = root.join(format!("bin/ecdlp-{bits}"));
        record(
            &lab,
            &mut rows,
            &format!("Production GPU validation {bits}"),
            Command::new(&binary).arg("self-test"),
            300,
        )?;
        rows.last_mut().unwrap()["binarySha256"] =
            hex::encode(Sha256::digest(fs::read(binary)?)).into();
    }
    for (bits, secret) in [
        (36, 0x282d309a0),
        (52, 0x80f7ac50294a),
        (64, 0xd6427b268923acda),
    ] {
        let curve = Curve::load(&format!("ecdlp-{bits}"))?;
        let (x, y) = curve.times(secret, curve.g).unwrap();
        let date = "2026-12-07";
        let round = client::anchor(client::midnight(date)?)?;
        let challenge = json!({"curve":{"id":curve.id,"bits":bits,"track":"prime","publicKey":{
            "curveId":curve.id,"round":round,"xHex":format!("{x:x}"),"yHex":format!("{y:x}"),"compressedHex":curve.compressed((x,y))
        }},"beacon":{"round":round,"utcDate":date}});
        let smoke = lab.state.join("smoke");
        fs::create_dir_all(&smoke)?;
        let dir = tempfile::tempdir_in(smoke)?;
        let path = dir.path().join("challenge.json");
        atomic(&path, &challenge)?;
        let result = dir.path().join("solution.json");
        record(
            &lab,
            &mut rows,
            &format!("Production full-width known target {bits}"),
            Command::new(root.join(format!("bin/ecdlp-{bits}")))
                .arg("solve")
                .arg("--challenge")
                .arg(path)
                .arg("--checkpoint")
                .arg(dir.path().join("checkpoint.bin"))
                .arg("--output")
                .arg(&result)
                .args(["--seconds", "45"]),
            60,
        )?;
        let solution = read(&result)?;
        ensure!(
            solution["verified"] == true
                && Target::parse(&challenge)?.solution(&solution)? == secret,
            "Known target verification failed"
        );
        rows.last_mut().unwrap()["independentlyVerified"] = true.into();
        rows.last_mut().unwrap()["searchSeconds"] = solution["searchSeconds"].clone();
    }
    atomic(&lab.output.join("verification.json"), &rows)
}
