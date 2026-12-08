use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::fd::AsRawFd,
    path::Path,
};

pub fn read(path: &Path) -> Result<Value> {
    serde_json::from_reader(
        File::open(path).with_context(|| format!("Opening {}", path.display()))?,
    )
    .with_context(|| format!("Reading {}", path.display()))
}
pub fn atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("Output path needs a parent")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
pub fn lock(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir)?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("runner.lock"))?;
    // The lock remains held for the lifetime of this open file descriptor.
    ensure!(
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "Another runner already owns {}",
        dir.display()
    );
    file.set_len(0)?;
    writeln!(file, "{}", std::process::id())?;
    Ok(file)
}
#[derive(Serialize, Deserialize)]
pub struct Timing {
    version: u64,
    completed_process_seconds: f64,
    #[serde(default)]
    invocations: u64,
    complete: bool,
    #[serde(default)]
    active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner_pid: Option<u32>,
}
impl Timing {
    fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("worker-timing.json");
        let mut result = if path.exists() {
            let mut value = read(&path)?;
            if value["version"] != 1 {
                value["version"] = 1.into();
                value["complete"] = false.into();
                value["reason"] = "Legacy timing does not establish complete coverage".into();
            }
            serde_json::from_value(value)?
        } else {
            let imported =
                dir.join("checkpoint.bin").exists() || dir.join("solution.json").exists();
            Self {
                version: 1,
                completed_process_seconds: 0.,
                invocations: 0,
                complete: !imported,
                active: false,
                reason: imported
                    .then(|| "Imported work has no complete process-time history".into()),
                owner_pid: None,
            }
        };
        ensure!(
            result.completed_process_seconds.is_finite() && result.completed_process_seconds >= 0.,
            "Invalid accumulated solver time"
        );
        let legacy = dir.join("timing.json");
        if legacy.exists() && read(&legacy)?["complete"] == false {
            result.complete = false;
            result.reason =
                Some("Historical work was explicitly marked as incompletely timed".into());
        }
        Ok(result)
    }
    pub fn begin(dir: &Path) -> Result<Self> {
        let mut record = Self::load(dir)?;
        if record.active {
            record.complete = false;
            record.reason =
                Some("A prior worker ended without a durable elapsed-time record".into());
        }
        record.active = true;
        record.owner_pid = Some(std::process::id());
        atomic(&dir.join("worker-timing.json"), &record)?;
        Ok(record)
    }
    pub fn finish(mut self, dir: &Path, seconds: f64, observed: bool) -> Result<()> {
        ensure!(
            seconds.is_finite() && seconds >= 0.,
            "Invalid worker duration"
        );
        self.completed_process_seconds += seconds;
        self.invocations += 1;
        self.active = false;
        self.owner_pid = None;
        if !observed {
            self.complete = false;
            self.reason = Some("Worker completion could not be observed".into());
        }
        atomic(&dir.join("worker-timing.json"), &self)
    }
    pub fn milliseconds(dir: &Path, solution: &Value) -> Result<Option<u64>> {
        let record = Self::load(dir)?;
        if !record.complete || record.active || record.invocations == 0 {
            return Ok(None);
        }
        if let Some(search) = solution.get("searchSeconds").filter(|v| !v.is_null()) {
            let search = search.as_f64().context("Invalid solution search time")?;
            ensure!(search >= 0., "Invalid solution search time");
            if record.completed_process_seconds + 0.001 < search {
                return Ok(None);
            }
        }
        let ms = (record.completed_process_seconds * 1000.).round() as u64;
        ensure!(
            ms <= 31_536_000_000,
            "Compute time exceeds the submission API range"
        );
        Ok(Some(ms))
    }
}
