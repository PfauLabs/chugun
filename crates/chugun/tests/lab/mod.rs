use std::env::consts::{DLL_EXTENSION, DLL_PREFIX};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_store::os;
use tempfile::TempDir;

pub const STABLE: &str = "stable";
pub const NIGHTLY: &str = "nightly-2026-09-02";

pub fn rustc(toolchain: &str) -> Option<PathBuf> {
    let mut cmd = Command::new("rustup");
    cmd.arg("which");
    if toolchain != STABLE {
        cmd.args(["--toolchain", toolchain]);
    }
    let out = cmd.arg("rustc").output().ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// What a program of Windows needs, and what rustc needs to find Visual Studio.
fn system_variables() -> impl Iterator<Item = (&'static str, OsString)> {
    let names = [
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "SystemRoot",
        "TEMP",
        "TMP",
    ];
    names
        .into_iter()
        .filter(|_| cfg!(windows))
        .filter_map(|name| Some((name, std::env::var_os(name)?)))
}

pub struct Lab {
    dir: TempDir,
    rustc: PathBuf,
    watch: bool,
}

pub struct Ran {
    pub ok: bool,
    pub code: Option<i32>,
    pub stderr: String,
    pub event: String,
    pub detail: String,
}

impl Lab {
    pub fn new(rustc: PathBuf) -> Self {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        Self {
            dir,
            rustc,
            watch: true,
        }
    }

    /// Runs without the observation of macros, as on Linux.
    pub fn unwatched(mut self) -> Self {
        self.watch = false;
        self
    }

    pub fn work(&self) -> PathBuf {
        os::canonical(self.dir.path().join("work")).unwrap()
    }

    /// A path in the working directory with the separator of the system, as Cargo writes it.
    pub fn path(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.work(), |dir, step| dir.join(step))
    }

    pub fn home(&self) -> PathBuf {
        os::canonical(self.dir.path()).unwrap()
    }

    pub fn registry_package(&self, name: &str, version: &str) -> PathBuf {
        self.home()
            .join(".cargo/registry/src/index.crates.io-0000000000000000")
            .join(format!("{name}-{version}"))
    }

    pub fn store(&self) -> PathBuf {
        self.dir.path().join("store")
    }

    pub fn write(&self, rel: &str, text: &str) {
        let path = self.work().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn remove(&self, rel: &str) {
        fs::remove_file(self.work().join(rel)).unwrap();
    }

    pub fn out(&self, name: &str) -> PathBuf {
        self.work().join("target/build").join(name).join("out")
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.path().join("chugun.log")
    }

    pub fn unit(&self, name: &str) -> Unit<'_> {
        Unit {
            lab: self,
            name: name.to_owned(),
            args: Vec::new(),
            env: Vec::new(),
            store: self.store(),
            out: self.out(name),
            rustc: self.rustc.clone(),
            crate_type: "lib",
            source: format!("{name}/src/lib.rs").into(),
            cwd: self.work(),
        }
    }

    fn log_lines(&self) -> Vec<String> {
        let text = fs::read_to_string(self.log_path()).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }
}

pub struct Unit<'a> {
    lab: &'a Lab,
    name: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    store: PathBuf,
    out: PathBuf,
    rustc: PathBuf,
    crate_type: &'static str,
    source: PathBuf,
    cwd: PathBuf,
}

impl Unit<'_> {
    pub fn arg(mut self, a: &str) -> Self {
        self.args.push(a.to_owned());
        self
    }

    pub fn args(mut self, a: &[&str]) -> Self {
        self.args.extend(a.iter().map(|s| (*s).to_owned()));
        self
    }

    pub fn env(mut self, k: &str, v: &str) -> Self {
        self.env.push((k.to_owned(), v.to_owned()));
        self
    }

    pub fn rustc(mut self, p: &Path) -> Self {
        self.rustc = p.to_path_buf();
        self
    }

    pub fn proc_macro(mut self) -> Self {
        self.crate_type = "proc-macro";
        self.arg("--extern").arg("proc_macro")
    }

    pub fn source(mut self, p: &Path) -> Self {
        self.source = p.to_path_buf();
        self
    }

    pub fn cwd(mut self, p: &Path) -> Self {
        self.cwd = p.to_path_buf();
        self
    }

    pub fn store(mut self, p: &Path) -> Self {
        self.store = p.to_path_buf();
        self
    }

    pub fn out(mut self, p: &Path) -> Self {
        self.out = p.to_path_buf();
        self
    }

    pub fn externs(self, name: &str, unit: &str, ext: &str) -> Self {
        // Only the dynamic library of a macro has the name that the system wants.
        let prefix = if ext == DLL_EXTENSION {
            DLL_PREFIX
        } else {
            "lib"
        };
        let path = self
            .lab
            .out(unit)
            .join(format!("{prefix}{unit}-{unit}.{ext}"));
        let spec = format!("{name}={}", path.display());
        self.arg("--extern").arg(&spec)
    }

    pub fn search(self, unit: &str) -> Self {
        let spec = format!("dependency={}", self.lab.out(unit).display());
        self.arg("-L").arg(&spec)
    }

    pub fn command(&self, wrapper: bool) -> Command {
        let name = &self.name;
        let mut cmd = Command::new(if wrapper {
            env!("CARGO_BIN_EXE_chugun")
        } else {
            self.rustc.to_str().unwrap()
        });
        if wrapper {
            cmd.arg(&self.rustc);
        }
        fs::create_dir_all(&self.out).unwrap();
        cmd.current_dir(&self.cwd)
            .env_clear()
            .env("HOME", self.lab.home())
            .env("USERPROFILE", self.lab.home())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .envs(system_variables())
            .env("CHUGUN_STORE", &self.store)
            .env("CHUGUN_STRICT", "1")
            .env("CHUGUN_WATCH", if self.lab.watch { "on" } else { "off" })
            .env("CHUGUN_LOG_FILE", self.lab.log_path())
            .args(["--crate-name", name, "--edition=2021"])
            .arg(&self.source)
            .args([
                "--error-format=json",
                "--json=diagnostic-rendered-ansi,artifacts",
            ])
            .args([
                "--crate-type",
                self.crate_type,
                if self.crate_type == "proc-macro" {
                    "--emit=dep-info,link"
                } else {
                    "--emit=dep-info,metadata,link"
                },
            ])
            .args(["-C", &format!("metadata={name}"), "-C"])
            .arg(format!("extra-filename=-{name}"))
            .arg("--out-dir")
            .arg(&self.out)
            .args(&self.args)
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        cmd
    }

    pub fn build_plain(&self) {
        let out = self.command(false).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    pub fn run(&self) -> Ran {
        let before = self.lab.log_lines().len();
        let out = self.command(true).output().unwrap();
        let lines = self.lab.log_lines();
        let needle = format!(" label={} ", self.name);
        let line = lines[before..]
            .iter()
            .rev()
            .find(|l| l.contains(&needle))
            .cloned()
            .unwrap_or_default();
        eprintln!("{line}");
        let mut words = line.splitn(5, ' ').skip(2);
        let event = words.next().unwrap_or("").to_owned();
        let detail = words.nth(1).unwrap_or("").to_owned();
        Ran {
            ok: out.status.success(),
            code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            event,
            detail,
        }
    }
}
