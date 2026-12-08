use crate::{
    client::{self, Target, BITS, HANDLE, METHOD, REPO},
    log, now, sleep,
    state::{self, atomic, read, Timing},
    stop_flag,
    submission::Publisher,
    unix_time,
};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use clap::Args;
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Args)]
pub struct RunArgs {
    #[arg(long)]
    pub state: Option<PathBuf>,
    #[arg(long,default_value=HANDLE)]
    pub handle: String,
    #[arg(long,default_value=REPO)]
    pub repo: String,
    #[arg(long,num_args=1..)]
    pub curves: Vec<String>,
    #[arg(long)]
    pub submit: bool,
    #[arg(long)]
    pub watch: bool,
    #[arg(long)]
    pub once: bool,
    #[arg(long, default_value_t = 300.)]
    pub slice_seconds: f64,
}

pub fn interrupt(child: &Child) {
    // Only signal a child that this process owns.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
}

pub struct Awake(Child);
impl Awake {
    pub fn for_pid(pid: u32) -> Result<Self> {
        Ok(Self(
            Command::new("/usr/bin/caffeinate")
                .args(["-i", "-w", &pid.to_string()])
                .spawn()?,
        ))
    }
}
impl Drop for Awake {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Task {
    dir: PathBuf,
    data: Value,
    target: Target,
}
impl Task {
    fn key(&self) -> String {
        format!("{}/{}", self.target.curve.id, self.target.round)
    }
}
struct Runner<'a> {
    args: RunArgs,
    root: &'a Path,
    state: PathBuf,
    stop: Arc<AtomicBool>,
    status: Value,
    drop: Option<i64>,
}
fn ordered_key(t: &Task, current: u64) -> (u32, bool, u64) {
    (
        t.target.curve.bits,
        t.target.round != current,
        t.target.round,
    )
}
impl Runner<'_> {
    fn due(&self) -> bool {
        self.drop.is_some_and(|drop| unix_time() >= drop - 5)
    }
    fn record(&mut self, key: Option<&str>, fields: Value) -> Result<()> {
        let object = match key {
            Some(key) => &mut self.status["tasks"][key],
            None => &mut self.status,
        };
        for (name, value) in fields.as_object().unwrap() {
            object[name] = value.clone();
        }
        self.status["updated_at"] = now().into();
        atomic(&self.state.join("status.json"), &self.status)
    }
    fn discover(&mut self) -> Result<Vec<Task>> {
        self.discover_with(&client::request, unix_time)
    }
    fn discover_with(
        &mut self,
        api: &(impl Fn(&str, Option<&Value>) -> Result<Value> + Sync),
        clock: impl Fn() -> i64,
    ) -> Result<Vec<Task>> {
        let overview = api("/api/overview", None)?;
        let date = client::string(&overview["beacon"]["utcDate"])?;
        let round = client::integer(&overview["beacon"]["round"])?;
        let day = client::midnight(date)?;
        ensure!(round == client::anchor(day)?, "Invalid catalog round");
        let drop = day + 86400;
        ensure!(
            overview.get("nextDropSec").is_none_or(|v| v == drop),
            "Catalog drop date mismatch"
        );
        self.drop = Some(drop);
        self.record(None,json!({"catalog_round":round,"next_drop_at":DateTime::<Utc>::from_timestamp(drop,0).context("Invalid drop date")?.to_rfc3339()}))?;
        if clock() >= drop - 5 {
            return Ok(Vec::new());
        }
        let entries = overview["curves"]
            .as_array()
            .context("Missing catalog curves")?;
        let current = thread::scope(|scope| -> Result<Vec<Task>> {
            let mut jobs = Vec::new();
            for entry in entries {
                if entry["track"] != "prime" || entry["bits"].as_u64().unwrap_or(u64::MAX) > 96 {
                    continue;
                }
                let id = client::string(&entry["id"])?;
                client::Curve::load(id)?;
                if !self.args.curves.iter().any(|v| v == id) {
                    continue;
                }
                let dir = self.state.join(id).join(round.to_string());
                jobs.push(scope.spawn(move || -> Result<Task> {
                    let path = dir.join("challenge.json");
                    let (data, target) = if path.exists() && dir.join("receipt.json").exists() {
                        let data = read(&path)?;
                        let target = Target::parse(&data)?;
                        target.expect(id, round)?;
                        (data, target)
                    } else {
                        client::fetch_with(id, date, round, api)?
                    };
                    Ok(Task { dir, data, target })
                }));
            }
            jobs.into_iter()
                .map(|job| job.join().expect("catalog fetch thread"))
                .collect()
        })?;
        let mut tasks = current;
        ensure!(!tasks.is_empty(), "No supported challenges in catalog");
        for task in &tasks {
            let path = task.dir.join("challenge.json");
            if path.exists() {
                let saved = Target::parse(&read(&path)?)?;
                saved.expect(&task.target.curve.id, round)?;
                ensure!(
                    saved.point == task.target.point,
                    "Stored target changed in the same round"
                );
            }
            atomic(&path, &task.data)?;
        }
        let curves = self.args.curves.clone();
        for id in curves {
            let root = self.state.join(&id);
            if !root.exists() {
                continue;
            }
            for entry in fs::read_dir(root)? {
                let dir = entry?.path();
                let path = dir.join("challenge.json");
                if !path.is_file() || dir.join("receipt.json").exists() {
                    continue;
                }
                let data = read(&path)?;
                let target = Target::parse(&data)?;
                let old = target.round;
                target.expect(&id, old)?;
                ensure!(
                    dir.file_name().and_then(|s| s.to_str()) == Some(&old.to_string()),
                    "Challenge directory round mismatch"
                );
                if old == round {
                    continue;
                }
                let task = Task { dir, data, target };
                if task.dir.join("cancelled.json").exists() {
                    self.record(Some(&task.key()), json!({"phase":"cancelled"}))?;
                } else if task.target.curve.bits > 80 {
                    self.record(Some(&task.key()),json!({"phase":"deferred","reason":"Replaced by the current daily 96-bit target; checkpoint retained"}))?;
                } else {
                    tasks.push(task)
                }
            }
        }
        tasks.sort_by_key(|task| ordered_key(task, round));
        Ok(tasks)
    }
    fn wait(&self, child: &mut Child) -> Result<std::process::ExitStatus> {
        loop {
            if let Some(code) = child.try_wait()? {
                return Ok(code);
            }
            if self.stop.load(Ordering::Relaxed) || self.due() {
                interrupt(child);
                return Ok(child.wait()?);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    fn task(&mut self, task: &Task) -> Result<bool> {
        let Task { dir, data, target } = task;
        let key = task.key();
        if dir.join("cancelled.json").exists() {
            self.record(Some(&key), json!({"phase":"cancelled"}))?;
            return Ok(true);
        }
        let handle = self.args.handle.clone();
        let repo = self.args.repo.clone();
        let publisher = Publisher {
            target,
            directory: dir,
            handle: &handle,
            repo: &repo,
            method: METHOD,
        };
        let receipt_path = dir.join("receipt.json");
        let receipt = if receipt_path.exists() {
            let receipt = read(&receipt_path)?;
            target.proof(&receipt["proof"], &handle, &repo)?;
            Some(receipt)
        } else if let Some(entry) = data["dailyEntries"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["handle"] == handle))
        {
            Some(publisher.accept(client::integer(&entry["id"])?, None, client::request)?)
        } else {
            None
        };
        if let Some(receipt) = receipt {
            self.record(
                Some(&key),
                json!({"phase":"submitted","proof_url":receipt["proof_url"]}),
            )?;
            return Ok(true);
        }
        let output = dir.join("solution.json");
        if !output.exists() {
            let binary = self.root.join("bin").join(&target.curve.id);
            let info = Command::new(&binary).arg("info").output()?;
            ensure!(info.status.success(), "Solver info failed");
            let info: Value = serde_json::from_slice(&info.stdout)?;
            ensure!(
                info["curveId"] == target.curve.id
                    && client::hex(&info["order"])? == target.curve.n
                    && client::hex(&info["fieldPrime"])? == target.curve.p,
                "Binary curve configuration mismatch"
            );
            let checkpoint = dir.join("checkpoint.bin");
            let stream = OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("solver.log"))?;
            let mut command = Command::new(binary);
            command
                .arg("solve")
                .arg("--challenge")
                .arg(dir.join("challenge.json"))
                .arg("--checkpoint")
                .arg(&checkpoint)
                .arg("--output")
                .arg(&output)
                .args(["--seconds", &self.args.slice_seconds.to_string()])
                .stdout(Stdio::from(stream.try_clone()?))
                .stderr(Stdio::from(stream));
            if checkpoint.exists() {
                command.arg("--resume").arg(&checkpoint);
            }
            self.record(Some(&key), json!({"phase":"solving","started_at":now()}))?;
            log(format!("Searching {key}"));
            let timing = Timing::begin(dir)?;
            let start = Instant::now();
            let code = match command.spawn() {
                Ok(mut child) => {
                    let _awake = Awake::for_pid(child.id()).ok();
                    let result = self.wait(&mut child);
                    if result.is_err() {
                        interrupt(&child);
                        let _ = child.wait();
                    }
                    result
                }
                Err(error) => Err(error.into()),
            };
            timing.finish(dir, start.elapsed().as_secs_f64(), code.is_ok())?;
            ensure!(
                code?.success(),
                "{} solver failed. See {}",
                target.curve.id,
                dir.join("solver.log").display()
            );
            if self.stop.load(Ordering::Relaxed) || !output.exists() {
                self.record(Some(&key), json!({"phase":"checkpointed"}))?;
                return Ok(false);
            }
        }
        let result = read(&output)?;
        target.solution(&result)?;
        let ms = Timing::milliseconds(dir, &result)?;
        self.record(Some(&key), json!({"phase":"solved","compute_ms":ms}))?;
        if self.args.submit {
            let receipt = publisher.publish(&result, client::request)?;
            log(format!("Accepted {key} {}", receipt["proof_url"]));
            self.record(
                Some(&key),
                json!({"phase":"submitted","proof_url":receipt["proof_url"]}),
            )?;
        } else {
            atomic(
                &dir.join("prepared-submission.json"),
                &target.payload(&result, &handle, &repo, METHOD, 0, ms)?,
            )?;
            self.record(Some(&key), json!({"phase":"solved_pending_submission"}))?;
        }
        Ok(true)
    }
    fn run(&mut self) -> Result<()> {
        let mut failures = 0u32;
        while !self.stop.load(Ordering::Relaxed) {
            let mut complete = true;
            let mut failed = false;
            let mut retry_after = 0;
            match self.discover() {
                Ok(tasks) => {
                    for task in tasks {
                        if self.stop.load(Ordering::Relaxed) || self.due() {
                            break;
                        }
                        if task.target.curve.bits > 80 && !complete {
                            self.record(
                                Some(&task.key()),
                                json!({"phase":"queued","reason":"Smaller puzzles have priority"}),
                            )?;
                            continue;
                        }
                        match self.task(&task) {
                            Ok(done) => complete &= done,
                            Err(error) => {
                                failed = true;
                                complete = false;
                                retry_after = retry_after.max(api_delay(&error));
                                log(format!("{}: {error:#}", task.key()));
                                self.record(
                                    Some(&task.key()),
                                    json!({"phase":"retry_pending","error":error.to_string()}),
                                )?;
                            }
                        }
                    }
                }
                Err(error) => {
                    failed = true;
                    complete = false;
                    retry_after = api_delay(&error);
                    log(format!("Catalog error: {error:#}"));
                    self.record(None, json!({"last_error":error.to_string()}))?;
                }
            }
            if self.args.once {
                if failed {
                    bail!("One or more tasks failed")
                }
                return Ok(());
            }
            if complete && !self.args.watch && !self.due() {
                return Ok(());
            }
            failures = if failed {
                failures.saturating_add(1)
            } else {
                0
            };
            let mut phase = "waiting";
            let delay = if failed {
                (60u64 << (failures - 1).min(4)).min(600).max(retry_after)
            } else if self.due() {
                phase = "waiting_for_round";
                1
            } else {
                let delay = if complete { 60 } else { 1 };
                self.drop.map_or(delay, |drop| {
                    delay.min((drop - 5 - unix_time()).max(0) as u64)
                })
            };
            self.record(None, json!({"phase":phase,"retry_seconds":delay}))?;
            sleep(Duration::from_secs(delay), &self.stop);
        }
        Ok(())
    }
}
pub fn api_delay(error: &anyhow::Error) -> u64 {
    error
        .downcast_ref::<client::ApiError>()
        .and_then(|e| e.retry_after)
        .unwrap_or(0)
}
pub fn run(root: &Path, mut args: RunArgs) -> Result<()> {
    ensure!(
        args.slice_seconds > 0. && args.slice_seconds <= 3600.,
        "Slice seconds must be in (0,3600]"
    );
    if args.curves.is_empty() {
        args.curves = BITS.map(|bits| format!("ecdlp-{bits}")).into();
    }
    for id in &args.curves {
        client::canonical(&client::Curve::load(id)?, 1, &args.handle)?;
    }
    let state = args.state.clone().unwrap_or_else(|| root.join("state"));
    let _lock = state::lock(&state)?;
    let stop = stop_flag()?;
    let _awake = if args.watch {
        Some(Awake::for_pid(std::process::id())?)
    } else {
        None
    };
    let status = json!({"started_at":now(),"pid":std::process::id(),"handle":args.handle,"repo":args.repo,"tasks":{}});
    let mut runner = Runner {
        args,
        root,
        state,
        stop,
        status,
        drop: None,
    };
    let result = runner.run();
    let stopped = runner.record(None, json!({"phase":"stopped"}));
    result.and(stopped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{fixture, ROUND};
    use std::{os::unix::fs::PermissionsExt, sync::Barrier};

    const DAY: &str = "2026-12-07";
    const NEXT: &str = "2026-12-08";

    fn runner(root: &Path) -> Runner<'_> {
        Runner {
            args: RunArgs {
                state: None,
                handle: HANDLE.into(),
                repo: REPO.into(),
                curves: BITS.map(|b| format!("ecdlp-{b}")).to_vec(),
                submit: false,
                watch: false,
                once: true,
                slice_seconds: 1.,
            },
            root,
            state: root.join("state"),
            stop: Arc::new(AtomicBool::new(false)),
            status: json!({"tasks":{}}),
            drop: None,
        }
    }
    fn catalog(date: &str, round: u64) -> Value {
        let mut curves = BITS
            .map(|bits| json!({"id":format!("ecdlp-{bits}"),"bits":bits,"track":"prime"}))
            .to_vec();
        curves.extend([
            json!({"id":"ss-36","bits":36,"track":"pairing"}),
            json!({"id":"eccp-109","bits":109,"track":"prime"}),
        ]);
        json!({"curves":curves,"beacon":{"utcDate":date,"round":round},
               "nextDropSec":client::midnight(date).unwrap()+86400})
    }
    fn save_task(runner: &Runner, bits: u32, round: u64, date: &str) -> Result<Task> {
        let (data, _) = fixture(bits, round, date);
        let target = Target::parse(&data)?;
        let dir = runner.state.join(&target.curve.id).join(round.to_string());
        atomic(&dir.join("challenge.json"), &data)?;
        Ok(Task { dir, data, target })
    }
    #[test]
    fn concurrent_fetches_and_rollover_keep_the_new_round_first() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut r = runner(root.path());
        let old = save_task(&r, 96, ROUND, DAY)?;
        fs::write(old.dir.join("checkpoint.bin"), b"old progress")?;
        let previous = save_task(&r, 80, ROUND, DAY)?;
        let now = client::midnight(NEXT)?;
        let stale = |path: &str, _: Option<&Value>| {
            assert_eq!(
                path, "/api/overview",
                "Stale catalog should not fetch any targets"
            );
            Ok(catalog(DAY, ROUND))
        };
        assert!(r.discover_with(&stale, || now - 5)?.is_empty());
        assert!(r.discover_with(&stale, || now)?.is_empty());
        let barrier = Barrier::new(5);
        let api = |path: &str, _: Option<&Value>| -> Result<Value> {
            if path == "/api/overview" {
                return Ok(catalog(NEXT, ROUND + 28800));
            }
            let (id, date) = path
                .strip_prefix("/api/curve/")
                .unwrap()
                .split_once("?date=")
                .unwrap();
            assert_eq!(date, NEXT);
            barrier.wait();
            Ok(fixture(client::Curve::load(id)?.bits, ROUND + 28800, NEXT).0)
        };
        let tasks = r.discover_with(&api, || now)?;
        assert_eq!(
            tasks
                .iter()
                .map(|t| (t.target.curve.bits, t.target.round))
                .collect::<Vec<_>>(),
            [
                (36, ROUND + 28800),
                (52, ROUND + 28800),
                (64, ROUND + 28800),
                (80, ROUND + 28800),
                (80, ROUND),
                (96, ROUND + 28800)
            ]
        );
        assert_eq!(r.status["tasks"][old.key()]["phase"], "deferred");
        assert_eq!(fs::read(old.dir.join("checkpoint.bin"))?, b"old progress");
        assert!(previous.dir.join("challenge.json").exists());
        Ok(())
    }
    #[test]
    fn a_cancelled_round_skips_launch_and_preserves_the_missing_checkpoint() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut r = runner(root.path());
        let task = save_task(&r, 96, ROUND, DAY)?;
        atomic(
            &task.dir.join("cancelled.json"),
            &json!({"reason":"stopped"}),
        )?;
        assert!(r.task(&task)?);
        assert!(!task.dir.join("checkpoint.bin").exists());
        assert_eq!(r.status["tasks"][task.key()]["phase"], "cancelled");
        Ok(())
    }
    #[test]
    fn rollover_interrupts_a_running_child() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut r = runner(root.path());
        r.drop = Some(unix_time() + 3);
        let mut child = Command::new("/bin/sleep").arg("30").spawn()?;
        let start = Instant::now();
        assert!(!r.wait(&mut child)?.success());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!r.stop.load(Ordering::Relaxed));
        Ok(())
    }
    #[test]
    fn resumed_solver_uses_checkpoint_and_prepares_timed_local_proof() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut r = runner(root.path());
        let task = save_task(&r, 36, ROUND, DAY)?;
        Timing::begin(&task.dir)?.finish(&task.dir, 2.5, true)?;
        fs::write(task.dir.join("checkpoint.bin"), b"checkpoint")?;
        let (_, result) = fixture(36, ROUND, DAY);
        let c = &task.target.curve;
        let info =
            json!({"curveId":c.id,"order":format!("{:x}",c.n),"fieldPrime":format!("{:x}",c.p)});
        let bin = root.path().join("bin");
        fs::create_dir(&bin)?;
        let file = bin.join(&c.id);
        fs::write(&file,format!("#!/bin/sh\nif [ \"$1\" = info ]; then printf '%s\\n' '{info}'; exit; fi\n            [ \"${{10}}\" = --resume ] || exit 1\n            printf '%s\\n' '{result}' > \"$7\"\n"))?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700))?;
        assert!(r.task(&task)?);
        let pending = read(&task.dir.join("prepared-submission.json"))?;
        let ms = client::integer(&pending["compute_ms"])?;
        assert!(ms >= 2500);
        assert!(!task.dir.join("receipt.json").exists());
        Ok(())
    }
}
