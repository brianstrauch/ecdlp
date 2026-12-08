use crate::{
    client::{self, BITS, HANDLE, REPO},
    state::atomic,
};
use anyhow::{bail, ensure, Context, Result};
use clap::{Args, ValueEnum};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

const LABEL: &str = "com.brianstrauch.ecdlp";
#[derive(Clone, ValueEnum)]
enum Action {
    Install,
    Status,
    Stop,
    Start,
}
#[derive(Args)]
pub struct ServiceArgs {
    #[arg(value_enum)]
    action: Action,
    #[arg(long)]
    submit: bool,
    #[arg(long,default_value=HANDLE)]
    handle: String,
    #[arg(long,default_value=REPO)]
    repo: String,
}
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Job<'a> {
    label: &'a str,
    program_arguments: Vec<String>,
    working_directory: &'a Path,
    run_at_load: bool,
    keep_alive: bool,
    throttle_interval: u32,
    exit_time_out: u32,
    standard_out_path: PathBuf,
    standard_error_path: PathBuf,
}

fn launch(args: &[&std::ffi::OsStr]) -> Result<Output> {
    Ok(Command::new("/bin/launchctl").args(args).output()?)
}
fn strings(args: &[&str]) -> Result<Output> {
    launch(&args.iter().map(std::ffi::OsStr::new).collect::<Vec<_>>())
}
fn checked(output: Output) -> Result<()> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}
fn copy_file(source: &Path, target: &Path) -> Result<()> {
    let parent = target.parent().context("Missing destination parent")?;
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    fs::copy(source, temp.path())?;
    temp.as_file().sync_all()?;
    temp.persist(target)?;
    Ok(())
}
fn copy_state(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let dest = target.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_state(&entry.path(), &dest)?;
        } else if kind.is_file() {
            copy_file(&entry.path(), &dest)?;
            fs::set_permissions(dest, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}
pub fn run(root: &Path, args: ServiceArgs) -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME must be set")?);
    let runtime = home.join("Library/Application Support/ecdlp");
    let plist_path = home
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"));
    let domain = format!("gui/{}", unsafe { libc::getuid() });
    let key = format!("{domain}/{LABEL}");
    let start = || {
        checked(launch(&[
            "bootstrap".as_ref(),
            domain.as_ref(),
            plist_path.as_os_str(),
        ])?)
    };
    match args.action {
        Action::Status => {
            let output = strings(&["print", &key])?;
            if output.status.success() {
                for line in String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter(|line| {
                        ["state =", "pid =", "last exit code"]
                            .iter()
                            .any(|field| line.contains(field))
                    })
                {
                    println!("{}", line.trim());
                }
            } else {
                println!("Service is not loaded.");
            }
            let status = runtime.join("state/status.json");
            if status.exists() {
                print!("{}", fs::read_to_string(status)?);
            }
        }
        Action::Stop => {
            checked(strings(&["bootout", &key])?)?;
            println!("Stopped. Saved state retained.");
        }
        Action::Start => {
            start()?;
            println!("Started.");
        }
        Action::Install => {
            client::canonical(&client::Curve::load("ecdlp-36")?, 1, &args.handle)?;
            let marker = runtime.join("runtime.json");
            ensure!(
                !runtime.exists() || marker.is_file(),
                "Refusing to replace unrecognized runtime {}",
                runtime.display()
            );
            let binaries = BITS.map(|bits| format!("bin/ecdlp-{bits}"));
            for name in &binaries {
                let output = Command::new(root.join(name)).arg("info").output()?;
                ensure!(
                    output.status.success(),
                    "Cannot read solver info for {name}"
                );
                let info: Value = serde_json::from_slice(&output.stdout)?;
                ensure!(
                    info["curveId"] == &name[4..],
                    "Build all five correct solver binaries before installing"
                );
            }
            if strings(&["print", &key])?.status.success() {
                checked(strings(&["bootout", &key])?)?;
                let start = Instant::now();
                loop {
                    if let Ok(_lock) = crate::state::lock(&runtime.join("state")) {
                        break;
                    }
                    if start.elapsed() > Duration::from_secs(60) {
                        bail!("Old runner still owns the runtime state")
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
            for dir in ["bin", "state", "logs"] {
                fs::create_dir_all(runtime.join(dir))?;
            }
            fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
            for name in binaries {
                copy_file(&root.join(&name), &runtime.join(&name))?;
            }
            let tool = runtime.join("bin/ecdlpctl");
            copy_file(&std::env::current_exe()?, &tool)?;
            for bits in BITS {
                let name = format!("state/ecdlp-{bits}");
                let source = root.join(&name);
                if !source.is_dir() {
                    continue;
                }
                for entry in fs::read_dir(&source)? {
                    let entry = entry?;
                    let filename = entry.file_name();
                    if !entry.file_type()?.is_dir()
                        || filename.to_string_lossy().parse::<u64>().is_err()
                    {
                        continue;
                    }
                    let target = runtime.join(&name).join(filename);
                    if !target.exists() {
                        copy_state(&entry.path(), &target)?;
                    }
                }
            }
            atomic(
                &marker,
                &json!({"repository":args.repo,"handle":args.handle,"source_checkout":root}),
            )?;
            let mut arguments = vec![
                tool.display().to_string(),
                "--root".into(),
                runtime.display().to_string(),
                "run".into(),
                "--watch".into(),
                "--handle".into(),
                args.handle,
                "--repo".into(),
                args.repo,
            ];
            if args.submit {
                arguments.push("--submit".into())
            }
            let job = Job {
                label: LABEL,
                program_arguments: arguments,
                working_directory: &runtime,
                run_at_load: true,
                keep_alive: true,
                throttle_interval: 60,
                exit_time_out: 60,
                standard_out_path: runtime.join("logs/runner.log"),
                standard_error_path: runtime.join("logs/errors.log"),
            };
            let parent = plist_path.parent().unwrap();
            fs::create_dir_all(parent)?;
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            plist::to_writer_xml(&mut temp, &job)?;
            temp.as_file().sync_all()?;
            temp.persist(&plist_path)?;
            checked(strings(&["enable", &key])?)?;
            start()?;
            println!(
                "Installed {LABEL}\nRuntime: {}\nSubmissions enabled: {}",
                runtime.display(),
                args.submit
            );
        }
    }
    Ok(())
}
