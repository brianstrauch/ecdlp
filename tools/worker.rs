use crate::{log, sleep, unix_time};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

pub struct Worker {
    child: Child,
    input: ChildStdin,
    output: Receiver<Result<Value>>,
    pub startup: f64,
}
impl Worker {
    pub fn start(
        binary: &Path,
        args: &[String],
        log: &Path,
        id: &str,
        stop: &AtomicBool,
    ) -> Result<Self> {
        let start = Instant::now();
        let mut child = Command::new(binary)
            .arg("serve")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(log)?,
            )
            .spawn()?;
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, output) = mpsc::sync_channel(1);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let row = line
                    .map_err(anyhow::Error::from)
                    .and_then(|line| Ok(serde_json::from_str(&line)?));
                if send.send(row).is_err() {
                    break;
                }
            }
        });
        let mut worker = Self {
            child,
            input,
            output,
            startup: 0.,
        };
        let ready = worker.reply(90, stop)?;
        ensure!(
            ready["event"] == "ready" && ready["curveId"] == id,
            "Unexpected response from {id} worker"
        );
        worker.startup = start.elapsed().as_secs_f64();
        Ok(worker)
    }
    fn reply(&self, seconds: u64, stop: &AtomicBool) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        loop {
            ensure!(!stop.load(Ordering::Relaxed), "Interrupted");
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(!remaining.is_zero(), "Solver worker timed out");
            match self
                .output
                .recv_timeout(remaining.min(Duration::from_millis(200)))
            {
                Ok(value) => return value,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("Solver worker exited. See its log"),
            }
        }
    }
    pub fn solve(&mut self, query: &Value, seconds: u64, stop: &AtomicBool) -> Result<Value> {
        serde_json::to_writer(&mut self.input, query)?;
        writeln!(self.input)?;
        self.input.flush()?;
        let reply = self.reply(seconds, stop)?;
        ensure!(reply["id"] == query["id"], "Solver response ID mismatch");
        Ok(reply)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn retry<T>(
    stop: &AtomicBool,
    deadline: i64,
    seconds: u64,
    mut work: impl FnMut() -> Result<T>,
) -> Result<T> {
    loop {
        ensure!(!stop.load(Ordering::Relaxed), "Interrupted");
        ensure!(unix_time() < deadline, "The daily round ended");
        match work() {
            Ok(value) => return Ok(value),
            Err(error) => {
                let delay = seconds.max(crate::runner::api_delay(&error));
                if unix_time().saturating_add(i64::try_from(delay).context("Retry delay too long")?)
                    >= deadline
                {
                    return Err(error);
                }
                log(format!("{error:#}. Retrying in {delay}s"));
                sleep(Duration::from_secs(delay), stop);
            }
        }
    }
}
